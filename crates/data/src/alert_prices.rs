//! Isolated alert price feeds: a timestamp comes from the same payload as the price.
//! Nothing in this module reads the chart cache, replay cursor, or watchlist prices.
use crate::provider::{self, Error, Provider, Result, num};
use opentern_core::{
    Symbol, Timeframe,
    price_tick::{PriceSource, PriceTick},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct Update {
    pub tick: PriceTick,
    pub stream: u64,
    pub bar_time_ms: i64,
}

/// A confirmed minute is evidence about an interval, never a live price.
#[derive(Clone, Copy, Debug)]
pub enum Sample {
    Tick(PriceTick),
    YahooMinute(opentern_core::Bar),
}
#[derive(Clone, Copy, Debug)]
pub enum FeedUpdate {
    Tick(Update),
    YahooMinute {
        bar: opentern_core::Bar,
        stream: u64,
        bucket: i64,
    },
}

pub fn binance_trade(v: &Value, pair: &str, perp: bool) -> Option<PriceTick> {
    if v["e"] != "aggTrade" || v["s"].as_str() != Some(pair) {
        return None;
    }
    let source = if perp {
        PriceSource::BinanceFuturesAggTrade
    } else {
        PriceSource::BinanceSpotAggTrade
    };
    let mut t = PriceTick::new(num(&v["p"])?, v["T"].as_i64()?, source);
    t.sequence = Some(v["a"].as_i64().filter(|id| *id >= 0)?);
    (t.price > 0.0 && t.price.is_finite()).then_some(t)
}

fn socket_prices(
    mut ws: provider::Socket,
    subscribe: Option<Value>,
    ping: Option<&str>,
    mut decode: impl FnMut(&Value, &mut Vec<PriceTick>),
    sink: &mut dyn FnMut(Option<PriceTick>) -> bool,
) -> Result<()> {
    if let Some(sub) = subscribe {
        provider::send_text(&mut ws, &sub.to_string())?;
    }
    let mut alive = provider::Alive::default();
    let mut last_ping = Instant::now();
    let mut batch = Vec::new();
    loop {
        if let Some(ping) = ping
            && last_ping.elapsed() >= Duration::from_secs(20)
        {
            provider::send_text(&mut ws, ping)?;
            last_ping = Instant::now();
        }
        if let Some(text) = provider::read_text(&mut ws, &mut alive)?
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            if v["success"] == false || v["event"] == "error" || v["channel"] == "error" {
                return Err(Error::Bad("Price subscription was rejected".into()));
            }
            decode(&v, &mut batch);
        }
        if batch.is_empty() {
            if !sink(None) {
                return Ok(());
            }
        } else {
            batch.sort_by_key(|t| (t.exchange_time_ms, t.sequence));
            for tick in batch.drain(..) {
                if !sink(Some(tick)) {
                    return Ok(());
                }
            }
        }
    }
}

pub(crate) fn stream(
    sym: &Symbol,
    tf: Timeframe,
    demo: bool,
    provider: &dyn Provider,
    sink: &mut dyn FnMut(Option<PriceTick>) -> bool,
) -> Result<()> {
    observations(sym, tf, demo, provider, &mut |s| {
        sink(match s {
            Some(Sample::Tick(t)) => Some(t),
            _ => None,
        })
    })
}

pub(crate) fn observations(
    sym: &Symbol,
    tf: Timeframe,
    demo: bool,
    provider: &dyn Provider,
    sink: &mut dyn FnMut(Option<Sample>) -> bool,
) -> Result<()> {
    let pair = sym.ticker().trim_end_matches(".P");
    if !demo && !crate::expr::is_expr(&sym.id) && !crate::expr::is_custom(&sym.id) {
        let sink = &mut |tick: Option<PriceTick>| sink(tick.map(Sample::Tick));
        match sym.exchange() {
            "BINANCE" => {
                let perp = crate::binance::is_perp(sym);
                let channel = format!("{}@aggTrade", pair.to_ascii_lowercase());
                let (ws, _tcp) = if perp {
                    crate::binance::futures_websocket(&format!("/market/ws/{channel}"))?
                } else {
                    crate::binance::spot_websocket(&format!("/ws/{channel}"))?
                };
                return socket_prices(ws, None, None, |v, out| out.extend(binance_trade(v, pair, perp)), sink);
            }
            "BYBIT" => {
                let topic = format!("publicTrade.{pair}");
                let path = if sym.ticker().ends_with(".P") {
                    "/v5/public/linear"
                } else {
                    "/v5/public/spot"
                };
                let (ws, _tcp) = provider::websocket("stream.bybit.com", 443, path)?;
                return socket_prices(
                    ws,
                    Some(json!({"op":"subscribe","args":[topic]})),
                    Some(r#"{"op":"ping"}"#),
                    |v, out| {
                        if v["topic"] != topic {
                            return;
                        }
                        for x in v["data"].as_array().into_iter().flatten() {
                            if x["s"] == pair
                                && let (Some(t), Some(p)) = (x["T"].as_i64(), num(&x["p"]))
                            {
                                out.push(PriceTick::new(p, t, PriceSource::BybitTrade));
                            }
                        }
                    },
                    sink,
                );
            }
            "OKX" => {
                let inst = crate::okx::inst_id(sym);
                let (ws, _tcp) = provider::websocket("ws.okx.com", 443, "/ws/v5/public")?;
                return socket_prices(
                    ws,
                    Some(json!({"op":"subscribe","args":[{"channel":"trades","instId":inst}]})),
                    Some("ping"),
                    |v, out| {
                        if v["arg"]["channel"] != "trades" || v["arg"]["instId"] != inst {
                            return;
                        }
                        for x in v["data"].as_array().into_iter().flatten() {
                            if x["instId"] == inst
                                && let (Some(t), Some(p)) =
                                    (x["ts"].as_str().and_then(|v| v.parse().ok()), num(&x["px"]))
                            {
                                let mut tick = PriceTick::new(p, t, PriceSource::OkxTrade);
                                tick.sequence = x["tradeId"].as_str().and_then(|v| v.parse().ok());
                                out.push(tick);
                            }
                        }
                    },
                    sink,
                );
            }
            "KRAKEN" => {
                let inst = crate::kraken::pairs(sym).1;
                let (ws, _tcp) = provider::websocket("ws.kraken.com", 443, "/v2")?;
                return socket_prices(
                    ws,
                    Some(json!({"method":"subscribe","params":{"channel":"trade","symbol":[inst],"snapshot":false}})),
                    Some(r#"{"method":"ping"}"#),
                    |v, out| {
                        if v["channel"] != "trade" || v["type"] != "update" {
                            return;
                        }
                        for x in v["data"].as_array().into_iter().flatten() {
                            if x["symbol"] == inst
                                && let (Some(t), Some(p)) =
                                    (x["timestamp"].as_str().and_then(provider::parse_time), num(&x["price"]))
                            {
                                let mut tick = PriceTick::new(p, t, PriceSource::KrakenTrade);
                                tick.sequence = x["trade_id"].as_i64();
                                out.push(tick);
                            }
                        }
                    },
                    sink,
                );
            }
            "HYPERLIQUID" => {
                let coin = crate::hyperliquid::coin(sym);
                let (ws, _tcp) = provider::websocket("api.hyperliquid.xyz", 443, "/ws")?;
                return socket_prices(
                    ws,
                    Some(json!({"method":"subscribe","subscription":{"type":"trades","coin":coin}})),
                    Some(r#"{"method":"ping"}"#),
                    |v, out| {
                        if v["channel"] != "trades" {
                            return;
                        }
                        for x in v["data"].as_array().into_iter().flatten() {
                            if x["coin"] == coin
                                && let (Some(t), Some(p)) = (x["time"].as_i64(), num(&x["px"]))
                            {
                                out.push(PriceTick::new(p, t, PriceSource::HyperliquidTrade));
                            }
                        }
                    },
                    sink,
                );
            }
            _ => {}
        }
    }
    // Trade/quote providers emit Price beside their regular chart bars. Historical
    // bars and polling timestamps alone cannot create an alert observation.
    provider.timestamped_prices(sym, if demo { tf } else { Timeframe::parse("1m").unwrap() }, sink)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binance_alert_price_uses_trade_time_and_id_from_the_matching_pair() {
        let msg = json!({"e":"aggTrade","s":"BTCUSDT","p":"123.4","E":10005,"T":9990,"a":42});
        for (perp, source) in [
            (false, PriceSource::BinanceSpotAggTrade),
            (true, PriceSource::BinanceFuturesAggTrade),
        ] {
            let tick = binance_trade(&msg, "BTCUSDT", perp).unwrap();
            assert_eq!(
                (tick.price, tick.exchange_time_ms, tick.sequence, tick.source),
                (123.4, 9990, Some(42), source)
            );
        }
        for field in ["T", "a"] {
            let mut missing = msg.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(binance_trade(&missing, "BTCUSDT", false).is_none());
        }
        assert!(binance_trade(&msg, "ETHUSDT", false).is_none());
        let day = json!({"e":"kline","s":"BTCUSDT","E":10005,"k":{"i":"1d","c":"99.00"}});
        assert!(binance_trade(&day, "BTCUSDT", false).is_none());
    }
}
