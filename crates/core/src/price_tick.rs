//! Timestamped observations used by price alerts. Times are UTC Unix milliseconds.
//! A bar opening time or a local time of receipt is not an exchange observation.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceSource {
    BinanceSpotAggTrade,
    BinanceFuturesAggTrade,
    BybitTrade,
    OkxTrade,
    KrakenTrade,
    HyperliquidTrade,
    CoinbaseMatch,
    AlpacaTrade,
    OandaPrice,
    YahooQuote,
    UpstoxTrade,
    DemoTick,
    DerivedLegs,
}

impl PriceSource {
    pub fn max_age_ms(self) -> i64 {
        match self {
            // Yahoo's quote endpoint is polled, not a streaming trade feed.
            Self::YahooQuote => 60_000,
            _ => 15_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PriceTick {
    pub price: f64,
    pub exchange_time_ms: i64,
    pub source: PriceSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<i64>,
}

impl PriceTick {
    pub fn new(price: f64, exchange_time_ms: i64, source: PriceSource) -> Self {
        Self {
            price,
            exchange_time_ms,
            source,
            sequence: None,
        }
    }

    pub fn fresh(self, now: i64) -> bool {
        self.price.is_finite()
            && self.exchange_time_ms > 0
            && (-5_000..=self.source.max_age_ms()).contains(&now.saturating_sub(self.exchange_time_ms))
    }
}
