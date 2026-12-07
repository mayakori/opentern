//! Provenance for the exact values supplied to the crossing detector.
use crate::alerts::{Alert, Freq, Watch};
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
}

impl PriceCursor {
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
        if watch.feed(alert, tick.price, current.level, now, current.bar_time_ms) {
            pair
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::{Condition, Op};
    use opentern_core::price_tick::{PriceSource, PriceTick};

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
