//! Alerts in the app: evaluated as prices arrive (whether or not the
//! symbol is on the chart, for price alerts), fired into the Alerts log, a
//! toast, and the channels the alert asks for. Desktop notifications,
//! webhooks, Telegram and email are sent from a background thread, so a
//! slow network never stalls a frame, and each says back whether it worked
//! (a failure shows on the alert's row, issue #44). The sound is
//! Opentern's own (`sound.rs`), apart from the notification. The Telegram
//! bot token and the email password live in the OS keychain; the rest in
//! settings (Settings → Notifications).

use crate::alert_text::{self, CrossingInk, PriceInk, text_job};
use crate::app::App;
use crate::chart::draw::Tool;
use crate::i18n::{msg, nt, tr, trc, trf, trm};
use crate::theme::{self, Theme};
use crossbeam_channel::{Receiver, Sender, unbounded};
use egui::{Align, Align2, CornerRadius, Layout, Sense, Ui, pos2, vec2};
use opentern_core::Timeframe;
use opentern_engine::alerts::{Alert, Condition, Failure, Freq, Watch};
use opentern_engine::price_decision::{DecisionTick, PriceCursor, PriceDecision};
use opentern_series::Rgba;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// An inverse operation tied to alert IDs, so unrelated alerts are left alone.
#[derive(Clone, Debug, PartialEq)]
pub enum AlertChange {
    Remove(i64),
    Restore(Box<Alert>),
    Edit { from: Box<Alert>, to: Box<Alert> },
}

impl AlertChange {
    fn id(&self) -> i64 {
        match self {
            Self::Remove(id) => *id,
            Self::Restore(alert) => alert.id,
            Self::Edit { from, .. } => from.id,
        }
    }
}

/// Reverse only the settings touched by the command. A firing, expiry or
/// independent edit on another chart may have happened in the meantime.
fn revert_edit(current: &Alert, from: &Alert, to: &Alert) -> Alert {
    let mut next = current.clone();
    macro_rules! restore_fields {
        ($($field:ident),+) => { $(
            if from.$field != to.$field && current.$field == from.$field {
                next.$field.clone_from(&to.$field);
            }
        )+ };
    }
    restore_fields!(
        name,
        symbol,
        tf,
        condition,
        freq,
        pause_after_fire,
        keep_triggered_line,
        expires,
        message,
        notify,
        sound,
        tone,
        repeat,
        webhook,
        telegram,
        email,
        sym,
        study_spec,
        list
    );
    if current.fired == from.fired && current.last_fired == from.last_fired {
        restore_fields!(active, triggered_level, triggered_unseen);
    }
    next
}

pub const TELEGRAM_TOKEN: &str = "telegram-bot-token";
pub const TELEGRAM_CHAT: &str = "telegram_chat_id";
/// Email: the SMTP password in the keychain; server, port, login and
/// recipient in settings.
pub const EMAIL_PASSWORD: &str = "email-smtp-password";
pub const EMAIL_HOST: &str = "email_smtp_host";
pub const EMAIL_PORT: &str = "email_smtp_port";
pub const EMAIL_USER: &str = "email_smtp_user";
pub const EMAIL_TO: &str = "email_to";

/// Where an alert's email goes.
#[derive(Clone, Debug)]
pub struct EmailTo {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub to: String,
}

/// Sends one email over SMTP (STARTTLS on 587 and others, TLS on 465).
pub fn send_email(e: &EmailTo, password: &str, subject: &str, body: &str) -> Result<(), String> {
    use lettre::message::header::ContentType;
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::{Message, SmtpTransport, Transport};
    let from = e
        .user
        .parse()
        .map_err(|_| msg!("\"{}\" isn't an email address.", e.user))?;
    let to = e.to.parse().map_err(|_| msg!("\"{}\" isn't an email address.", e.to))?;
    let msg = Message::builder()
        .from(from)
        .to(to)
        .subject(subject)
        .header(ContentType::TEXT_PLAIN)
        .body(body.to_string())
        .map_err(|err| err.to_string())?;
    let builder = if e.port == 465 {
        SmtpTransport::relay(&e.host)
    } else {
        SmtpTransport::starttls_relay(&e.host)
    }
    .map_err(|err| msg!("Couldn't reach {}: {err}", e.host))?;
    let mailer = builder
        .port(e.port)
        .credentials(Credentials::new(e.user.clone(), password.to_string()))
        .timeout(Some(std::time::Duration::from_secs(20)))
        .build();
    mailer.send(&msg).map(|_| ()).map_err(|err| err.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct YahooMinuteConfirmation {
    pub bar: opentern_core::Bar,
    pub direction: opentern_engine::alerts::Op,
}
impl YahooMinuteConfirmation {
    fn label(self) -> String {
        let minute = jiff::Timestamp::from_millisecond(self.bar.time)
            .map(|t| {
                t.to_zoned(jiff::tz::TimeZone::system())
                    .strftime("%H:%M %Z")
                    .to_string()
            })
            .unwrap_or_else(|_| self.bar.time.to_string());
        format!("{} · {}", minute, tr("Confirmed after 1m close"))
    }
}

/// One fired alert, as kept in the log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fired {
    pub alert_id: i64,
    pub name: String,
    pub symbol: String,
    pub time: i64,
    pub message: String,
    /// None denotes a historical entry written before message provenance was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) generated: Option<bool>,
    #[serde(default)]
    pub level: Option<f64>,
    #[serde(default)]
    pub market_price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_decision: Option<PriceDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) yahoo_minute: Option<YahooMinuteConfirmation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) crossing_ink: Option<CrossingInk>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) body_prices: Vec<Range<usize>>,
}

/// Only recognise the exact price-condition syntax written by older app versions.
/// Other numbers in a user's message can be times, quantities or indicator values.
fn generated_price(summary: &str) -> Option<(opentern_engine::alerts::Op, f64)> {
    use opentern_engine::alerts::Op;
    let (label, number) = summary.strip_prefix("Price ")?.rsplit_once(' ')?;
    let value: f64 = number.parse().ok()?;
    if !value.is_finite() || num(value) != number {
        return None;
    }
    let op = Op::ALL.into_iter().find(|op| op.name().eq_ignore_ascii_case(label))?;
    Some((op, value))
}

fn mentions_ticker(text: &str, ticker: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    !ticker.is_empty()
        && text
            .match_indices(ticker)
            .any(|(i, _)| !text[..i].ends_with(word) && !text[i + ticker.len()..].starts_with(word))
}

/// Separate the condition, the two price roles and any authored text before laying
/// out a history row, a tooltip or a desktop notification.
struct AlertCopy<'a> {
    fired: &'a Fired,
    ticker: Option<&'a str>,
    condition: Option<String>,
    price_condition: bool,
    level: Option<f64>,
    market: Option<f64>,
    authored: bool,
}

impl Fired {
    fn copy(&self) -> AlertCopy<'_> {
        use opentern_engine::alerts::Op;
        let ticker = self.symbol.rsplit(':').next().unwrap_or(&self.symbol);
        let summary = self.message.strip_prefix(ticker).and_then(|s| s.strip_prefix(" — "));
        let parsed = summary
            .and_then(generated_price)
            .filter(|(_, level)| self.level.is_none_or(|stored| num(stored) == num(*level)));
        let old_line = summary.is_some_and(|s| {
            Op::ALL
                .into_iter()
                .any(|op| s == format!("Price {} the line", op.name().to_lowercase()))
        });
        let generated = self.generated.unwrap_or(parsed.is_some() || old_line) && summary.is_some();
        let price = parsed.filter(|_| generated);
        let condition = match price {
            Some((op, _)) => {
                let direction = match (op, self.crossing_ink) {
                    (Op::Crossing, Some(CrossingInk::Up(_))) => Op::CrossingUp,
                    (Op::Crossing, Some(CrossingInk::Down(_))) => Op::CrossingDown,
                    _ => op,
                };
                Some(tr(direction.name()).to_owned())
            }
            None if generated => summary.map(|s| trm(s).into_owned()),
            None => None,
        };
        let mut level = self.level.or(price.map(|(_, v)| v));
        let mut market = self.market_price;
        // A filled {{close}} already gives the reader the market price.
        let in_message = !generated
            && market.is_some_and(|p| {
                let number = num(p);
                self.body_prices
                    .iter()
                    .any(|r| self.message.get(r.clone()) == Some(number.as_str()))
            });
        let same_price = level.zip(market).is_some_and(|(a, b)| num(a) == num(b));
        if in_message || same_price {
            market = None;
        }
        if in_message && same_price {
            level = None;
        }
        let needs_symbol = (generated || self.level.is_some() || self.market_price.is_some())
            && !mentions_ticker(&self.name, ticker)
            && (generated || !mentions_ticker(&self.message, ticker));
        AlertCopy {
            fired: self,
            ticker: needs_symbol.then_some(ticker),
            condition,
            price_condition: price.is_some(),
            level,
            market,
            authored: !generated,
        }
    }

    fn display(&self, single_line: bool) -> (String, Option<PriceInk>) {
        self.copy().render(single_line, true)
    }
}

impl AlertCopy<'_> {
    fn render(&self, single_line: bool, prices: bool) -> (String, Option<PriceInk>) {
        let mut text = String::new();
        let mut ranges = Vec::new();
        let separate = |s: &mut String| {
            if !s.is_empty() {
                s.push_str(" · ");
            }
        };
        if let Some(c) = self.fired.yahoo_minute {
            text.push_str(&c.label());
        }
        if let Some(ticker) = self.ticker {
            separate(&mut text);
            text.push_str(ticker);
        }
        if let Some(condition) = &self.condition {
            separate(&mut text);
            text.push_str(condition);
        }
        if prices {
            for (label, value) in [("Alert level", self.level), ("Market price", self.market)] {
                let Some(value) = value else { continue };
                if label == "Alert level" && self.price_condition {
                    text.push(' ');
                } else {
                    separate(&mut text);
                    text.push_str(tr(label));
                    text.push(' ');
                }
                let start = text.len();
                text.push_str(&num(value));
                ranges.push(start..text.len());
            }
        }
        if self.authored && !self.fired.message.is_empty() {
            if !text.is_empty() {
                text.push_str(if single_line { " · " } else { "\n" });
            }
            let message = &self.fired.message;
            let plain = |out: &mut String, s: &str| {
                if single_line {
                    out.push_str(&s.replace('\n', " · "));
                } else {
                    out.push_str(s);
                }
            };
            let mut last = 0;
            for r in &self.fired.body_prices {
                if r.start < last || r.is_empty() {
                    continue;
                }
                let Some(value) = message.get(r.clone()) else { continue };
                plain(&mut text, &message[last..r.start]);
                let start = text.len();
                text.push_str(value);
                ranges.push(start..text.len());
                last = r.end;
            }
            plain(&mut text, &message[last..]);
        }
        (
            text,
            self.fired.crossing_ink.map(|ink| PriceInk {
                color: ink.color(),
                ranges,
            }),
        )
    }
}

/// What the delivery thread sends.
pub struct Delivery {
    pub alert_id: i64,
    pub title: String,
    pub body: String,
    pub desktop_body: String,
    pub webhook_body: Option<String>,
    #[cfg(windows)]
    pub symbol: String,
    #[cfg(windows)]
    pub price_image: Option<(std::path::PathBuf, crate::toast_prices::PriceBadge)>,
    pub notify: bool,
    /// The alert's sound, when it has Sound on.
    pub sound: Option<crate::sound::Spec>,
    /// Sent by the background helper: Opentern's window is closed.
    pub away: bool,
    pub webhook: String,
    pub telegram: bool,
    pub telegram_chat: Option<String>,
    pub email_on: bool,
    pub email: Option<EmailTo>,
}

/// How one way of telling the person went.
pub struct Report {
    pub alert_id: i64,
    /// "Notification", "Sound", "Webhook", "Telegram" or "Email".
    pub channel: &'static str,
    /// Short and plain, with no URL, token or password in it.
    pub error: Option<String>,
}

/// An alert that fired: its place in the list, a script's message (else
/// empty), and for a watchlist alert the symbol it fired on.
pub struct Hit {
    pub i: usize,
    pub message: String,
    pub symbol: Option<String>,
    pub(crate) yahoo_minute: Option<YahooMinuteConfirmation>,
}

impl Hit {
    pub fn price(i: usize) -> Self {
        Self {
            i,
            message: String::new(),
            symbol: None,
            yahoo_minute: None,
        }
    }
}

pub struct Alerts {
    pub list: Vec<(Alert, Watch)>,
    pub log: Vec<Fired>,
    /// Last values fed per alert and symbol (only new values are fed).
    fed: HashMap<(i64, String), (f64, f64, i64)>,
    /// A watchlist alert's memory for each of its symbols (the list's own
    /// `Watch` is for single-symbol alerts).
    subs: HashMap<(i64, String), Watch>,
    /// Script alerts already seen, per alert and symbol: (bar time, message).
    seen: HashMap<(i64, String), HashSet<(i64, String)>>,
    /// Independent exchange-timestamped observations for price and drawn-line alerts.
    cursors: HashMap<i64, PriceCursor>,
    tx: Option<Sender<Delivery>>,
    delivery: Option<std::thread::JoinHandle<()>>,
    /// What the delivery thread says back.
    reports: Option<Receiver<Report>>,
    /// The background helper is sending (the window is closed).
    pub away: bool,
    /// Alerts whose symbol or study isn't on the chart.
    pub watcher: crate::watcher::Watcher,
    /// The Alerts panel shows what fired instead of the alerts.
    pub history: bool,
}

pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

type Deliverer = (Sender<Delivery>, Receiver<Report>, std::thread::JoinHandle<()>);

/// Starts the delivery thread (nothing is sent in headless runs).
fn deliverer() -> Option<Deliverer> {
    if std::env::var_os("OPENTERN_HEADLESS").is_some() {
        return None;
    }
    let (tx, rx) = unbounded::<Delivery>();
    let (report_tx, report_rx) = unbounded::<Report>();
    let handle = std::thread::Builder::new()
        .name("alert-delivery".into())
        .spawn(move || {
            for d in rx {
                for r in deliver(&d) {
                    let _ = report_tx.send(r);
                }
            }
        })
        .ok()?;
    Some((tx, report_rx, handle))
}

/// A reason short enough for a row: its first line, clipped.
fn clip(s: &str) -> String {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.chars().count() > 80 {
        format!("{}…", line.chars().take(79).collect::<String>())
    } else {
        line.to_string()
    }
}

/// Why a request failed, in a few words.
fn http_reason(e: &ureq::Error) -> String {
    use ureq::Error as E;
    match e {
        E::StatusCode(n) => format!("HTTP {n}"),
        E::Timeout(_) => nt!("Timed out").into(),
        E::HostNotFound => nt!("Host not found").into(),
        E::Io(io) if io.kind() == std::io::ErrorKind::ConnectionRefused => nt!("Connection refused").into(),
        E::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => nt!("Timed out").into(),
        E::ConnectionFailed | E::Io(_) => nt!("Couldn't connect").into(),
        _ if e.to_string().to_lowercase().contains("tls") => nt!("Secure connection failed").into(),
        _ => nt!("Couldn't send").into(),
    }
}

fn deliver(d: &Delivery) -> Vec<Report> {
    let mut out = Vec::new();
    let mut tell = |channel: &'static str, r: Result<(), String>| {
        out.push(Report {
            alert_id: d.alert_id,
            channel,
            error: r.err(),
        })
    };
    if let Some(spec) = d.sound {
        crate::sound::ring(d.alert_id, spec);
        tell("Sound", crate::sound::problem().map_or(Ok(()), Err));
    }
    // Away and ringing until stopped: a notification to clear it with,
    // even with notifications off for this alert.
    let until = d.sound.is_some_and(|s| s.repeat == crate::sound::Repeat::Until);
    if d.notify || (d.away && until) {
        tell("Notification", show_notification(d));
    }
    if !d.webhook.trim().is_empty() {
        let webhook_body = d.webhook_body.as_deref().unwrap_or(&d.body);
        let json = serde_json::from_str::<serde_json::Value>(webhook_body).is_ok();
        let r = opentern_core::net::agent()
            .post(d.webhook.trim())
            .header(
                "Content-Type",
                if json {
                    "application/json"
                } else {
                    "text/plain; charset=utf-8"
                },
            )
            .send(webhook_body);
        // The URL may hold a secret: say which host failed, not the URL.
        if let Err(e) = &r {
            let host = d.webhook.split('/').nth(2).unwrap_or("webhook");
            crate::diag::crumb(format!("webhook to {host} failed: {e}"));
        }
        tell("Webhook", r.map(|_| ()).map_err(|e| http_reason(&e)));
    }
    if d.telegram {
        tell("Telegram", send_telegram(d));
    }
    if d.email_on {
        let r = match (&d.email, opentern_core::secrets::get(EMAIL_PASSWORD)) {
            (Some(e), Some(pw)) => send_email(e, &pw, &d.title, &d.body).map_err(|err| {
                let err = err.replace(&pw, "…");
                crate::diag::crumb(format!("email to {} failed: {err}", e.host));
                clip(&err)
            }),
            _ => Err(nt!("Not set up").into()),
        };
        tell("Email", r);
    }
    out
}

fn send_telegram(d: &Delivery) -> Result<(), String> {
    telegram_send(d.telegram_chat.as_deref(), &format!("{}\n{}", d.title, d.body))
}

/// Sends a Telegram message with the bot in the keychain.
pub(crate) fn telegram_send(chat: Option<&str>, text: &str) -> Result<(), String> {
    let (Some(chat), Some(token)) = (chat, opentern_core::secrets::get(TELEGRAM_TOKEN)) else {
        return Err(nt!("Not set up").into());
    };
    let url = format!("https://api.telegram.org/bot{token}/sendMessage");
    let r = opentern_core::net::agent()
        .post(&url)
        .config()
        .http_status_as_error(false)
        .build()
        .send_form([("chat_id", chat), ("text", text)]);
    match r {
        Ok(resp) if resp.status().is_success() => Ok(()),
        // Telegram says why ("Bad Request: chat not found").
        Ok(mut resp) => {
            let status = resp.status().as_u16();
            let body = resp.body_mut().read_to_string().unwrap_or_default();
            let why = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v["description"].as_str().map(str::to_string))
                .unwrap_or_else(|| format!("HTTP {status}"));
            let why = clip(&why.replace(&token, "…"));
            crate::diag::crumb(format!("telegram failed: {why}"));
            Err(why)
        }
        Err(e) => {
            // Never log the URL (it holds the token).
            crate::diag::crumb(format!("telegram failed: {}", e.to_string().replace(&token, "…")));
            Err(http_reason(&e))
        }
    }
}

/// The desktop notification. One for an alert that rings is cleared to
/// stop the sound: then it also stays up until cleared, when the window is
/// closed (Windows' reminder toast, a Linux notification that never
/// expires; macOS keeps it in Notification Center).
#[cfg(not(any(windows, target_os = "macos")))]
fn show_notification(d: &Delivery) -> Result<(), String> {
    let mut n = notify_rust::Notification::new();
    n.summary(&d.title).body(&d.desktop_body).appname("Opentern");
    {
        if d.away && d.sound.is_some() {
            n.urgency(notify_rust::Urgency::Critical);
            n.timeout(notify_rust::Timeout::Never);
        }
        if d.sound.is_some() {
            // Shown and watched on its own thread: waiting for it to close
            // mustn't hold up the next alert.
            let (tx, rx) = std::sync::mpsc::channel();
            let key = d.alert_id;
            std::thread::Builder::new()
                .name("alert-notification".into())
                .spawn(move || match n.show() {
                    Ok(handle) => {
                        let _ = tx.send(Ok(()));
                        handle.on_close(move |reason: notify_rust::CloseReason| {
                            if matches!(
                                reason,
                                notify_rust::CloseReason::Dismissed | notify_rust::CloseReason::CloseAction
                            ) {
                                crate::sound::stop(key);
                            }
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                    }
                })
                .map_err(|e| e.to_string())?;
            return rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap_or_else(|_| Err(nt!("Timed out").into()))
                .map_err(|e| {
                    crate::diag::crumb(format!("desktop notification failed: {e}"));
                    clip(&e)
                });
        }
    }
    n.show().map(|_| ()).map_err(|e| {
        crate::diag::crumb(format!("desktop notification failed: {e}"));
        clip(&e.to_string())
    })
}

/// macOS: sent in Opentern's name (the library's own fallback is Finder,
/// so a click opened Finder). One for a ringing alert has a Stop button
/// and is watched: a click, Stop, or clearing it from Notification Center
/// stops the sound (the library sees it go from the delivered list). That
/// needs the main thread's run loop turning: the app's does; the
/// background helper keeps its own turning (`daemon::run`).
#[cfg(target_os = "macos")]
fn show_notification(d: &Delivery) -> Result<(), String> {
    use std::time::{Duration, Instant};
    static SENDER: std::sync::Once = std::sync::Once::new();
    SENDER.call_once(|| {
        let bundled = std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"));
        if bundled {
            let _ = mac_notification_sys::set_application("io.github.ahaan-shah.opentern");
        }
    });
    if d.sound.is_none() {
        let mut n = notify_rust::Notification::new();
        n.summary(&d.title).body(&d.desktop_body).appname("Opentern");
        return n.show().map(|_| ()).map_err(|e| {
            crate::diag::crumb(format!("desktop notification failed: {e}"));
            clip(&e.to_string())
        });
    }
    let (title, body, key, stop) = (
        d.title.clone(),
        d.desktop_body.clone(),
        d.alert_id,
        tr("Stop").to_string(),
    );
    std::thread::Builder::new()
        .name("alert-notification".into())
        .spawn(move || {
            let started = Instant::now();
            let r = mac_notification_sys::Notification::new()
                .title(&title)
                .message(&body)
                .close_button(&stop)
                .wait_for_click(true)
                .send();
            match r {
                // Gone at once: never shown (notifications off for Opentern),
                // so nothing could be cleared. The ring ends on its own.
                Ok(mac_notification_sys::NotificationResponse::None) if started.elapsed() < Duration::from_secs(3) => {
                    crate::diag::crumb("desktop notification wasn't shown");
                    std::thread::sleep(Duration::from_secs(10 * 60));
                    crate::sound::stop(key);
                }
                Ok(_) => crate::sound::stop(key),
                Err(e) => {
                    crate::diag::crumb(format!("desktop notification failed: {e}"));
                    std::thread::sleep(Duration::from_secs(10 * 60));
                    crate::sound::stop(key);
                }
            }
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn show_notification(d: &Delivery) -> Result<(), String> {
    crate::windows_toast::show(
        &d.title,
        &d.desktop_body,
        &d.symbol,
        d.price_image.as_ref(),
        d.sound.map(|_| d.alert_id),
        d.away,
    )
    .map_err(|e| {
        crate::diag::crumb(format!("desktop notification failed: {e}"));
        clip(&e.to_string())
    })
}

impl Alerts {
    pub fn load(store: &opentern_core::Store, scripts: std::path::PathBuf) -> Alerts {
        let list: Vec<_> = store
            .alerts()
            .into_iter()
            .filter_map(|(id, json)| {
                let record: serde_json::Value = serde_json::from_str(&json).ok()?;
                let legacy = record.get("triggered_level").is_none();
                let mut a: Alert = serde_json::from_value(record).ok()?;
                if legacy
                    && !a.active
                    && a.fired > 0
                    && a.freq == Freq::Once
                    && let Condition::Price { value, .. } = a.condition
                {
                    a.triggered_level = Some(value);
                }
                a.id = id;
                Some((a, Watch::default()))
            })
            .collect();
        let log = store
            .alert_log(500)
            .into_iter()
            .filter_map(|(_, _, json)| serde_json::from_str(&json).ok())
            .collect();
        let since = now_ms();
        let cursors = list
            .iter()
            .filter(|(a, _)| a.active && matches!(a.condition, Condition::Price { .. }))
            .map(|(a, _)| (a.id, PriceCursor::armed_at(since)))
            .collect();
        crate::sound::init(store.dir().join("cache"));
        let (tx, reports, delivery) = match deliverer() {
            Some((tx, rx, h)) => (Some(tx), Some(rx), Some(h)),
            None => (None, None, None),
        };
        Alerts {
            list,
            log,
            fed: HashMap::new(),
            subs: HashMap::new(),
            cursors,
            seen: HashMap::new(),
            tx,
            delivery,
            reports,
            away: false,
            watcher: crate::watcher::Watcher::new(scripts),
            history: false,
        }
    }

    /// Waits for messages still being sent (the background process,
    /// before it exits).
    pub fn flush(&mut self) {
        self.tx = None;
        if let Some(h) = self.delivery.take() {
            let _ = h.join();
        }
    }

    /// What the delivery thread said back: a failure is kept on its alert
    /// (and shown on its row) until that way works again.
    pub fn take_reports(&mut self, store: &mut opentern_core::Store) {
        let got: Vec<Report> = self
            .reports
            .as_ref()
            .map(|r| r.try_iter().collect())
            .unwrap_or_default();
        for r in got {
            self.record(store, r);
        }
    }

    pub(crate) fn record(&mut self, store: &mut opentern_core::Store, r: Report) {
        let Some((a, _)) = self.list.iter().find(|(a, _)| a.id == r.alert_id) else {
            return;
        };
        let mut a = a.clone();
        a.failures.retain(|f| f.channel != r.channel);
        if let Some(reason) = r.error {
            a.failures.push(Failure {
                channel: r.channel.into(),
                reason,
                time: now_ms(),
            });
        }
        if let Some((old, _)) = self.list.iter().find(|(x, _)| x.id == a.id)
            && old.failures != a.failures
        {
            self.save(store, a);
        }
    }

    /// Saves an alert (new ones get their id) and keeps it in the list.
    pub fn save(&mut self, store: &mut opentern_core::Store, mut a: Alert) -> Option<i64> {
        if a.created == 0 {
            a.created = now_ms();
        }
        let result = serde_json::to_string(&a)
            .map_err(opentern_core::Error::from)
            .and_then(|json| store.save_alert(a.id, &json));
        match result {
            Ok(id) => {
                a.id = id;
                self.remember(id, Some(a));
                Some(id)
            }
            Err(e) => {
                crate::diag::crumb(format!("couldn't save an alert: {e}"));
                None
            }
        }
    }

    fn remember(&mut self, id: i64, alert: Option<Alert>) {
        // Loaded in ascending id order; putting a deleted alert back keeps its place.
        match (self.list.binary_search_by_key(&id, |(a, _)| a.id), alert) {
            (Ok(i), Some(a)) => {
                let (old, watch) = &mut self.list[i];
                // Keeping the same input and trigger preserves once-per-bar, throttling
                // and the last timestamped sample across a firing or a display-only edit.
                let same_input = old.condition == a.condition
                    && old.freq == a.freq
                    && old.tf == a.tf
                    && old.symbol == a.symbol
                    && old.list == a.list
                    && old.active == a.active
                    && old.study_spec == a.study_spec;
                *old = a;
                if same_input {
                    return;
                }
                *watch = Watch::default();
            }
            (Err(i), Some(a)) => self.list.insert(i, (a, Watch::default())),
            (Ok(i), None) => {
                self.list.remove(i);
                crate::sound::stop(id);
            }
            (Err(_), None) => {}
        }
        if self
            .list
            .iter()
            .any(|(a, _)| a.id == id && a.active && matches!(a.condition, Condition::Price { .. }))
        {
            self.cursors.insert(id, PriceCursor::armed_at(now_ms()));
        } else {
            self.cursors.remove(&id);
        }
        self.fed.retain(|k, _| k.0 != id);
        self.seen.retain(|k, _| k.0 != id);
        self.subs.retain(|k, _| k.0 != id);
    }

    /// Persist a single command atomically, then publish it and return its inverse.
    fn apply_changes(
        &mut self,
        store: &mut opentern_core::Store,
        changes: &[AlertChange],
    ) -> opentern_core::Result<Vec<AlertChange>> {
        use AlertChange::*;
        let mut rows = Vec::new();
        let mut updates = Vec::new();
        let mut inverse = Vec::new();
        for change in changes {
            let id = change.id();
            let current = self
                .list
                .binary_search_by_key(&id, |(a, _)| a.id)
                .ok()
                .map(|i| &self.list[i].0);
            let (next, reverse) = match (change, current) {
                (Remove(_), Some(a)) => (None, Restore(Box::new(a.clone()))),
                (Restore(a), None) => (Some((**a).clone()), Remove(id)),
                (Edit { from, to }, Some(a)) => {
                    let next = revert_edit(a, from, to);
                    if &next == a {
                        continue;
                    }
                    let reverse = Edit {
                        from: Box::new(next.clone()),
                        to: Box::new(a.clone()),
                    };
                    (Some(next), reverse)
                }
                _ => continue,
            };
            rows.push((id, next.as_ref().map(serde_json::to_string).transpose()?));
            updates.push((id, next));
            inverse.push(reverse);
        }
        if !rows.is_empty() {
            store.apply_alert_rows(&rows)?;
            for (id, next) in updates {
                self.remember(id, next);
            }
        }
        Ok(inverse)
    }

    pub(crate) fn feed_hits(
        &mut self,
        symbol: &str,
        tf: &str,
        update: opentern_data::alert_prices::FeedUpdate,
        now: i64,
        drawing: impl Fn(&Alert) -> Option<Condition>,
    ) -> Vec<(Hit, Option<PriceDecision>)> {
        use opentern_data::alert_prices::FeedUpdate;
        match update {
            FeedUpdate::Tick(t) => self
                .price_hits(symbol, tf, t, now, drawing)
                .into_iter()
                .map(|(i, d)| (Hit::price(i), Some(d)))
                .collect(),
            FeedUpdate::YahooMinute { bar, stream, bucket } => {
                let mut hits = Vec::new();
                let subminute = opentern_core::Timeframe::parse(tf)
                    .and_then(|t| t.millis())
                    .is_some_and(|ms| ms < 60_000);
                for (i, (a, watch)) in self.list.iter_mut().enumerate() {
                    if subminute && a.freq == Freq::OncePerBar {
                        continue;
                    }
                    if a.symbol != symbol || a.tf != tf || !a.active || !matches!(a.condition, Condition::Price { .. })
                    {
                        continue;
                    }
                    if let Some(direction) = self
                        .cursors
                        .entry(a.id)
                        .or_default()
                        .confirm_yahoo_minute(watch, a, bar, stream, bucket, now)
                    {
                        let mut hit = Hit::price(i);
                        hit.yahoo_minute = Some(YahooMinuteConfirmation { bar, direction });
                        hits.push((hit, None));
                    }
                }
                hits
            }
        }
    }

    /// Only these observations may drive a price or drawing-level alert.
    pub(crate) fn price_hits(
        &mut self,
        symbol: &str,
        tf: &str,
        update: opentern_data::alert_prices::Update,
        now: i64,
        drawing: impl Fn(&Alert) -> Option<Condition>,
    ) -> Vec<(usize, PriceDecision)> {
        let mut fired = Vec::new();
        if !update.tick.fresh(now) {
            return fired;
        }
        for (i, (alert, watch)) in self.list.iter_mut().enumerate() {
            if !alert.active || alert.symbol != symbol || alert.tf != tf {
                continue;
            }
            let level = match &alert.condition {
                Condition::Price { value, .. } => *value,
                Condition::Line { .. } => {
                    let adjusted = drawing(alert);
                    let Some(level) = adjusted
                        .as_ref()
                        .unwrap_or(&alert.condition)
                        .line_price(update.tick.exchange_time_ms)
                    else {
                        continue;
                    };
                    level
                }
                _ => continue,
            };
            let point = DecisionTick {
                tick: update.tick,
                level,
                bar_time_ms: update.bar_time_ms,
                stream: update.stream,
            };
            if let Some(evidence) = self
                .cursors
                .entry(alert.id)
                .or_default()
                .observe(watch, alert, point, now)
            {
                fired.push((i, evidence));
            }
        }
        fired
    }

    /// Feeds every active alert what it sees now (`probe`) and returns the
    /// ones that fire, with a script's message if it has one. Expired
    /// alerts are switched off and saved.
    pub fn evaluate(
        &mut self,
        store: &mut opentern_core::Store,
        mut probe: impl FnMut(&Alert, &mut crate::watcher::Watcher, i64) -> crate::watcher::Probe,
    ) -> Vec<Hit> {
        use crate::watcher::Probe;
        let now = now_ms();
        let mut fire: Vec<Hit> = Vec::new();
        let mut expired = Vec::new();
        for i in 0..self.list.len() {
            let a = &self.list[i].0;
            if !a.active {
                continue;
            }
            if a.expired(now) {
                expired.push(i);
                continue;
            }
            if matches!(a.condition, Condition::Price { .. } | Condition::Line { .. }) {
                continue;
            }
            let id = a.id;
            // (symbol, what it sees): one for a plain alert, one per symbol
            // for a watchlist alert.
            let seen_now: Vec<(Option<String>, Probe)> = match &a.list {
                None => vec![(None, probe(a, &mut self.watcher, now))],
                Some(l) => {
                    let a = a.clone();
                    l.symbols
                        .iter()
                        .map(|s| (Some(s.id.clone()), self.watcher.probe_on(&a, &s.id, now)))
                        .collect()
                }
            };
            for (symbol, p) in seen_now {
                let key = (id, symbol.clone().unwrap_or_default());
                match p {
                    Probe::Nothing => {}
                    Probe::Script(raised, forming) => {
                        let a = &self.list[i].0;
                        let Condition::Script { title, .. } = &a.condition else {
                            continue;
                        };
                        let close_only = a.freq == Freq::OncePerBarClose;
                        let first = !self.seen.contains_key(&key);
                        let seen = self.seen.entry(key).or_default();
                        for (time, message, al_title) in raised {
                            let wanted = match title {
                                Some(t) => &al_title == t,
                                None => al_title.is_empty(),
                            };
                            if !wanted || (close_only && time >= forming) {
                                continue;
                            }
                            // Alerts from history don't fire when the alert is
                            // made or the app starts; only new ones do.
                            if seen.insert((time, message.clone())) && !first {
                                fire.push(Hit {
                                    yahoo_minute: None,
                                    i,
                                    message,
                                    symbol: symbol.clone(),
                                });
                            }
                        }
                    }
                    Probe::Values(v, l, b) => {
                        if self.fed.get(&key) == Some(&(v, l, b)) {
                            continue;
                        }
                        self.fed.insert(key.clone(), (v, l, b));
                        let (a, w) = &mut self.list[i];
                        let w = match symbol {
                            None => w,
                            Some(_) => self.subs.entry(key).or_default(),
                        };
                        if w.feed(a, v, l, now, b) {
                            fire.push(Hit {
                                yahoo_minute: None,
                                i,
                                message: String::new(),
                                symbol,
                            });
                        }
                    }
                }
            }
        }
        for i in expired {
            let mut a = self.list[i].0.clone();
            a.active = false;
            self.save(store, a);
        }
        // An "only once" watchlist alert stops at its first symbol.
        let mut once = HashSet::new();
        fire.retain(|h| self.list[h.i].0.freq != Freq::Once || once.insert(h.i));
        fire
    }

    /// Fires alert `i` (on `symbol`, for a watchlist alert): counts it,
    /// logs it, and sends it where it asks. `price` fills `{{close}}`; a
    /// script's own message wins.
    pub fn fire(
        &mut self,
        store: &mut opentern_core::Store,
        hit: Hit,
        price: f64,
        colors: [Rgba; 2],
        decision: Option<PriceDecision>,
    ) -> Fired {
        let Hit {
            i,
            message: script_message,
            symbol,
            yahoo_minute,
        } = hit;
        let now = now_ms();
        let (a, watch) = &mut self.list[i];
        let price = yahoo_minute.map_or_else(|| decision.map_or(price, |d| d.current.tick.price), |c| c.bar.close);
        let sample = decision
            .map(|d| (d.current.tick.price, d.current.level))
            .or_else(|| match &symbol {
                Some(s) => self.subs.get(&(a.id, s.clone())).and_then(|w| w.firing_sample(a.freq)),
                None => watch.firing_sample(a.freq),
            });
        let crossing_ink = match yahoo_minute {
            None => CrossingInk::at_fire(a, sample, colors),
            Some(c) => match c.direction {
                opentern_engine::alerts::Op::CrossingUp => Some(CrossingInk::Up(colors[0])),
                opentern_engine::alerts::Op::CrossingDown => Some(CrossingInk::Down(colors[1])),
                _ => None,
            },
        };
        a.fired += 1;
        a.last_fired = Some(now);
        a.triggered_level = match a.condition {
            Condition::Price { value, .. } => Some(value),
            Condition::Line { .. } => sample.map(|(_, level)| level),
            _ => None,
        }
        .filter(|v| v.is_finite());
        a.triggered_unseen = a.triggered_level.is_some();
        if a.freq == Freq::Once || a.pause_after_fire {
            a.active = false;
        }
        let saved = a.clone();
        let mut a = a.clone();
        let list = a.list.as_ref().map(|l| l.name.clone());
        if let Some(s) = symbol {
            a.symbol = s;
        }
        let ticker = a.symbol.rsplit(':').next().unwrap_or(&a.symbol).to_string();
        let exchange = a.symbol.split_once(':').map(|x| x.0).unwrap_or("").to_string();
        let time = jiff::Timestamp::from_millisecond(now)
            .map(|t| t.to_string())
            .unwrap_or_default();
        let generated = script_message.is_empty() && a.message.trim().is_empty();
        let mut body_prices = Vec::new();
        let message = if !script_message.is_empty() {
            script_message
        } else if a.message.trim().is_empty() {
            format!("{} — {}", ticker, a.condition.summary())
        } else {
            let fill = |s: &str| opentern_engine::alerts::fill_message(s, &ticker, &exchange, &a.tf, price, &time);
            if a.message.contains("{{close}}") {
                let number = fill("{{close}}");
                let mut text = String::new();
                for (i, part) in a.message.split("{{close}}").enumerate() {
                    if i > 0 {
                        let start = text.len();
                        text.push_str(&number);
                        if price.is_finite() {
                            body_prices.push(start..text.len());
                        }
                    }
                    text.push_str(&fill(part));
                }
                text
            } else {
                fill(&a.message)
            }
        };
        // Kept in English, sent in the interface's language.
        let body = if generated {
            format!("{ticker} — {}", condition(&a.condition))
        } else {
            message.clone()
        };
        let name = match (&list, a.name.is_empty()) {
            (_, false) => a.name.clone(),
            (Some(l), true) => format!("{ticker} · {l}"),
            (None, true) => ticker.clone(),
        };
        let f = Fired {
            alert_id: a.id,
            name: name.clone(),
            symbol: a.symbol.clone(),
            time: now,
            message: message.clone(),
            generated: Some(generated),
            level: a.triggered_level,
            market_price: (yahoo_minute.is_none() && price.is_finite()).then_some(price),
            yahoo_minute,
            price_decision: decision,
            crossing_ink,
            body_prices,
        };
        if let Ok(j) = serde_json::to_string(&f)
            && let Err(e) = store.log_alert(a.id, now, &j)
        {
            crate::diag::crumb(format!("couldn't log an alert: {e}"));
        }
        self.log.insert(0, f.clone());
        self.log.truncate(500);
        crate::diag::crumb(format!("alert {} fired", a.id));
        if let Some(tx) = &self.tx {
            let chat = a
                .telegram
                .then(|| store.value(TELEGRAM_CHAT))
                .flatten()
                .filter(|c| !c.trim().is_empty());
            let email = a.email.then(|| email_to(store)).flatten();
            let copy = f.copy();
            let _ = tx.send(Delivery {
                alert_id: a.id,
                title: format!("Opentern: {name}"),
                desktop_body: copy.render(false, true).0,
                #[cfg(windows)]
                symbol: f.symbol.clone(),
                #[cfg(windows)]
                price_image: crossing_ink.map(|ink| {
                    (
                        store.dir().join("cache/alert-price-cards"),
                        crate::toast_prices::PriceBadge {
                            color: ink.color(),
                            level: copy.level,
                            market: copy.market,
                            caption: copy.render(false, false).0,
                        },
                    )
                }),
                // Keep authored webhook payloads intact, including structured JSON.
                webhook_body: (yahoo_minute.is_some() && !generated).then(|| body.clone()),
                body: match yahoo_minute {
                    Some(c) => format!("{} · {body}", c.label()),
                    _ => body,
                },
                notify: a.notify,
                sound: a.sound.then(|| crate::sound::for_alert(store, &a)),
                away: self.away,
                webhook: a.webhook.clone(),
                telegram: a.telegram,
                telegram_chat: chat,
                email_on: a.email,
                email,
            });
        }
        self.save(store, saved);
        f
    }
}

/// [`Condition::summary`] in the interface's language.
pub(crate) fn condition(c: &Condition) -> String {
    let op = |o: &opentern_engine::alerts::Op| tr(o.name()).to_lowercase();
    match c {
        Condition::Price { op: o, value } => trf!("Price {} {}", op(o), num(*value)),
        Condition::Line { op: o, .. } => trf!("Price {} the line", op(o)),
        Condition::Plot {
            title,
            op: o,
            value: Some(v),
            ..
        } => format!("{title} {} {}", op(o), num(*v)),
        Condition::Plot { title, op: o, .. } => trf!("{title} {} the price", op(o)),
        Condition::Script { study, title: None, .. } => trf!("{study}: any alert() call"),
        Condition::Script { .. } => c.summary(),
        Condition::Move { dir, pct, bars } => moved(*dir, *pct, *bars),
    }
}

/// A move as people read it: "Moving up 5% in 3 bars".
fn moved(dir: opentern_engine::alerts::Dir, pct: f64, bars: u32) -> String {
    use opentern_engine::alerts::Dir;
    let p = num(pct);
    match (dir, bars) {
        (Dir::Up, 1) => trf!("Moving up {}% in 1 bar", p),
        (Dir::Up, bars) => trf!("Moving up {}% in {bars} bars", p),
        (Dir::Down, 1) => trf!("Moving down {}% in 1 bar", p),
        (Dir::Down, bars) => trf!("Moving down {}% in {bars} bars", p),
        (Dir::Either, 1) => trf!("Moving up or down {}% in 1 bar", p),
        (Dir::Either, bars) => trf!("Moving up or down {}% in {bars} bars", p),
    }
}

/// What an alert is called where it's listed: the first line of its
/// message, else its name (the agent's alerts have one).
fn title(a: &Alert) -> Option<&str> {
    let message = a.message.lines().map(str::trim).find(|l| !l.is_empty());
    message.or(Some(a.name.trim()).filter(|n| !n.is_empty()))
}

/// What an alert watches, led by its ticker ("SPX price crossing 7788.6"),
/// for the alerts list, whose rows are titled by the message.
fn condition_on(ticker: &str, c: &Condition) -> String {
    let op = |o: &opentern_engine::alerts::Op| tr(o.name()).to_lowercase();
    match c {
        Condition::Price { op: o, value } => trf!("{ticker} price {} {}", op(o), num(*value)),
        Condition::Line { op: o, .. } => trf!("{ticker} price {} the line", op(o)),
        Condition::Plot {
            title,
            op: o,
            value: Some(v),
            ..
        } => format!("{ticker} {title} {} {}", op(o), num(*v)),
        Condition::Plot { title, op: o, .. } => trf!("{ticker} {title} {} the price", op(o)),
        Condition::Script { study, title: None, .. } => trf!("{ticker} {study}: any alert() call"),
        Condition::Script { .. } => format!("{ticker} {}", c.summary()),
        Condition::Move { dir, pct, bars } => format!("{ticker} {}", moved(*dir, *pct, *bars).to_lowercase()),
    }
}

pub(crate) fn num(v: f64) -> String {
    let s = format!("{v:.8}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The email settings, if they're filled in.
pub(crate) fn email_to(store: &opentern_core::Store) -> Option<EmailTo> {
    let get = |k: &str| store.value(k).filter(|v| !v.trim().is_empty());
    Some(EmailTo {
        host: get(EMAIL_HOST)?,
        port: get(EMAIL_PORT).and_then(|p| p.trim().parse().ok()).unwrap_or(587),
        user: get(EMAIL_USER)?,
        to: get(EMAIL_TO)?,
    })
}

/// The open time of the `tf` bar containing `t` (fixed-length intervals;
/// months fall back to days).
fn bucket(tf: &str, t: i64) -> i64 {
    let ms = Timeframe::parse(tf).and_then(|t| t.millis()).unwrap_or(86_400_000);
    t.div_euclid(ms) * ms
}

impl App {
    /// Saves an alert (new ones get their id) and keeps it in the list.
    /// It also keeps what's needed to watch it with no chart: the
    /// symbol's details and, for plot and script alerts, the study.
    pub(crate) fn save_alert(&mut self, mut a: Alert) {
        self.fill_alert_context(&mut a);
        let before = self
            .alerts
            .list
            .iter()
            .find(|(old, _)| old.id == a.id)
            .map(|(old, _)| old.clone());
        if let Some(old) = &before
            && ((!old.active && a.active) || old.condition != a.condition)
        {
            a.triggered_level = None;
            a.triggered_unseen = false;
        }
        if before.as_ref() == Some(&a) {
            return;
        }
        let after = before.as_ref().map(|_| Box::new(a.clone()));
        if let Some(id) = self.alerts.save(&mut self.store, a) {
            let inverse = match (before, after) {
                (Some(old), Some(saved)) => AlertChange::Edit {
                    from: saved,
                    to: Box::new(old),
                },
                _ => AlertChange::Remove(id),
            };
            self.chart.push_alert_undo(vec![inverse]);
        }
    }

    /// Fills an alert's symbol details and study from the charts showing
    /// them (unchanged when no chart has them).
    pub(crate) fn fill_alert_context(&self, a: &mut Alert) {
        let slots = self.slots.iter().flatten().map(|s| &s.chart);
        for c in std::iter::once(&self.chart).chain(slots) {
            if c.symbol.id == a.symbol {
                a.sym = Some(c.symbol.clone());
            }
            let uid = match &a.condition {
                Condition::Plot { uid, .. } | Condition::Script { uid, .. } => *uid,
                _ => continue,
            };
            if let Some(s) = c.studies.iter().find(|s| s.uid == uid) {
                a.study_spec = Some(opentern_engine::alerts::StudySpec {
                    id: s.meta().id.to_string(),
                    inputs: serde_json::to_value(&s.inst.inputs).unwrap_or_default(),
                });
            }
        }
        if a.sym.is_none() {
            a.sym = self
                .watchlists
                .iter()
                .flat_map(|w| w.symbols())
                .find(|s| s.id == a.symbol);
        }
    }

    /// Before the app closes: every alert keeps its symbol and study as
    /// they are now, for the background process.
    pub(crate) fn refresh_alert_context(&mut self) {
        for i in 0..self.alerts.list.len() {
            let mut a = self.alerts.list[i].0.clone();
            self.fill_alert_context(&mut a);
            if a != self.alerts.list[i].0 {
                self.alerts.save(&mut self.store, a);
            }
        }
    }

    /// The active chart's price alerts, for their tags on the price scale
    /// and (when Alert lines are on) their lines. Rebuilt only when
    /// something they show changes.
    pub(crate) fn alert_lines(&mut self) {
        use std::hash::{Hash, Hasher};
        let on = self.chart.style.alert_lines || self.chart.style.alert_tags;
        let show_triggered = self.chart.style.triggered_alert_lines;
        let price_alerts = || {
            self.alerts.list.iter().filter_map(|(a, _)| {
                if a.symbol != self.chart.symbol.id {
                    return None;
                }
                if show_triggered && let Some(level) = a.triggered_level {
                    return Some((a, level, true));
                }
                match a.condition {
                    Condition::Price { value, .. } if on && a.active => Some((a, value, false)),
                    _ => None,
                }
            })
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for (a, value, triggered) in price_alerts() {
            (
                a.id,
                value.to_bits(),
                triggered,
                a.active,
                a.keep_triggered_line,
                a.triggered_unseen,
                a.fired,
                &a.name,
                &a.message,
                &a.condition.summary(),
            )
                .hash(&mut h);
        }
        let sig = h.finish();
        if sig == self.chart.alerts_sig {
            return;
        }
        let lines = price_alerts()
            .map(|(a, price, triggered)| crate::chart::AlertLine {
                id: a.id,
                price,
                triggered,
                hover_generation: (triggered && !a.keep_triggered_line).then_some(a.fired),
                pulse_generation: (triggered && a.triggered_unseen).then_some(a.fired),
                movable: a.active && matches!(a.condition, Condition::Price { .. }),
                label: if triggered {
                    format!(
                        "{} · {}",
                        tr("Triggered"),
                        title(a).map_or_else(|| condition(&a.condition), str::to_string)
                    )
                } else {
                    title(a).map_or_else(|| condition(&a.condition), str::to_string)
                },
            })
            .collect();
        self.chart.alerts = lines;
        self.chart.alerts_sig = sig;
    }

    /// Stop highlighting the observed firing without altering its line or the undo history.
    pub(crate) fn stop_alert_breathing(&mut self, id: i64, generation: u32) {
        let Some((alert, _)) = self.alerts.list.iter().find(|(a, _)| a.id == id) else {
            return;
        };
        if alert.fired != generation || !alert.triggered_unseen || alert.triggered_level.is_none() {
            return;
        }
        let mut updated = alert.clone();
        updated.triggered_unseen = false;
        self.alerts.save(&mut self.store, updated);
    }

    /// Acknowledge just the firing that was actually seen. Do not add a mouse
    /// gesture to the undo stack or discard its redo branch.
    pub(crate) fn acknowledge_alert_line(&mut self, id: i64, generation: u32) {
        let Some((alert, _)) = self.alerts.list.iter().find(|(a, _)| a.id == id) else {
            return;
        };
        if alert.keep_triggered_line || alert.fired != generation || alert.triggered_level.is_none() {
            return;
        }
        let mut updated = alert.clone();
        updated.triggered_level = None;
        updated.triggered_unseen = false;
        self.alerts.save(&mut self.store, updated);
    }

    pub(crate) fn move_alert(&mut self, id: i64, price: f64) {
        let Some((a, _)) = self.alerts.list.iter().find(|(a, _)| a.id == id) else {
            return;
        };
        let mut a = a.clone();
        if let Condition::Price { value, .. } = &mut a.condition
            && *value != price
        {
            *value = price;
            self.save_alert(a);
        }
    }

    pub(crate) fn undo_step(&mut self) {
        self.apply_history(true);
    }

    pub(crate) fn redo_step(&mut self) {
        self.apply_history(false);
    }

    fn apply_history(&mut self, undo: bool) {
        loop {
            let step = if undo { self.chart.undo() } else { self.chart.redo() };
            let Some(crate::chart::Undone::Alerts(changes)) = step else {
                return;
            };
            match self.alerts.apply_changes(&mut self.store, &changes) {
                Ok(inverse) if inverse.is_empty() => continue,
                Ok(inverse) => self.chart.kept_alert(undo, inverse),
                Err(e) => {
                    crate::diag::crumb(format!("couldn't apply alert history: {e}"));
                    self.chart.kept_alert(!undo, changes);
                }
            }
            return;
        }
    }

    /// A bin beside "+": the first click asks (the button turns into a
    /// red "Delete all" for a few seconds), the second deletes every alert.
    fn delete_all_button(&mut self, ui: &mut Ui, t: &Theme) {
        const ARMED: f64 = 4.0;
        let id = egui::Id::new("alerts-delete-all");
        let now = ui.input(|i| i.time);
        let armed = ui
            .data(|d| d.get_temp::<f64>(id))
            .is_some_and(|at| now - at < ARMED && !ui.input(|i| i.key_pressed(egui::Key::Escape)));
        if !armed {
            ui.data_mut(|d| d.remove::<f64>(id));
            if crate::widgets::tool_button(ui, t, crate::icons::ph::TRASH, tr("Delete all alerts"), false, 26.0)
                .clicked()
            {
                ui.data_mut(|d| d.insert_temp(id, now));
            }
            return;
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        let font = theme::medium(12.5);
        let gal = ui.painter().layout_no_wrap(tr("Delete all").to_string(), font, t.neg);
        let (r, resp) = ui.allocate_exact_size(vec2(gal.size().x + 20.0, 26.0), Sense::click());
        let hover = crate::motion::hover(&resp);
        ui.painter()
            .rect_filled(r, CornerRadius::same(7), t.neg.gamma_multiply(0.14 + 0.1 * hover));
        ui.painter().galley(r.center() - gal.size() / 2.0, gal, t.neg);
        let resp = resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tr("Delete all alerts"));
        if resp.clicked() {
            ui.data_mut(|d| d.remove::<f64>(id));
            self.delete_all_alerts();
        }
    }

    pub(crate) fn delete_alert(&mut self, id: i64) {
        self.remove_alerts(&[AlertChange::Remove(id)]);
    }

    pub(crate) fn delete_all_alerts(&mut self) {
        let changes: Vec<_> = self
            .alerts
            .list
            .iter()
            .map(|(a, _)| AlertChange::Remove(a.id))
            .collect();
        self.remove_alerts(&changes);
    }

    fn remove_alerts(&mut self, changes: &[AlertChange]) {
        match self.alerts.apply_changes(&mut self.store, changes) {
            Ok(inverse) => self.chart.push_alert_undo(inverse),
            Err(e) => crate::diag::crumb(format!("couldn't delete alerts: {e}")),
        }
    }

    /// Whether the active chart can answer for this alert itself: its
    /// symbol, live (not its cached bars before the data comes, not a
    /// replay of the past: both fired alerts), and (plot and script
    /// alerts) its study.
    fn on_chart(&self, a: &Alert) -> bool {
        if a.list.is_some()
            || a.symbol != self.chart.symbol.id
            || self.chart.status != opentern_data::hub::Status::Live
            || self.chart.replaying()
        {
            return false;
        }
        match &a.condition {
            Condition::Plot { uid, .. } | Condition::Script { uid, .. } => {
                self.chart.studies.iter().any(|s| s.uid == *uid)
            }
            // Counted in the alert's own bars: the chart's, when it shows
            // that interval and isn't replaying.
            Condition::Move { .. } => a.tf == self.chart.tf.label(),
            Condition::Price { .. } | Condition::Line { .. } => false,
        }
    }

    /// The chart's view of an alert: the value it watches, the level, and
    /// the bar.
    fn chart_probe(&self, a: &Alert, now: i64) -> crate::watcher::Probe {
        use crate::watcher::Probe;
        let Some(close) = self.chart.bars.last().map(|b| b.close) else {
            return Probe::Nothing;
        };
        let b = if a.tf == self.chart.tf.label() {
            self.chart
                .bars
                .last()
                .map(|b| b.time)
                .unwrap_or_else(|| bucket(&a.tf, now))
        } else {
            bucket(&a.tf, now)
        };
        match &a.condition {
            Condition::Price { .. } | Condition::Line { .. } => Probe::Nothing,
            Condition::Plot { uid, plot, value, .. } => {
                let v = self
                    .chart
                    .studies
                    .iter()
                    .find(|s| s.uid == *uid)
                    .and_then(|s| s.inst.out.plots.get(*plot)?.last().copied());
                // Against the close the study saw.
                match v {
                    Some(v) => Probe::Values(v, value.unwrap_or(close), b),
                    None => Probe::Nothing,
                }
            }
            Condition::Move { .. } => {
                let closes = self.chart.raw_closes(a.condition.move_bars() + 1);
                match a.condition.move_from(&closes) {
                    Some((v, l)) => Probe::Values(v, l, b),
                    None => Probe::Nothing,
                }
            }
            Condition::Script { uid, .. } => {
                let forming = self.chart.bars.last().map(|b| b.time).unwrap_or(i64::MAX);
                self.chart
                    .studies
                    .iter()
                    .find(|s| s.uid == *uid)
                    .and_then(|s| crate::watcher::script_alerts(&s.inst))
                    .map_or(Probe::Nothing, |l| Probe::Script(l, forming))
            }
        }
    }

    /// Watchlist alerts follow their list: a symbol added or removed there
    /// is watched or dropped (saved, for the background process). A list
    /// that's gone or renamed leaves its alert's symbols as they were.
    fn follow_lists(&mut self) {
        let mut changed = Vec::new();
        for (a, _) in &self.alerts.list {
            let Some(l) = &a.list else { continue };
            let Some(w) = self.watchlists.iter().find(|w| w.name == l.name) else {
                continue;
            };
            // Compared by id first: this runs every logic pass.
            let ids = w.items.iter().filter_map(|i| match i {
                crate::watchlists::Item::Symbol(s) => Some(s.id.as_str()),
                _ => None,
            });
            let max = crate::dialogs::alert::MAX_LIST;
            if !ids.take(max).eq(l.symbols.iter().map(|s| s.id.as_str())) {
                let mut a = a.clone();
                if let Some(l) = &mut a.list {
                    l.symbols = w.symbols().into_iter().take(max).collect();
                }
                changed.push(a);
            }
        }
        for a in changed {
            self.alerts.save(&mut self.store, a);
        }
    }

    /// Every frame: checks alerts against new values and fires them. The
    /// chart answers for alerts on its symbol and studies; the watcher
    /// follows the rest (other symbols, studies no longer on the chart).
    pub(crate) fn poll_alerts(&mut self) {
        self.alerts.take_reports(&mut self.store);
        self.follow_lists();
        let off: Vec<Alert> = self
            .alerts
            .list
            .iter()
            .map(|(a, _)| a)
            .filter(|a| a.active && !self.on_chart(a))
            .cloned()
            .collect();
        let hub = self.hub.sender();
        self.alerts.watcher.set_scripts_dir(self.scripts_dir());
        self.alerts.watcher.sync(off.iter(), &|r| {
            let _ = hub.send(r);
        });
        let now = now_ms();
        self.drain_price_alerts();
        let mut probes: HashMap<i64, crate::watcher::Probe> = self
            .alerts
            .list
            .iter()
            .filter(|(a, _)| a.active && self.on_chart(a))
            .map(|(a, _)| (a.id, self.chart_probe(a, now)))
            .collect();
        let fire = self
            .alerts
            .evaluate(&mut self.store, |a, w, now| match probes.remove(&a.id) {
                Some(p) => p,
                None => w.probe(a, now),
            });
        for hit in fire {
            if self.alerts.list[hit.i].0.active {
                self.fire_alert(hit, None);
            }
        }
    }

    pub(crate) fn drain_price_alerts(&mut self) {
        for (symbol, tf, batch) in self.alerts.watcher.price_batches() {
            for update in batch {
                let chart = &self.chart;
                let hits = self.alerts.feed_hits(&symbol, &tf, update, now_ms(), |a| {
                    if chart.symbol.id == symbol
                        && let Condition::Line {
                            drawing: Some(id), op, ..
                        } = &a.condition
                    {
                        chart
                            .drawings
                            .iter()
                            .find(|d| d.id == *id)
                            .and_then(|d| line_condition(d, *op))
                    } else {
                        None
                    }
                });
                for (hit, decision) in hits {
                    self.fire_alert(hit, decision);
                }
            }
        }
    }

    fn fire_alert(&mut self, hit: Hit, decision: Option<PriceDecision>) {
        let alert = &self.alerts.list[hit.i].0;
        let symbol = hit.symbol.as_deref().unwrap_or(&alert.symbol);
        let price = decision
            .map(|d| d.current.tick.price)
            .or_else(|| self.last_price(symbol))
            .or_else(|| self.alerts.watcher.price(symbol))
            .unwrap_or(f64::NAN);
        let live = std::iter::once(&self.chart)
            .chain(self.slots.iter().flatten().map(|s| &s.chart))
            .map(|c| (c.symbol.id.as_str(), c.tf, &c.style));
        let saved = self
            .ws
            .list
            .iter()
            .filter_map(|ws| ws.saved.as_ref())
            .flat_map(alert_text::saved_charts);
        let colors = alert_text::palette(symbol, &alert.tf, live.chain(saved));
        let ring = alert.sound.then_some(alert.id);
        let f = self.alerts.fire(&mut self.store, hit, price, colors, decision);
        let (body, ink) = f.display(false);
        self.notify_firing_with_ring(&f.name, &body, ink, ring);
        self.egui_ctx.request_repaint();
    }

    /// Alerts that fired while the app was closed: one notification.
    pub(crate) fn alerts_fired_away(&mut self) {
        let key = crate::daemon::FIRED_AWAY;
        let n: u64 = self.store.value(key).and_then(|v| v.parse().ok()).unwrap_or(0);
        if n == 0 {
            return;
        }
        let _ = self.store.set_value(key, "0");
        let title = if n == 1 {
            nt!("An alert fired while Opentern was closed").to_string()
        } else {
            msg!("{n} alerts fired while Opentern was closed")
        };
        self.notify_firing(&title, "", None);
    }

    /// The window is closing: alerts carry on in the background process
    /// if that's on and any is active.
    pub(crate) fn alerts_on_exit(&mut self) {
        self.refresh_alert_context();
        let Some(lock) = self.app_lock.take() else { return };
        drop(lock);
        let active = self.alerts.list.iter().any(|(a, _)| a.active);
        let importing = opentern_core::transfer::pending(self.store.dir());
        if active && !importing && crate::daemon::background_on(&self.store) && !crate::app::headless() {
            crate::daemon::spawn(self.store.dir(), self.demo);
        }
    }

    /// The email settings, if they're filled in.
    pub(crate) fn email_to(&self) -> Option<EmailTo> {
        email_to(&self.store)
    }

    /// The Alerts widget: every alert, its state, and what it does.
    pub(crate) fn alerts_widget(&mut self, ui: &mut Ui, t: &Theme) {
        use crate::icons::ph;
        let history = self.alerts.history;
        ui.horizontal(|ui| {
            let title = if history {
                trc("alerts", "History")
            } else {
                tr("Alerts")
            };
            ui.label(egui::RichText::new(title).font(theme::semibold(14.0)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if history {
                    if crate::widgets::tool_button(ui, t, ph::CLOCK_COUNTER_CLOCKWISE, tr("Back to alerts"), true, 26.0)
                        .clicked()
                    {
                        self.alerts.history = false;
                    }
                    if !self.alerts.log.is_empty()
                        && crate::widgets::tool_button(ui, t, ph::TRASH, tr("Clear history"), false, 26.0).clicked()
                    {
                        if let Err(e) = self.store.clear_alert_log() {
                            crate::diag::crumb(format!("couldn't clear the alert log: {e}"));
                        }
                        self.alerts.log.clear();
                    }
                    return;
                }
                if crate::widgets::tool_button(ui, t, ph::PLUS, tr("Create alert (Alt+A)"), false, 26.0).clicked() {
                    self.open_alert_dialog(None);
                }
                if !self.alerts.list.is_empty() {
                    self.delete_all_button(ui, t);
                }
                if crate::widgets::tool_button(ui, t, ph::CLOCK_COUNTER_CLOCKWISE, tr("Show history"), false, 26.0)
                    .clicked()
                {
                    self.alerts.history = true;
                }
            });
        });
        ui.add_space(6.0);
        if history {
            self.alert_history(ui, t);
            return;
        }
        if self.alerts.list.is_empty() {
            crate::widgets::empty_state(ui, t, crate::icons::ph::ALARM, tr("No alerts yet"));
            return;
        }
        let mut edit = None;
        let mut delete = None;
        let mut toggle = None;
        let now = now_ms();
        egui::ScrollArea::vertical().id_salt("alerts-list").show(ui, |ui| {
            // Rounded rows that light up under the pointer, as the
            // watchlist's; no rules between them.
            ui.spacing_mut().item_spacing.y = 2.0;
            for (a, _) in self.alerts.list.iter().rev() {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 70.0), Sense::click());
                let p = ui.painter();
                // Pointer inside, not `hovered()`: the buttons would steal it.
                let inside = ui.rect_contains_pointer(r);
                let hover = crate::motion::hover_if(&resp, inside);
                p.rect_filled(
                    r,
                    CornerRadius::same(8),
                    crate::motion::with_alpha(t.hover_wash(), hover),
                );
                let (state, c) = if a.expired(now) {
                    (tr("Expired"), t.text3)
                } else if a.active {
                    (tr("Active"), t.pos)
                } else if a.fired > 0 && a.freq == Freq::Once {
                    (tr("Triggered"), t.warn)
                } else {
                    (tr("Stopped"), t.text3)
                };
                // Its message (else its name), what it watches with the
                // ticker, then its state: each line its own step down, with
                // room above and below. With neither, the ticker is the title.
                let (y1, y2, y3) = (r.top() + 19.0, r.top() + 38.0, r.top() + 55.0);
                p.circle_filled(pos2(r.left() + 13.0, y1), 3.5, c);
                let ticker = a
                    .list
                    .as_ref()
                    .map(|list| list.name.as_str())
                    .unwrap_or_else(|| a.symbol.rsplit(':').next().unwrap_or(&a.symbol));
                let (name, what) = match title(a) {
                    Some(m) => (m.to_string(), condition_on(ticker, &a.condition)),
                    None => (ticker.to_string(), condition(&a.condition)),
                };
                // Clear of the buttons that show on hover.
                let room = r.width() - 28.0 - if inside { 84.0 } else { 8.0 };
                let font = theme::medium(13.5);
                let name = crate::format::elide_to(p, &name, &font, room);
                p.text(pos2(r.left() + 26.0, y1), Align2::LEFT_CENTER, name, font, t.text);
                let font = theme::regular(12.5);
                let what = crate::format::elide_to(p, &what, &font, r.width() - 34.0);
                p.text(pos2(r.left() + 26.0, y2), Align2::LEFT_CENTER, what, font, t.text2);
                let failed = a.failures.first().map(|f| {
                    let more = a.failures.len() - 1;
                    let one = format!("{} {}: {}", crate::icons::ph::WARNING, tr(&f.channel), trm(&f.reason));
                    if more > 0 { format!("{one} +{more}") } else { one }
                });
                let (line, c) = match (self.alerts.watcher.error(a.id), failed) {
                    (Some(e), _) if a.active => (trm(e).into_owned(), t.warn),
                    // A way of telling you that didn't work last time (issue #44).
                    (_, Some(f)) => (f, t.warn),
                    _ if a.active
                        && matches!(a.condition, Condition::Price { .. } | Condition::Line { .. })
                        && !self.alerts.cursors.get(&a.id).is_some_and(|c| c.has_fresh_tick(now)) =>
                    {
                        (tr("Waiting for a fresh timestamped price").into(), t.text3)
                    }
                    _ => (trf!("{state} · {} · fired {}×", tr(a.freq.name()), a.fired), t.text3),
                };
                if !a.failures.is_empty() {
                    let tip: Vec<String> = a
                        .failures
                        .iter()
                        .map(|f| {
                            let when = jiff::Timestamp::from_millisecond(f.time)
                                .map(|ts| crate::i18n::date(&ts.to_zoned(jiff::tz::TimeZone::system()), "%-d %b %H:%M"))
                                .unwrap_or_default();
                            format!("{}: {} · {when}", tr(&f.channel), trm(&f.reason))
                        })
                        .collect();
                    resp.clone().on_hover_text(tip.join("\n"));
                }
                p.text(
                    pos2(r.left() + 26.0, y3),
                    Align2::LEFT_CENTER,
                    line,
                    theme::regular(11.5),
                    c,
                );
                if inside {
                    // Pause/resume, edit and delete, on hover.
                    let mut x = r.right() - 4.0;
                    for (glyph, what) in [
                        (crate::icons::ph::TRASH, 2),
                        (crate::icons::ph::PENCIL_SIMPLE, 1),
                        (
                            if a.active {
                                crate::icons::ph::PAUSE
                            } else {
                                crate::icons::ph::PLAY
                            },
                            0,
                        ),
                    ] {
                        let br = egui::Rect::from_center_size(pos2(x - 13.0, y1), vec2(26.0, 26.0));
                        x -= 28.0;
                        let b = ui.interact(br, ui.id().with((a.id, what)), Sense::click());
                        let col = crate::motion::with_alpha(
                            crate::motion::lerp_color(t.text2, t.text, crate::motion::hover(&b)),
                            hover,
                        );
                        ui.painter()
                            .text(br.center(), Align2::CENTER_CENTER, glyph, theme::regular(14.0), col);
                        if b.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            match what {
                                0 => toggle = Some(a.id),
                                1 => edit = Some(a.id),
                                _ => delete = Some(a.id),
                            }
                        }
                    }
                }
                if resp.double_clicked() {
                    edit = Some(a.id);
                }
            }
        });
        if let Some(id) = toggle
            && let Some((a, _)) = self.alerts.list.iter().find(|(a, _)| a.id == id)
        {
            let mut a = a.clone();
            a.active = !a.active;
            if a.active && a.expired(now) {
                a.expires = None;
            }
            self.save_alert(a);
        }
        if let Some(id) = edit
            && let Some((a, _)) = self.alerts.list.iter().find(|(a, _)| a.id == id)
        {
            self.open_alert_dialog(Some(a.clone()));
        }
        if let Some(id) = delete {
            self.delete_alert(id);
        }
    }

    /// What fired, newest first: the alert's name and when, then its message.
    fn alert_history(&mut self, ui: &mut Ui, t: &Theme) {
        if self.alerts.log.is_empty() {
            crate::widgets::empty_state(
                ui,
                t,
                crate::icons::ph::CLOCK_COUNTER_CLOCKWISE,
                tr("Nothing has fired yet"),
            );
            return;
        }
        const ROW: f32 = 52.0;
        let tz = self.chart.tz.clone();
        let n = self.alerts.log.len();
        egui::ScrollArea::vertical()
            .id_salt("alert-history")
            .auto_shrink([false; 2])
            .show_rows(ui, ROW, n, |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for k in range {
                    let f = &self.alerts.log[k];
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(
                        r,
                        CornerRadius::same(8),
                        crate::motion::with_alpha(t.hover_wash(), crate::motion::hover(&resp)),
                    );
                    let time = jiff::Timestamp::from_millisecond(f.time)
                        .map(|ts| crate::i18n::date(&ts.to_zoned(tz.clone()), "%d %b %H:%M:%S"))
                        .unwrap_or_default();
                    let (y1, y2) = (r.top() + 17.0, r.top() + 36.0);
                    let small = theme::regular(11.5);
                    let tw = p.layout_no_wrap(time.clone(), small.clone(), t.text3).size().x;
                    p.text(pos2(r.right() - 10.0, y1), Align2::RIGHT_CENTER, time, small, t.text3);
                    let font = theme::medium(13.5);
                    let name = crate::format::elide_to(p, &f.name, &font, r.width() - tw - 30.0);
                    p.text(pos2(r.left() + 10.0, y1), Align2::LEFT_CENTER, name, font, t.text);
                    let font = theme::regular(12.5);
                    let (message, ink) = f.display(true);
                    let mut job = text_job(&message, ink.as_ref(), font.clone(), t.text2);
                    job.wrap.max_width = (r.width() - 20.0).max(1.0);
                    job.wrap.max_rows = 1;
                    job.wrap.break_anywhere = true;
                    let line = p.layout_job(job);
                    let clipped = line.elided;
                    p.galley(pos2(r.left() + 10.0, y2 - line.size().y * 0.5), line, t.text2);
                    if clipped || f.price_decision.is_some() {
                        resp.on_hover_ui(|ui| {
                            ui.label(text_job(&message, ink.as_ref(), font, t.text2));
                            if let Some(d) = f.price_decision {
                                for (label, p) in [("Previous tick", d.previous), ("Trigger tick", Some(d.current))] {
                                    if let Some(p) = p {
                                        let time = jiff::Timestamp::from_millisecond(p.tick.exchange_time_ms)
                                            .map(|s| {
                                                format!(
                                                    "{}.{:03} {}",
                                                    s.to_zoned(tz.clone()).strftime("%Y-%m-%d %H:%M:%S"),
                                                    p.tick.exchange_time_ms.rem_euclid(1000),
                                                    s.to_zoned(tz.clone()).strftime("%Z")
                                                )
                                            })
                                            .unwrap_or_else(|_| p.tick.exchange_time_ms.to_string());
                                        ui.label(format!(
                                            "{}  {} · {} · {:?}",
                                            tr(label),
                                            num(p.tick.price),
                                            time,
                                            p.tick.source
                                        ));
                                    }
                                }
                            }
                        });
                    }
                }
            });
    }
}

/// A line drawing as an alert condition (`None` for other tools).
pub fn line_condition(d: &crate::chart::draw::Drawing, op: opentern_engine::alerts::Op) -> Option<Condition> {
    let (a, b) = (d.pts.first()?, d.pts.get(1).or(d.pts.first())?);
    let (extend, t1, p1, t2, p2) = match d.tool {
        Tool::TrendLine => (false, a.t, a.p, b.t, b.p),
        Tool::Ray | Tool::ExtendedLine => (true, a.t, a.p, b.t, b.p),
        Tool::HorizontalLine | Tool::HorizontalRay => (true, 0, a.p, 1, a.p),
        _ => return None,
    };
    Some(Condition::Line {
        op,
        t1,
        p1,
        t2,
        p2,
        extend,
        drawing: Some(d.id),
    })
}

#[cfg(test)]
mod tests {

    #[test]
    fn email_errors_are_plain() {
        let to = EmailTo {
            host: "smtp.example.invalid".into(),
            port: 587,
            user: "not an address".into(),
            to: "you@example.com".into(),
        };
        let e = send_email(&to, "pw", "s", "b").unwrap_err();
        assert!(e.contains("isn't an email address"), "{e}");
    }

    use super::*;

    #[test]
    fn old_alert_history_retains_its_text_and_does_not_invent_a_direction() {
        let old = |message: &str| {
            serde_json::from_value::<Fired>(serde_json::json!({
                "alert_id": 9, "name": "TST", "symbol": "TEST:TST", "time": 1, "message": message
            }))
            .unwrap()
        };
        let (text, ink) = old("TST — Price crossing 10").display(false);
        assert_eq!(text, "Crossing 10");
        assert!(ink.is_none());
        let (text, ink) = old("check 10\nthen 11").display(false);
        assert_eq!(text, "check 10\nthen 11");
        assert!(ink.is_none());
        let mut up = old("TST — Price crossing 10");
        up.level = Some(10.0);
        up.market_price = Some(10.5);
        up.crossing_ink = Some(CrossingInk::Up(Rgba(0xff0011)));
        let (text, ink) = up.display(false);
        assert_eq!(text, "Crossing up 10 · Market price 10.5");
        let ink = ink.unwrap();
        assert_eq!(
            ink.ranges.iter().map(|r| &text[r.clone()]).collect::<Vec<_>>(),
            ["10", "10.5"]
        );
    }

    #[test]
    fn triggered_alert_lines_acknowledge_only_a_visited_unpinned_firing() {
        use crate::drive::Driver;
        use opentern_engine::alerts::Op;
        let mut d = Driver::new("alert-visited-generations");
        d.app.chart.style.triggered_alert_lines = true;
        let scale = &d.app.chart.panes[0].scale;
        let levels = [scale.lo * 0.7 + scale.hi * 0.3, scale.lo * 0.3 + scale.hi * 0.7];
        for (i, level) in levels.into_iter().enumerate() {
            d.app.save_alert(Alert {
                symbol: d.app.chart.symbol.id.clone(),
                active: false,
                fired: 1,
                triggered_level: Some(level),
                keep_triggered_line: i == 1,
                condition: Condition::Price {
                    op: Op::Crossing,
                    value: level,
                },
                notify: false,
                sound: false,
                ..Alert::default()
            });
        }
        for _ in 0..3 {
            d.frame(vec![]);
        }
        let tag = |d: &Driver, idx: usize| {
            let id = d.app.alerts.list[idx].0.id;
            d.app
                .chart_ui
                .alert_tags
                .iter()
                .find(|(tag, _)| *tag == id)
                .expect("a triggered price tag")
                .1
                .center()
        };
        let away = d.at(0.5, 0.05);
        d.move_to(away);
        assert!(d.app.alerts.list.iter().all(|(a, _)| a.triggered_level.is_some()));
        d.move_to(tag(&d, 1));
        d.move_to(away);
        assert_eq!(d.app.alerts.list[1].0.triggered_level, Some(levels[1]), "pinned");
        d.move_to(tag(&d, 0));
        assert_eq!(
            d.app.alerts.list[0].0.triggered_level,
            Some(levels[0]),
            "still hovering"
        );
        d.move_to(away);
        assert_eq!(d.app.alerts.list[0].0.triggered_level, None);
        assert_eq!(d.app.alerts.list[0].0.fired, 1);
        assert_eq!(d.app.alerts.list[1].0.triggered_level, Some(levels[1]));
    }

    /// Native windows can deliver both sides of a short visit in one repaint.
    /// Passive hover should work when a different window has keyboard focus.
    #[test]
    fn temporary_alert_visits_survive_batched_input_and_background_hover() {
        use crate::drive::Driver;
        use egui::{Event, RawInput, Rect};
        use opentern_engine::alerts::Op;
        let mut d = Driver::new("alert-visit-pointer-path");
        d.app.chart.style.triggered_alert_lines = true;
        let scale = &d.app.chart.panes[0].scale;
        let levels = [0.7 * scale.lo + 0.3 * scale.hi, 0.3 * scale.lo + 0.7 * scale.hi];
        for level in levels {
            d.app.save_alert(Alert {
                symbol: d.app.chart.symbol.id.clone(),
                active: false,
                fired: 1,
                triggered_level: Some(level),
                triggered_unseen: true,
                keep_triggered_line: false,
                condition: Condition::Price {
                    op: Op::Crossing,
                    value: level,
                },
                notify: false,
                sound: false,
                ..Alert::default()
            });
        }
        for _ in 0..3 {
            d.frame(vec![]);
        }
        let tags: Vec<_> = d.app.chart_ui.alert_tags.iter().map(|(_, r)| r.center()).collect();
        assert_eq!(tags.len(), 2);
        let away = d.at(0.5, 0.05);
        d.move_to(away);
        let run = |d: &mut Driver, focused: bool, events: Vec<Event>| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, d.screen)),
                focused,
                events,
                ..Default::default()
            };
            let _ = d.ctx.run_ui(raw, |ui| {
                d.app.run_logic(ui.ctx());
                d.app.frame(ui);
            });
        };
        // Hovering two tags in one event batch must acknowledge both on exit.
        run(
            &mut d,
            true,
            vec![
                Event::PointerMoved(tags[0]),
                Event::PointerMoved(tags[1]),
                Event::PointerMoved(away),
            ],
        );
        assert!(
            d.app.alerts.list.iter().all(|(a, _)| a.triggered_level.is_none()),
            "both observed visits must clear"
        );
        // Restore the same two rows as a new firing; no synthetic event may clear them.
        for (i, level) in levels.into_iter().enumerate() {
            let mut a = d.app.alerts.list[i].0.clone();
            a.fired += 1;
            a.triggered_level = Some(level);
            a.triggered_unseen = true;
            d.app.alerts.save(&mut d.app.store, a);
        }
        run(&mut d, true, vec![]);
        run(&mut d, false, vec![Event::PointerMoved(tags[0])]);
        let a = &d.app.alerts.list[0].0;
        let b = &d.app.alerts.list[1].0;
        assert_ne!(
            a.triggered_unseen, b.triggered_unseen,
            "the hovered firing alone stops breathing without keyboard focus"
        );
        assert!(a.triggered_level.is_some() && b.triggered_level.is_some());
        run(&mut d, false, vec![Event::PointerMoved(away)]);
        assert_eq!(
            d.app
                .alerts
                .list
                .iter()
                .filter(|(a, _)| a.triggered_level.is_some())
                .count(),
            1
        );
    }

    #[test]
    fn watchlist_alerts_undo_and_redo_as_one_delete_all_step() {
        use crate::drive::Driver;
        use opentern_engine::alerts::{Dir, ListTarget};
        let mut d = Driver::new("alert-list-undo-history");
        let list = ListTarget {
            name: "Mine".into(),
            symbols: vec![opentern_core::Symbol::bare("TEST:AAA")],
        };
        d.app.save_alert(Alert {
            list: Some(list.clone()),
            condition: Condition::Move {
                dir: Dir::Up,
                pct: 5.0,
                bars: 1,
            },
            freq: Freq::OncePerBar,
            fired: 3,
            last_fired: Some(19),
            active: false,
            notify: false,
            sound: false,
            ..Alert::default()
        });
        let orig = d.app.alerts.list[0].0.clone();
        d.app.undo_step();
        assert!(d.app.alerts.list.is_empty());
        d.app.redo_step();
        assert_eq!(d.app.alerts.list[0].0, orig);
        let mut edit = orig.clone();
        edit.list.as_mut().unwrap().name = "Other".into();
        d.app.save_alert(edit.clone());
        d.app.undo_step();
        assert_eq!(d.app.alerts.list[0].0, orig);
        d.app.redo_step();
        assert_eq!(d.app.alerts.list[0].0, edit);
        d.app.save_alert(Alert {
            active: false,
            notify: false,
            sound: false,
            ..Alert::default()
        });
        let states: Vec<_> = d.app.alerts.list.iter().map(|(a, _)| a.clone()).collect();
        d.app.delete_all_alerts();
        assert!(d.app.store.alerts().is_empty());
        d.app.undo_step();
        assert_eq!(
            d.app.alerts.list.iter().map(|(a, _)| a.clone()).collect::<Vec<_>>(),
            states
        );
        d.app.redo_step();
        assert!(d.app.store.alerts().is_empty());
    }

    #[test]
    fn a_confirmed_soxx_alert_is_stored_and_delivered_separately_from_ticks() {
        use opentern_data::alert_prices::FeedUpdate;
        use opentern_engine::alerts::Op;
        let dir = std::env::temp_dir().join(format!("opentern-yahoo-minute-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = opentern_core::Store::open(&dir).unwrap();
        let mut alerts = Alerts::load(&store, dir.join("scripts"));
        let start = now_ms().div_euclid(60_000) * 60_000 + 60_000;
        let bar = opentern_core::Bar {
            time: start,
            open: 131.21,
            high: 131.375,
            low: 131.05,
            close: 131.17,
            volume: 174097.0,
        };
        let mk = |bar: opentern_core::Bar| FeedUpdate::YahooMinute {
            bar,
            stream: 1,
            bucket: bar.time,
        };
        let a = Alert {
            symbol: "NASDAQ:SOXX".into(),
            tf: "1m".into(),
            active: true,
            freq: Freq::Once,
            condition: Condition::Price {
                op: Op::Crossing,
                value: 131.10,
            },
            notify: false,
            sound: false,
            ..Alert::default()
        };
        alerts.save(&mut store, a);
        assert!(
            alerts
                .feed_hits("OTHER", "1m", mk(bar), start + 64_000, |_| None)
                .is_empty()
        );
        let mut hits = alerts.feed_hits("NASDAQ:SOXX", "1m", mk(bar), start + 64_000, |_| None);
        assert_eq!(hits.len(), 1);
        let (hit, tick) = hits.pop().unwrap();
        assert!(tick.is_none());
        let f = alerts.fire(
            &mut store,
            hit,
            f64::NAN,
            [Rgba::hex(0xff00), Rgba::hex(0xff0000)],
            tick,
        );
        assert!(f.market_price.is_none() && f.price_decision.is_none());
        let ev = f.yahoo_minute.unwrap();
        assert_eq!((ev.bar, ev.direction), (bar, Op::CrossingDown));
        assert!(f.display(false).0.contains(&ev.label()));
        assert!(f.copy().render(false, true).0.contains(&ev.label()));
        assert_eq!(alerts.list[0].0.fired, 1);
        assert!(!alerts.list[0].0.active);
        let loaded = Alerts::load(&store, dir.join("scripts"));
        assert_eq!(loaded.log[0].yahoo_minute, Some(ev));
        assert!(
            alerts
                .feed_hits("NASDAQ:SOXX", "1m", mk(bar), start + 65_000, |_| None)
                .is_empty()
        );
        // Rearming, editing and restarting must not recover the minute that just ended.
        let past = now_ms().div_euclid(60_000) * 60_000 - 60_000;
        let mut a = alerts.list[0].0.clone();
        a.active = true;
        a.created = past - 60_000;
        alerts.save(&mut store, a.clone());
        let past_bar = opentern_core::Bar { time: past, ..bar };
        assert!(
            alerts
                .feed_hits("NASDAQ:SOXX", "1m", mk(past_bar), now_ms(), |_| None)
                .is_empty()
        );
        a.condition = Condition::Price {
            op: Op::CrossingDown,
            value: 131.11,
        };
        alerts.save(&mut store, a);
        assert!(
            alerts
                .feed_hits("NASDAQ:SOXX", "1m", mk(past_bar), now_ms(), |_| None)
                .is_empty()
        );
        let mut restarted = Alerts::load(&store, dir.join("scripts"));
        assert!(
            restarted
                .feed_hits("NASDAQ:SOXX", "1m", mk(past_bar), now_ms(), |_| None)
                .is_empty()
        );
    }

    #[test]
    fn failure_reasons_are_short_and_keep_no_secret() {
        assert_eq!(http_reason(&ureq::Error::StatusCode(502)), "HTTP 502");
        assert_eq!(http_reason(&ureq::Error::HostNotFound), "Host not found");
        let refused = ureq::Error::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
        assert_eq!(http_reason(&refused), "Connection refused");
        assert_eq!(clip("\n  first line\nsecond"), "first line");
        let long = "x".repeat(200);
        assert_eq!(clip(&long).chars().count(), 80);
        // Telegram's own words, with the token taken out.
        let token = "123:SECRET";
        assert!(!clip(&format!("Unauthorized for bot{token}").replace(token, "…")).contains("SECRET"));
    }

    /// A way of telling the person that failed shows on the alert's row,
    /// and goes once it works again.
    #[test]
    fn a_failed_delivery_shows_on_the_row_until_it_works() {
        let mut d = crate::drive::Driver::new("alert-failure-row");
        d.app.save_alert(Alert {
            symbol: "BINANCE:BTCUSDT".into(),
            message: "Breakout".into(),
            webhook: "https://example.invalid/hook".into(),
            ..Alert::default()
        });
        let id = d.app.alerts.list[0].0.id;
        d.app.layout.widget = Some(crate::shell::Widget::Alerts);
        let fail = |error: Option<&str>| Report {
            alert_id: id,
            channel: "Webhook",
            error: error.map(str::to_string),
        };
        d.app.alerts.record(&mut d.app.store, fail(Some("HTTP 502")));
        d.frame(vec![]);
        let texts = d.texts().join("\n");
        assert!(texts.contains("Webhook: HTTP 502"), "{texts}");
        // Kept with the alert (the background helper's show on opening).
        let saved = d.app.store.alerts();
        assert!(saved.iter().any(|(_, j)| j.contains("HTTP 502")));
        d.app.alerts.record(&mut d.app.store, fail(None));
        d.frame(vec![]);
        let texts = d.texts().join("\n");
        assert!(!texts.contains("HTTP 502"), "{texts}");
        assert!(d.app.alerts.list[0].0.failures.is_empty());
        assert!(
            texts.contains("fired") || texts.contains(tr("Waiting for a fresh timestamped price")),
            "{texts}"
        );
    }

    /// An alert that fired keeps its memory: "once per bar" means once,
    /// though firing saves it (its count).
    #[test]
    fn once_per_bar_fires_once_even_after_saving() {
        let dir = std::env::temp_dir().join(format!("opentern-alerts-once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = opentern_core::Store::open(&dir).unwrap();
        let mut alerts = Alerts::load(&store, dir.join("scripts"));
        alerts.save(
            &mut store,
            Alert {
                symbol: "TEST:X".into(),
                tf: "1h".into(),
                condition: Condition::Price {
                    op: opentern_engine::alerts::Op::GreaterThan,
                    value: 10.0,
                },
                freq: Freq::OncePerBar,
                notify: false,
                sound: false,
                ..Alert::default()
            },
        );
        let bar = bucket("1h", now_ms());
        let mut fired = 0;
        let now = now_ms();
        for (seq, price) in [11.0, 11.5, 12.0, 12.5].into_iter().enumerate() {
            let tick = opentern_core::price_tick::PriceTick {
                price,
                exchange_time_ms: now + seq as i64,
                source: opentern_core::price_tick::PriceSource::BinanceSpotAggTrade,
                sequence: Some(seq as i64),
            };
            let update = opentern_data::alert_prices::Update {
                tick,
                bar_time_ms: bar,
                stream: 1,
            };
            for (i, decision) in alerts.price_hits("TEST:X", "1h", update, tick.exchange_time_ms, |_| None) {
                let colors = alert_text::background_colors(None, &alerts.list[i].0);
                alerts.fire(&mut store, Hit::price(i), price, colors, Some(decision));
                fired += 1;
            }
        }
        assert_eq!(fired, 1, "fired again in the same bar");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A watchlist alert on a change in %: each symbol is watched on its
    /// own, and only the one that moved fires, named in the log.
    #[test]
    fn a_watchlist_alert_fires_per_symbol() {
        use opentern_core::{Bar, Symbol};
        use opentern_engine::alerts::{Dir, ListTarget};
        let dir = std::env::temp_dir().join(format!("opentern-alerts-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = opentern_core::Store::open(&dir).unwrap();
        let mut alerts = Alerts::load(&store, dir.join("scripts"));
        let syms = vec![Symbol::bare("TEST:AAA"), Symbol::bare("TEST:BBB")];
        alerts.save(
            &mut store,
            Alert {
                tf: "1D".into(),
                condition: Condition::Move {
                    dir: Dir::Up,
                    pct: 5.0,
                    bars: 1,
                },
                freq: Freq::OncePerBar,
                list: Some(ListTarget {
                    name: "Mine".into(),
                    symbols: syms.clone(),
                }),
                notify: false,
                sound: false,
                ..Alert::default()
            },
        );
        let sent = std::cell::RefCell::new(Vec::new());
        let list: Vec<Alert> = alerts.list.iter().map(|(a, _)| a.clone()).collect();
        alerts.watcher.sync(list.iter(), &|r| sent.borrow_mut().push(r));
        let sessions: Vec<(u64, String)> = sent
            .borrow()
            .iter()
            .filter_map(|r| match r {
                opentern_data::Request::Open { chart, symbol, .. } => Some((*chart, symbol.id.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(sessions.len(), 2, "a session per symbol");
        let day = 86_400_000;
        let now = now_ms() / day * day;
        let bar = |t: i64, c: f64| Bar {
            time: t,
            open: c,
            high: c,
            low: c,
            close: c,
            volume: 1.0,
        };
        for (session, id) in &sessions {
            // AAA up 8% today, BBB up 1%.
            let today = if id == "TEST:AAA" { 108.0 } else { 101.0 };
            alerts.watcher.apply(opentern_data::Event::Bars {
                chart: *session,
                bars: vec![bar(now - day, 100.0), bar(now, today)],
                complete: true,
            });
            alerts.watcher.apply(opentern_data::Event::Status {
                chart: *session,
                status: opentern_data::hub::Status::Live,
            });
        }
        let hits = alerts.evaluate(&mut store, |a, w, now| w.probe(a, now));
        let on: Vec<_> = hits.iter().map(|h| h.symbol.clone()).collect();
        assert_eq!(on, [Some("TEST:AAA".to_string())]);
        let colors = alert_text::background_colors(None, &alerts.list[hits[0].i].0);
        let f = alerts.fire(&mut store, hits.into_iter().next().unwrap(), 108.0, colors, None);
        assert_eq!(f.symbol, "TEST:AAA");
        assert!(f.message.starts_with("AAA — Moving up 5%"), "{}", f.message);
        // The alert itself still covers the whole list.
        assert!(alerts.list[0].0.symbol.is_empty());
        assert_eq!(alerts.list[0].0.list.as_ref().unwrap().symbols.len(), 2);
        // Once per bar: not again today.
        assert!(alerts.evaluate(&mut store, |a, w, now| w.probe(a, now)).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn buckets() {
        assert_eq!(bucket("1h", 3_600_000 * 5 + 10), 3_600_000 * 5);
        assert_eq!(bucket("nonsense", 86_400_000 + 1), 86_400_000);
    }
}
