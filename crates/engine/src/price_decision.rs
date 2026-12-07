//! Provenance for the exact values supplied to the crossing detector.
use crate::alerts::{Alert, Condition, Freq, Op, Watch};
use opentern_core::Bar;
use opentern_core::price_tick::PriceTick;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionTick {
    #[serde(flatten)]
    pub tick: PriceTick,
    pub level: f64,
    pub bar_time_ms: i64,
    pub stream: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PriceDecision {
    pub previous: Option<DecisionTick>,
    pub current: DecisionTick,
    pub evaluated_at_ms: i64,
}

#[derive(Default, Debug)]
pub struct PriceCursor {
    last: Option<DecisionTick>,
    closed: Option<DecisionTick>,
    armed_since: i64,
    // A poll may supply a live tick for the next minute before confirming this one.
    live_minutes: [Option<i64>; 2],
    recovered: Option<Bar>,
    // A live hit spanning a minute boundary may overlap a later OHLC confirmation.
    boundary_hit: Option<(i64, f64)>,
}

impl PriceCursor {
    pub fn armed_at(now: i64) -> Self {
        Self {
            armed_since: now,
            ..Default::default()
        }
    }

    pub fn confirm_yahoo_minute(
        &mut self,
        watch: &mut Watch,
        alert: &Alert,
        bar: Bar,
        stream: u64,
        bucket: i64,
        now: i64,
    ) -> Option<Op> {
        let Condition::Price { op, value } = alert.condition else {
            return None;
        };
        if !alert.active
            || alert.expired(now)
            || alert.list.is_some()
            || bar.time != now.div_euclid(60_000) * 60_000 - 60_000
            || bar.time < alert.created.max(self.armed_since)
            || self.last.is_some_and(|t| t.stream > stream)
            || self.recovered.is_some_and(|b| b.time >= bar.time)
            || self.live_minutes.contains(&Some(bar.time))
            || self.boundary_hit.is_some_and(|(minute, price)| {
                minute == bar.time && ((price > value && bar.close > value) || (price < value && bar.close < value))
            })
        {
            return None;
        }
        let direction = confirmed_crossing(bar, value, op)?;
        if !watch.confirm_frequency(alert.freq, bucket, now) {
            return None;
        }
        self.recovered = Some(bar);
        Some(direction)
    }

    fn note_live_minute(&mut self, at: i64) {
        let minute = at.div_euclid(60_000) * 60_000;
        if !self.live_minutes.contains(&Some(minute)) {
            self.live_minutes = [self.live_minutes[1], Some(minute)];
        }
    }

    pub fn has_fresh_tick(&self, now: i64) -> bool {
        self.last.is_some_and(|p| p.tick.fresh(now))
    }

    pub fn observe(
        &mut self,
        watch: &mut Watch,
        alert: &Alert,
        current: DecisionTick,
        now: i64,
    ) -> Option<PriceDecision> {
        let tick = current.tick;
        if !alert.active
            || alert.expired(now)
            || (tick.source == opentern_core::price_tick::PriceSource::YahooQuote
                && self.recovered.is_some_and(|b| tick.exchange_time_ms < b.time + 60_000))
            || !tick.fresh(now)
            || !current.level.is_finite()
            || tick.exchange_time_ms < alert.created.saturating_sub(5_000)
        {
            return None;
        }
        if let Some(last) = self.last {
            let old = last.tick;
            if current.stream < last.stream || tick.exchange_time_ms < old.exchange_time_ms {
                return None;
            }
            if tick.exchange_time_ms == old.exchange_time_ms
                && !(current.stream == last.stream
                    && tick.source == old.source
                    && matches!((old.sequence,tick.sequence),(Some(a),Some(b)) if b>a))
            {
                return None;
            }
            if current.stream == last.stream
                && old.source == tick.source
                && matches!((old.sequence,tick.sequence),(Some(a),Some(b)) if b<=a)
            {
                return None;
            }
            if !old.fresh(now)
                || current.stream != last.stream
                || tick.source != old.source
                || tick.exchange_time_ms - old.exchange_time_ms > tick.source.max_age_ms()
                || current.bar_time_ms < last.bar_time_ms
            {
                self.last = None;
                self.closed = None;
                watch.reset_samples();
            }
        }
        let previous = self.last.replace(current);
        let pair = if alert.freq == Freq::OncePerBarClose {
            previous.filter(|p| p.bar_time_ms != current.bar_time_ms).map(|p| {
                let previous_close = self.closed.replace(p);
                PriceDecision {
                    previous: previous_close,
                    current: p,
                    evaluated_at_ms: now,
                }
            })
        } else {
            Some(PriceDecision {
                previous,
                current,
                evaluated_at_ms: now,
            })
        };
        let yahoo = tick.source == opentern_core::price_tick::PriceSource::YahooQuote;
        if yahoo
            && let Some(b) = self.recovered
            && previous.is_some_and(|p| p.tick.exchange_time_ms < b.time + 60_000)
            && ((b.close > current.level && tick.price > current.level)
                || (b.close < current.level && tick.price < current.level))
        {
            // The first post-close tick is already on the confirmed side. Seed from
            // that real tick; never feed the candle into Watch or consume a new frequency slot.
            watch.reset_samples();
        }
        if watch.feed(alert, tick.price, current.level, now, current.bar_time_ms) {
            let decision = pair?;
            if yahoo {
                let minute = decision.current.tick.exchange_time_ms.div_euclid(60_000) * 60_000;
                if let Some(p) = decision.previous
                    && p.tick.exchange_time_ms < minute
                {
                    self.boundary_hit = Some((
                        p.tick.exchange_time_ms.div_euclid(60_000) * 60_000,
                        decision.current.tick.price,
                    ));
                }
                self.note_live_minute(decision.current.tick.exchange_time_ms);
            }
            Some(decision)
        } else {
            None
        }
    }
}

/// A direction that the ordered open and close and the range actually prove.
pub fn confirmed_crossing(bar: opentern_core::Bar, level: f64, op: crate::alerts::Op) -> Option<crate::alerts::Op> {
    if !level.is_finite()
        || ![bar.open, bar.high, bar.low, bar.close]
            .iter()
            .all(|v| v.is_finite() && *v > 0.0)
        || bar.low > bar.open.min(bar.close)
        || bar.high < bar.open.max(bar.close)
    {
        return None;
    }
    let up = (bar.open <= level && bar.high > level) || (bar.low < level && bar.close > level);
    let down = (bar.open >= level && bar.low < level) || (bar.high > level && bar.close < level);
    match op {
        Op::CrossingUp if up => Some(Op::CrossingUp),
        Op::CrossingDown if down => Some(Op::CrossingDown),
        Op::Crossing if up && down && bar.open == level => Some(Op::Crossing),
        Op::Crossing if up && (!down || bar.open <= level) => Some(Op::CrossingUp),
        Op::Crossing if down => Some(Op::CrossingDown),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::{Condition, Op};
    use opentern_core::price_tick::{PriceSource, PriceTick};

    #[test]
    fn closed_minute_proves_the_missed_soxx_crossing_without_a_trade_timestamp() {
        let b = opentern_core::Bar {
            time: 60_000,
            open: 131.21,
            high: 131.375,
            low: 131.05,
            close: 131.17,
            volume: 174097.0,
        };
        assert_eq!(confirmed_crossing(b, 131.10, Op::CrossingDown), Some(Op::CrossingDown));
        assert_eq!(confirmed_crossing(b, 131.10, Op::Crossing), Some(Op::CrossingDown));
        assert_eq!(confirmed_crossing(b, 131.10, Op::CrossingUp), Some(Op::CrossingUp));
        assert_eq!(confirmed_crossing(b, 131.05, Op::CrossingDown), None);
        assert_eq!(confirmed_crossing(b, 131.375, Op::CrossingUp), None);
        assert_eq!(confirmed_crossing(b, 131.10, Op::GreaterThan), None);
    }
    fn soxx_bar() -> Bar {
        Bar {
            time: 120_000,
            open: 131.21,
            high: 131.375,
            low: 131.05,
            close: 131.17,
            volume: 174097.0,
        }
    }
    fn down_alert(freq: Freq) -> Alert {
        Alert {
            condition: Condition::Price {
                op: Op::CrossingDown,
                value: 131.10,
            },
            freq,
            ..Alert::default()
        }
    }
    fn live(at: i64, price: f64) -> DecisionTick {
        DecisionTick {
            tick: PriceTick::new(price, at, PriceSource::YahooQuote),
            level: 131.10,
            bar_time_ms: at.div_euclid(60_000) * 60_000,
            stream: 1,
        }
    }
    #[test]
    fn only_the_previous_fully_armed_minute_can_recover() {
        let b = soxx_bar();
        let a = down_alert(Freq::EveryTime);
        let mut w = Watch::default();
        let mut c = PriceCursor::armed_at(b.time + 1);
        assert!(c.confirm_yahoo_minute(&mut w, &a, b, 1, b.time, 184_000).is_none());
        let mut c = PriceCursor::armed_at(b.time - 1);
        for at in [179_999, 240_000] {
            assert!(c.confirm_yahoo_minute(&mut w, &a, b, 1, b.time, at).is_none());
        }
        assert!(
            c.confirm_yahoo_minute(&mut w, &down_alert(Freq::OncePerBarClose), b, 1, b.time, 184_000)
                .is_none()
        );
        assert_eq!(
            c.confirm_yahoo_minute(&mut w, &a, b, 1, b.time, 184_000),
            Some(Op::CrossingDown)
        );
        assert!(c.confirm_yahoo_minute(&mut w, &a, b, 1, b.time, 194_000).is_none());
        // No high, low or close has been injected as a live tick.
        assert!(c.observe(&mut w, &a, live(194_001, 130.0), 194_001).is_none());
    }

    #[test]
    fn a_live_firing_in_the_minute_blocks_the_recovery_and_not_the_next_real_cross() {
        let b = soxx_bar();
        let a = down_alert(Freq::EveryTime);
        let (mut c, mut w) = (PriceCursor::default(), Watch::default());
        assert!(c.observe(&mut w, &a, live(130_000, 131.4), 130_000).is_none());
        assert!(c.observe(&mut w, &a, live(140_000, 131.05), 140_000).is_some());
        assert!(c.confirm_yahoo_minute(&mut w, &a, b, 1, b.time, 183_000).is_none());
        assert!(c.observe(&mut w, &a, live(185_000, 131.4), 185_000).is_none());
        assert!(c.observe(&mut w, &a, live(190_000, 131.05), 190_000).is_some());
    }
    #[test]
    fn a_live_pair_across_the_boundary_only_blocks_an_overlapping_confirmation() {
        let b = soxx_bar();
        let a = down_alert(Freq::OncePerBar);
        for (close, expect) in [(131.05, false), (131.17, true)] {
            let (mut c, mut w) = (PriceCursor::default(), Watch::default());
            assert!(c.observe(&mut w, &a, live(172_000, 131.4), 172_000).is_none());
            assert!(c.observe(&mut w, &a, live(184_000, 131.05), 184_000).is_some());
            assert_eq!(
                c.confirm_yahoo_minute(&mut w, &a, Bar { close, ..b }, 1, b.time, 184_000)
                    .is_some(),
                expect
            );
            assert!(c.observe(&mut w, &a, live(190_000, 131.4), 190_000).is_none());
            assert!(c.observe(&mut w, &a, live(195_000, 131.05), 195_000).is_none());
        }
    }
    #[test]
    fn no_late_duplicate_or_synthetic_baseline_after_a_recovery() {
        let mut b = soxx_bar();
        b.close = 131.06;
        let a = down_alert(Freq::OncePerBar);
        let (mut c, mut w) = (PriceCursor::default(), Watch::default());
        assert!(c.observe(&mut w, &a, live(171_000, 131.4), 171_000).is_none());
        assert!(c.confirm_yahoo_minute(&mut w, &a, b, 1, b.time, 183_000).is_some());
        assert!(c.observe(&mut w, &a, live(175_000, 131.05), 184_000).is_none());
        assert!(c.observe(&mut w, &a, live(185_000, 131.05), 185_000).is_none());
        assert!(c.observe(&mut w, &a, live(190_000, 131.4), 190_000).is_none());
        assert!(c.observe(&mut w, &a, live(195_000, 131.05), 195_000).is_some());
    }

    const BASE: i64 = 1_796_574_780_000;
    fn point(t: i64, price: f64, id: i64) -> DecisionTick {
        DecisionTick {
            tick: PriceTick {
                price,
                exchange_time_ms: BASE + t,
                source: PriceSource::BinanceSpotAggTrade,
                sequence: Some(id),
            },
            level: 43_618.13,
            bar_time_ms: BASE + (t / 60_000) * 60_000,
            stream: 1,
        }
    }
    fn alert(freq: Freq) -> Alert {
        Alert {
            condition: Condition::Price {
                op: Op::Crossing,
                value: 43_618.13,
            },
            freq,
            ..Alert::default()
        }
    }
    #[test]
    fn stale_or_reordered_print_does_not_mutate_either_side_of_a_crossing() {
        let (mut c, mut w) = (PriceCursor::default(), Watch::default());
        let a = alert(Freq::Once);
        let first = point(47_533, 46_850.91, 10);
        assert!(c.observe(&mut w, &a, first, BASE + 47_535).is_none());
        for bad in [
            point(550, 42_256.37, 11),
            point(47_501, 42_256.37, 11),
            point(47_540, 42_256.37, 9),
            point(47_533, 42_256.37, 10),
            point(55_000, 42_256.37, 12),
        ] {
            assert!(c.observe(&mut w, &a, bad, BASE + 47_549).is_none());
        }
        let next = point(47_749, 46_850.92, 15);
        assert!(c.observe(&mut w, &a, next, BASE + 47_750).is_none());
        let crossing = point(47_749, 43_610.0, 16);
        let hit = c.observe(&mut w, &a, crossing, BASE + 47_751).unwrap();
        assert_eq!(hit.previous, Some(next));
        assert_eq!(hit.current, crossing);
    }
    #[test]
    fn long_gap_and_reconnect_seed_a_new_baseline() {
        let (mut c, mut w) = (PriceCursor::default(), Watch::default());
        let a = alert(Freq::Once);
        assert!(c.observe(&mut w, &a, point(2, 46_850.91, 10), BASE + 2).is_none());
        assert!(
            c.observe(&mut w, &a, point(30_100, 42_256.37, 11), BASE + 30_101)
                .is_none()
        );
        let reconnect = DecisionTick {
            stream: 2,
            ..point(30_200, 46_850.91, 12)
        };
        assert!(c.observe(&mut w, &a, reconnect, BASE + 30_201).is_none());
        assert!(
            c.observe(&mut w, &a, point(30_201, 42_256.37, 13), BASE + 30_202)
                .is_none()
        );
        let next = DecisionTick {
            stream: 2,
            ..point(30_210, 43_610.0, 14)
        };
        assert_eq!(
            c.observe(&mut w, &a, next, BASE + 30_211).unwrap().previous,
            Some(reconnect)
        );
    }
    #[test]
    fn bar_close_audit_uses_the_two_closed_bars_not_the_next_open() {
        let (mut c, mut w) = (PriceCursor::default(), Watch::default());
        let a = alert(Freq::OncePerBarClose);
        for t in (50_000..120_000).step_by(10_000) {
            let p = point(t, if t < 60_000 { 46_850.0 } else { 43_600.0 }, t);
            assert!(c.observe(&mut w, &a, p, BASE + t).is_none());
        }
        let hit = c
            .observe(&mut w, &a, point(120_000, 46_900.0, 120_000), BASE + 120_000)
            .unwrap();
        assert_eq!(hit.previous, Some(point(50_000, 46_850.0, 50_000)));
        assert_eq!(hit.current, point(110_000, 43_600.0, 110_000));
    }
}
