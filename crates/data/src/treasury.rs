//! The U.S. Treasury's official two-year constant-maturity par yield, in percent.
//! The current-month download and the archives are the CSVs linked by Daily Treasury Rates.
//! Current-month observations supersede historical copies. No intraday or trade timestamps.
use crate::provider::{self, Error, Live, Provider, Result};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use opentern_core::{Bar, Symbol, Timeframe, Unit};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

const BASE: &str = "https://home.treasury.gov/resource-center/data-chart-center/interest-rates";
const RECENT: &str = "current-month/par-yield-curve/csv/current-month.csv";
const ARCHIVES: &str = "daily-treasury-rate-archives/par-yield-curve-rates";
const DAY: i64 = 86_400_000;
const HALF_HOUR: i64 = 30 * 60_000;
const DAILY: Timeframe = Timeframe::new(1, Unit::Day);
static LATEST: AtomicI64 = AtomicI64::new(0);

/// UTC midnight of the latest official observation loaded this run. Safe on the UI thread.
pub fn latest_observation() -> Option<i64> {
    let t = LATEST.load(Ordering::Relaxed);
    (t != 0).then_some(t)
}

fn bar(time: i64, rate: f64) -> Bar {
    Bar {
        time,
        open: rate,
        high: rate,
        low: rate,
        close: rate,
        volume: 0.0,
    }
}

fn parse(text: &str) -> Vec<Bar> {
    let rows = crate::overview::csv_rows(text.trim_start_matches('\u{feff}'));
    let mut rows = rows.into_iter();
    let Some(head) = rows.next() else { return Vec::new() };
    let column = |name: &str| head.iter().position(|h| h.trim().eq_ignore_ascii_case(name));
    let (Some(date), Some(rate)) = (column("date"), column("2 yr")) else {
        return Vec::new();
    };
    // Header ordering and case vary between archives, and the combined archive is oldest first.
    let mut days = BTreeMap::new();
    for r in rows {
        let obs = (|| {
            let parts: Vec<_> = r.get(date)?.trim().split('/').collect();
            let [m, d, y] = parts.as_slice() else { return None };
            let date = Date::new(y.parse().ok()?, m.parse().ok()?, d.parse().ok()?).ok()?;
            let t = date.to_zoned(TimeZone::UTC).ok()?.timestamp().as_millisecond();
            let rate = r.get(rate)?.trim().parse::<f64>().ok()?;
            (rate.is_finite() && (0.0..=100.).contains(&rate)).then_some((t, bar(t, rate)))
        })();
        if let Some((t, b)) = obs {
            days.insert(t, b);
        }
    }
    days.into_values().collect()
}

// Per-file locks let a chart download the historical archive while its watchlist gets a quote.
#[derive(Default)]
struct Entry {
    bars: Arc<Vec<Bar>>,
    next: i64,
    error: Option<String>,
}
type Files = BTreeMap<String, Arc<Mutex<Entry>>>;
static FILES: LazyLock<Mutex<Files>> = LazyLock::new(Default::default);

fn fetch(path: &str, ttl: i64) -> Result<Arc<Vec<Bar>>> {
    let entry = FILES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(path.to_string())
        .or_default()
        .clone();
    let mut entry = entry.lock().unwrap_or_else(|e| e.into_inner());
    let now = provider::now_ms();
    if now >= entry.next {
        let result = (|| {
            let mut r = provider::agent()
                .get(format!("{BASE}/{path}"))
                .call()
                .map_err(|e| match e {
                    ureq::Error::StatusCode(c) => Error::Bad(format!("The data service answered with an error ({c}).")),
                    _ => Error::Offline,
                })?;
            let body = r
                .body_mut()
                .with_config()
                .limit(2 * 1024 * 1024)
                .read_to_string()
                .map_err(|_| Error::Offline)?;
            provider::mark_ok();
            let mut bars = parse(&body);
            bars.retain(|b| b.time <= now);
            if bars.is_empty() {
                Err(Error::Bad("No bars came back.".into()))
            } else {
                Ok(bars)
            }
        })();
        match result {
            Ok(bars) => {
                entry.bars = Arc::new(bars);
                entry.next = now.saturating_add(ttl);
                entry.error = None;
            }
            Err(e) => {
                entry.error = Some(e.to_string());
                entry.next = now + 5 * 60_000;
            }
        }
    }
    if entry.bars.is_empty() {
        return Err(Error::Bad(
            entry.error.clone().unwrap_or_else(|| "No bars came back.".into()),
        ));
    }
    Ok(entry.bars.clone())
}

/// Collect older files only as needed. Most watchlist polls read only the recent in-memory slice.
fn days(wanted: usize) -> Result<Vec<Bar>> {
    let recent = fetch(RECENT, HALF_HOUR)?;
    let last = recent.last().ok_or_else(|| Error::Bad("No bars came back.".into()))?;
    LATEST.fetch_max(last.time, Ordering::Relaxed);
    if recent.len() >= wanted {
        return Ok(recent[recent.len() - wanted..].to_vec());
    }
    let year = Timestamp::from_millisecond(last.time)
        .map_err(|_| Error::Bad("No bars came back.".into()))?
        .to_zoned(TimeZone::UTC)
        .year();
    let mut by_day: BTreeMap<_, _> = recent.iter().map(|b| (b.time, *b)).collect();
    for y in (2023..=year).rev() {
        let period = if y == 2023 { "1990-2023".into() } else { y.to_string() };
        let path = format!("{ARCHIVES}-{period}.csv");
        let ttl = if y == year { 6 * 3_600_000 } else { i64::MAX };
        for b in fetch(&path, ttl)?.iter() {
            // Never replace a newer current-month publication with an archival copy.
            by_day.entry(b.time).or_insert(*b);
        }
        if by_day.len() >= wanted {
            break;
        }
    }
    let skip = by_day.len().saturating_sub(wanted);
    Ok(by_day.into_values().skip(skip).collect())
}

pub(crate) fn demo_days() -> Vec<Bar> {
    let now = provider::now_ms();
    let end = now.div_euclid(DAY);
    (end - 730..end)
        .filter(|day| (day + 3).rem_euclid(7) < 5)
        .map(|day| bar(day * DAY, (350 + day.rem_euclid(59)) as f64 / 100.))
        .collect()
}

pub struct Treasury {
    pub(crate) demo: bool,
}

impl Treasury {
    fn series(&self, tf: Timeframe, wanted: usize) -> Result<Vec<Bar>> {
        if tf.is_intraday() || tf.count == 0 {
            return Err(Error::Bad(format!(
                "{} bars aren't available for this symbol.",
                tf.label()
            )));
        }
        let d = if self.demo {
            demo_days()
        } else {
            days(if tf == DAILY { wanted } else { usize::MAX })?
        };
        Ok(if tf == DAILY {
            d
        } else {
            crate::resample::resample(&d, tf, &TimeZone::UTC)
        })
    }
}

impl Provider for Treasury {
    fn natives(&self) -> Vec<Timeframe> {
        vec![DAILY, Timeframe::new(1, Unit::Week), Timeframe::new(1, Unit::Month)]
    }
    fn latest(&self, _: &Symbol, tf: Timeframe, n: usize) -> Result<Vec<Bar>> {
        let mut bars = self.series(tf, n)?;
        Ok(bars.split_off(bars.len().saturating_sub(n)))
    }
    fn before(&self, _: &Symbol, tf: Timeframe, end: i64, n: usize) -> Result<Vec<Bar>> {
        let mut bars = self.series(tf, usize::MAX)?;
        bars.truncate(bars.partition_point(|b| b.time < end));
        Ok(bars.split_off(bars.len().saturating_sub(n)))
    }
    fn since(&self, _: &Symbol, tf: Timeframe, start: i64) -> Result<Vec<Bar>> {
        let mut bars = self.series(tf, usize::MAX)?;
        // Include the previous week for revisions.
        Ok(bars.split_off(bars.partition_point(|b| b.time < start.saturating_sub(7 * DAY))))
    }
    fn stream(&self, sym: &Symbol, tf: Timeframe, sink: &mut dyn FnMut(Live) -> bool) -> Result<()> {
        let mut previous = None;
        loop {
            if let Some(b) = self.latest(sym, tf, 1)?.pop()
                && previous != Some(b)
            {
                previous = Some(b);
                if !sink(Live::Bar(b)) {
                    return Ok(());
                }
            }
            for _ in 0..120 {
                std::thread::sleep(Duration::from_millis(500));
                if !sink(Live::Idle) {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selects_named_tenor_and_effective_date_with_no_gap_filling() {
        let s = "\u{feff}Date,\"2 Mo\",\"2 Yr\",\"10 Yr\"\r\n12/04/2026,4.34,4.79,5.01\n12/03/2026,4.35,4.85,5.08\n12/03/2026,4.35,4.86,5.08\n12/02/2026,,N/A,\n12/01/2026,,NaN,\n13/01/2026,,9,";
        let b = parse(s);
        assert_eq!(
            b,
            vec![
                bar(
                    "2026-12-03T00:00:00Z".parse::<Timestamp>().unwrap().as_millisecond(),
                    4.86
                ),
                bar(
                    "2026-12-04T00:00:00Z".parse::<Timestamp>().unwrap().as_millisecond(),
                    4.79
                )
            ]
        );
        assert_eq!(parse("2 yr,date\n0.01,01/02/1990").len(), 1);
        assert!(parse("date,2 mo\n12/04/2026,9.0").is_empty());
    }
    #[test]
    fn only_daily_or_longer_and_demo_uses_no_network() {
        let p = Treasury { demo: true };
        let s = opentern_core::treasury_2y();
        assert!(opentern_core::daily_only(&s.id));
        assert!(opentern_core::indices().contains(&s));
        assert!(opentern_core::index_yahoo(&s.id).is_none());
        assert!(p.latest(&s, Timeframe::new(1, Unit::Hour), 2).is_err());
        let d = p.latest(&s, DAILY, 2).unwrap();
        assert_eq!(crate::demo::quote(&s), (d[1].close, d[0].close));
        for n in [Unit::Week, Unit::Month] {
            assert_eq!(p.latest(&s, Timeframe::new(1, n), 1).unwrap()[0].close, d[1].close);
        }
        assert!(p.before(&s, DAILY, d[0].time, 1).unwrap()[0].time < d[0].time);
    }
}
