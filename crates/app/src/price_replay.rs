//! Offline Binance wire replay. Uses the same decoder, cursor and database writer
//! as the live app. The output directory must be new; no real workspace is opened.
use crate::alerts::Alerts;
use opentern_core::{Store, Timeframe};
use opentern_engine::alerts::{Alert, Condition, Freq, Op};
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
struct Record {
    received_ms: i64,
    stream: u64,
    payload: serde_json::Value,
}
#[derive(Deserialize)]
struct Fixture {
    symbol: String,
    level: f64,
    created: i64,
    tf: String,
    #[serde(default)]
    freq: Freq,
    events: Vec<Record>,
}
pub fn run(input: &Path, output: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Read;
    let mut json = Vec::new();
    std::fs::File::open(input)?
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut json)?;
    if json.len() > 4 * 1024 * 1024 {
        return Err("replay exceeds 4 MiB".into());
    }
    let f: Fixture = serde_json::from_slice(&json)?;
    let pair = f.symbol.strip_prefix("BINANCE:").ok_or("expected BINANCE symbol")?;
    let perp = pair.ends_with(".P");
    let pair = pair.trim_end_matches(".P");
    if pair.is_empty() || !pair.bytes().all(|x| x.is_ascii_uppercase() || x.is_ascii_digit()) || !f.level.is_finite() {
        return Err("invalid symbol or level".into());
    }
    let tf = Timeframe::parse(&f.tf).ok_or("invalid interval")?;
    if f.events.windows(2).any(|e| e[0].received_ms > e[1].received_ms) {
        return Err("receive clock must be monotonic".into());
    }
    std::fs::create_dir(output)?;
    let mut store = Store::open(output)?;
    let mut alerts = Alerts::load(&store, output.join("scripts"));
    let a = Alert {
        symbol: f.symbol.clone(),
        tf: tf.label(),
        created: f.created,
        active: true,
        notify: false,
        sound: false,
        freq: f.freq,
        condition: Condition::Price {
            op: Op::Crossing,
            value: f.level,
        },
        ..Alert::default()
    };
    alerts.save(&mut store, a).ok_or("could not save replay alert")?;
    let clock = opentern_data::builder::BarBuilder::new(tf, jiff::tz::TimeZone::UTC, None);
    let mut no_time = 0;
    let mut expired = 0;
    for e in f.events {
        let Some(tick) = opentern_data::alert_prices::binance_trade(&e.payload, pair, perp) else {
            no_time += 1;
            continue;
        };
        if !tick.fresh(e.received_ms) {
            expired += 1;
        }
        let event = opentern_data::alert_prices::Update {
            tick,
            bar_time_ms: clock.bucket(tick.exchange_time_ms),
            stream: e.stream,
        };
        for (i, decision) in alerts.price_hits(&f.symbol, &f.tf, event, e.received_ms, |_| None) {
            let colors = crate::alert_text::background_colors(None, &alerts.list[i].0);
            alerts.fire(
                &mut store,
                i,
                decision.current.tick.price,
                String::new(),
                colors,
                Some(decision),
            );
        }
    }
    alerts.flush();
    println!(
        "{}",
        serde_json::json!({"active":alerts.list[0].0.active,"firings":alerts.log,"missing_metadata":no_time,"outside_time_window":expired})
    );
    Ok(())
}
