use crate::communication::pb::{Candle as ProtoCandle, TimeframeSeries};
use crate::config::Timeframe;
use crate::exchange::rest::{CandleBar, DeltaRestClient, ExchangeError};
use chrono::Utc;
use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone)]
pub struct SymbolCandleSeries {
    candles: VecDeque<CandleBar>,
    max_len: usize,
    timeframe_secs: i64,
    last_emitted_closed_ts: Option<i64>,
}

impl SymbolCandleSeries {
    pub fn new(max_len: usize, timeframe_secs: i64) -> Self {
        Self {
            candles: VecDeque::with_capacity(max_len + 2),
            max_len,
            timeframe_secs,
            last_emitted_closed_ts: None,
        }
    }

    pub fn seed_historical(&mut self, mut bars: Vec<CandleBar>) {
        bars.sort_by_key(|b| b.time);
        bars.dedup_by_key(|b| b.time);
        self.candles.clear();
        for bar in bars {
            if self.candles.len() >= self.max_len {
                self.candles.pop_front();
            }
            self.candles.push_back(bar);
        }
        let now = Utc::now().timestamp();
        if let Some(last) = self.candles.back() {
            if now >= last.time + self.timeframe_secs {
                self.last_emitted_closed_ts = Some(last.time);
            } else if self.candles.len() >= 2 {
                self.last_emitted_closed_ts = Some(self.candles[self.candles.len() - 2].time);
            }
        }
    }

    /// Applies an incoming WebSocket candle update.
    /// When a newer candle bucket arrives, the previous bucket is guaranteed closed and returned.
    pub fn apply_ws_candle(&mut self, incoming: CandleBar) -> Option<i64> {
        if let Some(last) = self.candles.back_mut() {
            if incoming.time == last.time {
                *last = incoming;
                return None;
            }
            if incoming.time < last.time {
                return None;
            }

            let closed_ts = last.time;
            if self.candles.len() >= self.max_len {
                self.candles.pop_front();
            }
            self.candles.push_back(incoming);

            if self.last_emitted_closed_ts != Some(closed_ts) {
                self.last_emitted_closed_ts = Some(closed_ts);
                return Some(closed_ts);
            }
            return None;
        }

        self.candles.push_back(incoming);
        None
    }

    /// Returns closed candles only (excluding any currently forming bar).
    pub fn closed_candles(&self, now_secs: i64) -> Vec<ProtoCandle> {
        self.candles
            .iter()
            .filter(|c| now_secs >= c.time + self.timeframe_secs)
            .map(|c| ProtoCandle {
                timestamp: c.time,
                open: c.open,
                high: c.high,
                low: c.low,
                close: c.close,
                volume: c.volume,
                is_closed: true,
            })
            .collect()
    }

    pub fn all_candles(&self) -> Vec<ProtoCandle> {
        let now = Utc::now().timestamp();
        self.candles
            .iter()
            .map(|c| ProtoCandle {
                timestamp: c.time,
                open: c.open,
                high: c.high,
                low: c.low,
                close: c.close,
                volume: c.volume,
                is_closed: now >= c.time + self.timeframe_secs,
            })
            .collect()
    }
}

pub struct MarketDataStore {
    history_limit: usize,
    series: HashMap<(String, Timeframe), SymbolCandleSeries>,
    latest_prices: HashMap<String, f64>,
    last_price_update_at: HashMap<String, i64>,
}

impl MarketDataStore {
    pub fn new(_primary_timeframe: Timeframe, history_limit: usize) -> Self {
        Self {
            history_limit,
            series: HashMap::new(),
            latest_prices: HashMap::new(),
            last_price_update_at: HashMap::new(),
        }
    }

    pub async fn seed_symbol_history(
        &mut self,
        rest: &DeltaRestClient,
        symbol: &str,
        timeframe: Timeframe,
        limit: usize,
    ) -> Result<usize, ExchangeError> {
        let now = Utc::now().timestamp();
        let lookback = (limit as i64) * timeframe.seconds() + timeframe.seconds() * 5;
        let start = now - lookback;
        let bars = rest
            .get_historical_candles(symbol, timeframe.as_str(), start, now)
            .await?;

        let count = bars.len();
        let key = (symbol.to_string(), timeframe);
        let max_len = self.history_limit.max(limit);
        let entry = self
            .series
            .entry(key)
            .or_insert_with(|| SymbolCandleSeries::new(max_len, timeframe.seconds()));
        if let Some(last) = bars.last() {
            self.latest_prices.insert(symbol.to_string(), last.close);
            self.last_price_update_at.insert(symbol.to_string(), now);
        }
        entry.seed_historical(bars);
        Ok(count)
    }

    pub fn on_ws_candle(
        &mut self,
        symbol: &str,
        timeframe: Timeframe,
        candle: CandleBar,
    ) -> Option<i64> {
        let now = Utc::now().timestamp();
        self.latest_prices.insert(symbol.to_string(), candle.close);
        self.last_price_update_at.insert(symbol.to_string(), now);

        let key = (symbol.to_string(), timeframe);
        let entry = self
            .series
            .entry(key)
            .or_insert_with(|| SymbolCandleSeries::new(self.history_limit, timeframe.seconds()));
        entry.apply_ws_candle(candle)
    }

    pub fn on_ticker_price(&mut self, symbol: &str, price: f64) {
        if price > 0.0 && price.is_finite() {
            self.latest_prices.insert(symbol.to_string(), price);
            self.last_price_update_at
                .insert(symbol.to_string(), Utc::now().timestamp());
        }
    }

    pub fn closed_candles_for(&self, symbol: &str, timeframe: Timeframe) -> Vec<ProtoCandle> {
        let now = Utc::now().timestamp();
        self.series
            .get(&(symbol.to_string(), timeframe))
            .map(|s| s.closed_candles(now))
            .unwrap_or_default()
    }

    pub fn all_candles_for(&self, symbol: &str, timeframe: Timeframe) -> Vec<ProtoCandle> {
        self.series
            .get(&(symbol.to_string(), timeframe))
            .map(|s| s.all_candles())
            .unwrap_or_default()
    }

    pub fn mtf_series_for(
        &self,
        symbol: &str,
        timeframes: &[Timeframe],
        closed_only: bool,
    ) -> Vec<TimeframeSeries> {
        timeframes
            .iter()
            .filter_map(|&tf| {
                let candles = if closed_only {
                    self.closed_candles_for(symbol, tf)
                } else {
                    self.all_candles_for(symbol, tf)
                };
                if candles.is_empty() {
                    None
                } else {
                    Some(TimeframeSeries {
                        timeframe: tf.as_str().to_string(),
                        candles,
                    })
                }
            })
            .collect()
    }

    pub fn latest_price(&self, symbol: &str) -> Option<f64> {
        self.latest_prices.get(symbol).copied()
    }

    pub fn market_data_age_secs(&self, symbol: &str) -> Option<i64> {
        let now = Utc::now().timestamp();
        self.last_price_update_at
            .get(symbol)
            .map(|ts| (now - *ts).max(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_closed_candle_emitted_when_new_bar_starts() {
        let mut s = SymbolCandleSeries::new(100, 300);
        assert!(s
            .apply_ws_candle(CandleBar {
                time: 1000,
                open: 100.0,
                high: 102.0,
                low: 99.0,
                close: 101.0,
                volume: 10.0,
            })
            .is_none());

        assert!(s
            .apply_ws_candle(CandleBar {
                time: 1000,
                open: 100.0,
                high: 103.0,
                low: 99.0,
                close: 102.5,
                volume: 15.0,
            })
            .is_none());

        let closed = s.apply_ws_candle(CandleBar {
            time: 1300,
            open: 102.5,
            high: 103.0,
            low: 102.0,
            close: 102.8,
            volume: 2.0,
        });
        assert_eq!(closed, Some(1000));
    }

    #[test]
    fn test_mtf_store_tracks_multiple_timeframes() {
        let mut store = MarketDataStore::new(Timeframe::M5, 100);
        store.on_ws_candle(
            "BTCUSD",
            Timeframe::M5,
            CandleBar {
                time: 1000,
                open: 100.0,
                high: 101.0,
                low: 99.0,
                close: 100.5,
                volume: 10.0,
            },
        );
        store.on_ws_candle(
            "BTCUSD",
            Timeframe::H1,
            CandleBar {
                time: 0,
                open: 98.0,
                high: 102.0,
                low: 97.0,
                close: 100.5,
                volume: 200.0,
            },
        );
        let mtf = store.mtf_series_for("BTCUSD", &[Timeframe::M5, Timeframe::H1], true);
        assert_eq!(mtf.len(), 2);
    }
}
