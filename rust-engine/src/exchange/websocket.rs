use crate::config::Timeframe;
use crate::exchange::authentication::DeltaCredentials;
use crate::exchange::rest::CandleBar;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tracing::{info, warn};

#[derive(Debug, Clone)]
pub enum WsMarketEvent {
    CandleUpdate {
        symbol: String,
        timeframe: String,
        candle: CandleBar,
    },
    TickerUpdate {
        symbol: String,
        mark_price: Option<f64>,
        last_price: Option<f64>,
        spot_price: Option<f64>,
    },
    OrderUpdate {
        raw: Value,
    },
    PositionUpdate {
        raw: Value,
    },
    Connected,
    Disconnected(String),
}

pub struct DeltaWebSocketClient {
    ws_url: String,
    symbols: Vec<String>,
    timeframes: Vec<Timeframe>,
    credentials: Option<DeltaCredentials>,
    subscribe_public: bool,
    subscribe_private: bool,
    stale_timeout_secs: i64,
    last_message_epoch: Arc<AtomicI64>,
}

impl DeltaWebSocketClient {
    pub fn new(
        ws_url: impl Into<String>,
        symbols: Vec<String>,
        timeframes: Vec<Timeframe>,
        credentials: Option<DeltaCredentials>,
        subscribe_private: bool,
    ) -> Self {
        Self {
            ws_url: ws_url.into(),
            symbols,
            timeframes,
            credentials,
            subscribe_public: true,
            subscribe_private,
            stale_timeout_secs: 60,
            last_message_epoch: Arc::new(AtomicI64::new(0)),
        }
    }

    pub fn new_public(
        ws_url: impl Into<String>,
        symbols: Vec<String>,
        timeframes: Vec<Timeframe>,
        stale_timeout_secs: i64,
    ) -> Self {
        Self {
            ws_url: ws_url.into(),
            symbols,
            timeframes,
            credentials: None,
            subscribe_public: true,
            subscribe_private: false,
            stale_timeout_secs: stale_timeout_secs.max(25),
            last_message_epoch: Arc::new(AtomicI64::new(0)),
        }
    }

    pub fn new_private(
        ws_url: impl Into<String>,
        credentials: DeltaCredentials,
        stale_timeout_secs: i64,
    ) -> Self {
        Self {
            ws_url: ws_url.into(),
            symbols: Vec::new(),
            timeframes: Vec::new(),
            credentials: Some(credentials),
            subscribe_public: false,
            subscribe_private: true,
            stale_timeout_secs: stale_timeout_secs.max(25),
            last_message_epoch: Arc::new(AtomicI64::new(0)),
        }
    }

    pub fn last_message_tracker(&self) -> Arc<AtomicI64> {
        Arc::clone(&self.last_message_epoch)
    }

    pub async fn run(
        self,
        event_tx: mpsc::Sender<WsMarketEvent>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let mut attempt: u32 = 0;
        let role = if self.subscribe_private && !self.subscribe_public {
            "private"
        } else {
            "public"
        };

        loop {
            if *shutdown_rx.borrow() {
                info!(role, "WebSocket client shutting down");
                break;
            }

            info!(url = %self.ws_url, role, "Connecting to Delta Exchange WebSocket");
            match connect_async(&self.ws_url).await {
                Ok((ws_stream, _)) => {
                    attempt = 0;
                    self.touch_timestamp();
                    let _ = event_tx.send(WsMarketEvent::Connected).await;
                    info!(url = %self.ws_url, role, "[INFO] Market Data Connected");

                    let (mut write, mut read) = ws_stream.split();

                    let mut auth_acknowledged = !self.subscribe_private;
                    if self.subscribe_private {
                        if let Some(creds) = &self.credentials {
                            let ts = DeltaCredentials::current_timestamp_secs();
                            let sig = creds.sign_ws_live(&ts);
                            let auth_msg = json!({
                                "type": "key-auth",
                                "payload": {
                                    "api-key": creds.api_key,
                                    "signature": sig,
                                    "timestamp": ts
                                }
                            });
                            if let Err(e) = write.send(Message::Text(auth_msg.to_string().into())).await {
                                warn!(error = %e, role, "Failed to send WebSocket key-auth");
                            } else {
                                // Wait briefly for key-auth acknowledgement before subscribing to private channels
                                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                                while tokio::time::Instant::now() < deadline {
                                    match tokio::time::timeout(Duration::from_secs(2), read.next()).await {
                                        Ok(Some(Ok(Message::Text(txt)))) => {
                                            self.touch_timestamp();
                                            if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                                                if val.get("type").and_then(Value::as_str) == Some("key-auth") {
                                                    let ok = val.get("success").and_then(Value::as_bool).unwrap_or(false);
                                                    if ok {
                                                        info!("[WS] Private WebSocket key-auth acknowledged");
                                                        auth_acknowledged = true;
                                                    } else {
                                                        warn!(response = %val, "[WS] Private WebSocket key-auth failed");
                                                    }
                                                    break;
                                                }
                                            }
                                        }
                                        _ => break,
                                    }
                                }
                            }
                        }
                    }

                    let mut channels: Vec<Value> = Vec::new();
                    if self.subscribe_public {
                        for tf in &self.timeframes {
                            channels.push(json!({
                                "name": tf.ws_channel(),
                                "symbols": self.symbols
                            }));
                        }
                        let ticker_channel = if self.ws_url.contains("public-socket") {
                            "ticker"
                        } else {
                            "v2/ticker"
                        };
                        channels.push(json!({
                            "name": ticker_channel,
                            "symbols": self.symbols
                        }));
                    }

                    if self.subscribe_private && self.credentials.is_some() {
                        if !auth_acknowledged {
                            warn!(role, "Private WebSocket key-auth not acknowledged in time; reconnecting");
                            let _ = write.close().await;
                            continue;
                        }
                        channels.push(json!({ "name": "orders", "symbols": ["all"] }));
                        channels.push(json!({ "name": "positions", "symbols": ["all"] }));
                        channels.push(json!({ "name": "margins" }));
                    }

                    let sub_msg = json!({
                        "type": "subscribe",
                        "payload": { "channels": channels }
                    });

                    if let Err(e) = write.send(Message::Text(sub_msg.to_string().into())).await {
                        warn!(error = %e, role, "Failed to subscribe to WebSocket channels");
                        let _ = event_tx
                            .send(WsMarketEvent::Disconnected(e.to_string()))
                            .await;
                        continue;
                    }

                    let mut heartbeat = tokio::time::interval(Duration::from_secs(20));

                    loop {
                        tokio::select! {
                            _ = shutdown_rx.changed() => {
                                if *shutdown_rx.borrow() {
                                    let _ = write.close().await;
                                    return;
                                }
                            }
                            _ = heartbeat.tick() => {
                                let last_ts = self.last_message_epoch.load(Ordering::Relaxed);
                                let now_ts = chrono::Utc::now().timestamp();
                                if last_ts > 0 && (now_ts - last_ts) > self.stale_timeout_secs {
                                    warn!(role, idle_secs = now_ts - last_ts, "WebSocket feed stale; forcing reconnect");
                                    let _ = write.close().await;
                                    break;
                                }
                                let ping_payload = json!({ "type": "ping" });
                                if let Err(e) = write.send(Message::Text(ping_payload.to_string().into())).await {
                                    warn!(error = %e, role, "WebSocket heartbeat send failed");
                                    break;
                                }
                            }
                            msg_opt = read.next() => {
                                match msg_opt {
                                    Some(Ok(Message::Text(txt))) => {
                                        self.touch_timestamp();
                                        let default_tf = self
                                            .timeframes
                                            .first()
                                            .map(|tf| tf.as_str())
                                            .unwrap_or("5m");
                                        if let Some(evt) = parse_ws_message(&txt, default_tf) {
                                            if event_tx.send(evt).await.is_err() {
                                                return;
                                            }
                                        }
                                    }
                                    Some(Ok(Message::Ping(payload))) => {
                                        self.touch_timestamp();
                                        let _ = write.send(Message::Pong(payload)).await;
                                    }
                                    Some(Ok(Message::Pong(_))) => {
                                        self.touch_timestamp();
                                    }
                                    Some(Ok(Message::Close(frame))) => {
                                        warn!(?frame, role, "WebSocket closed by server");
                                        let _ = event_tx
                                            .send(WsMarketEvent::Disconnected("server closed socket".into()))
                                            .await;
                                        break;
                                    }
                                    Some(Err(e)) => {
                                        warn!(error = %e, role, "WebSocket read error");
                                        let _ = event_tx
                                            .send(WsMarketEvent::Disconnected(e.to_string()))
                                            .await;
                                        break;
                                    }
                                    None => {
                                        warn!(role, "WebSocket stream ended");
                                        let _ = event_tx
                                            .send(WsMarketEvent::Disconnected("stream ended".into()))
                                            .await;
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, attempt, role, "WebSocket connection failed");
                    let _ = event_tx
                        .send(WsMarketEvent::Disconnected(e.to_string()))
                        .await;
                }
            }

            attempt = attempt.saturating_add(1);
            let delay_secs = (2u64.pow(attempt.min(5))).min(30);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => {}
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
    }

    fn touch_timestamp(&self) {
        let now = chrono::Utc::now().timestamp();
        self.last_message_epoch.store(now, Ordering::Relaxed);
    }
}

pub fn parse_ws_message(raw: &str, default_timeframe: &str) -> Option<WsMarketEvent> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let msg_type = val.get("type").and_then(Value::as_str)?;

    if msg_type == "pong" {
        return None;
    }

    if msg_type == "key-auth" {
        let success = val.get("success").and_then(Value::as_bool).unwrap_or(false);
        if success {
            info!("[WS] Private WebSocket key-auth acknowledged");
        } else {
            warn!(response = %val, "[WS] Private WebSocket key-auth failed");
        }
        return None;
    }

    if msg_type == "subscriptions" {
        let channels = val
            .get("channels")
            .or_else(|| val.get("payload").and_then(|p| p.get("channels")))
            .and_then(Value::as_array);
        let count = channels.map(|a| a.len()).unwrap_or(0);
        if let Some(arr) = channels {
            for ch in arr {
                if let Some(err) = ch.get("error").and_then(Value::as_str) {
                    let name = ch.get("name").and_then(Value::as_str).unwrap_or("unknown");
                    warn!(channel = name, error = err, "[WS] Channel subscription rejected");
                }
            }
        }
        info!(channels_count = count, "[WS] Subscription acknowledgement received");
        return None;
    }

    if msg_type.starts_with("candlestick_") {
        // Supports both socket.india.delta.exchange (long keys) and public-socket.india.delta.exchange (compact keys)
        let symbol = val
            .get("symbol")
            .or_else(|| val.get("sy"))
            .and_then(Value::as_str)?
            .to_string();
        let tf = val
            .get("resolution")
            .or_else(|| val.get("res"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| {
                msg_type
                    .strip_prefix("candlestick_")
                    .unwrap_or(default_timeframe)
            })
            .to_string();
        let raw_time = val
            .get("candle_start_time")
            .or_else(|| val.get("cst"))
            .or_else(|| val.get("time"))
            .or_else(|| val.get("ts"))
            .and_then(Value::as_i64)?;
        let time_secs = normalize_epoch_secs(raw_time);

        let candle = CandleBar {
            time: time_secs,
            open: parse_num(val.get("open").or_else(|| val.get("o")))?,
            high: parse_num(val.get("high").or_else(|| val.get("h")))?,
            low: parse_num(val.get("low").or_else(|| val.get("l")))?,
            close: parse_num(val.get("close").or_else(|| val.get("c")))?,
            volume: parse_num(val.get("volume").or_else(|| val.get("v"))).unwrap_or(0.0),
        };
        return Some(WsMarketEvent::CandleUpdate {
            symbol,
            timeframe: tf,
            candle,
        });
    }

    if msg_type == "v2/ticker" || msg_type == "ticker" {
        let first_d = val
            .get("d")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first());
        let symbol = val
            .get("symbol")
            .or_else(|| val.get("sy"))
            .or_else(|| first_d.and_then(|d| d.get("s")))
            .and_then(Value::as_str)?
            .to_string();
        let mark_price = parse_num(
            val.get("mark_price")
                .or_else(|| first_d.and_then(|d| d.get("m"))),
        );
        let last_price = parse_num(
            val.get("close")
                .or_else(|| val.get("last_price"))
                .or_else(|| {
                    first_d
                        .and_then(|d| d.get("ohlc"))
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.get(3))
                }),
        );
        let spot_price = parse_num(val.get("spot_price").or_else(|| val.get("sp")));
        return Some(WsMarketEvent::TickerUpdate {
            symbol,
            mark_price,
            last_price,
            spot_price,
        });
    }

    if msg_type == "orders" {
        return Some(WsMarketEvent::OrderUpdate { raw: val });
    }

    if msg_type == "positions" {
        return Some(WsMarketEvent::PositionUpdate { raw: val });
    }

    None
}

fn normalize_epoch_secs(ts: i64) -> i64 {
    if ts > 1_000_000_000_000_000 {
        ts / 1_000_000
    } else if ts > 1_000_000_000_000 {
        ts / 1_000
    } else {
        ts
    }
}

fn parse_num(val: Option<&Value>) -> Option<f64> {
    match val? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_candlestick_ws_microseconds() {
        let msg = r#"{
            "type": "candlestick_5m",
            "symbol": "BTCUSD",
            "candle_start_time": 1712745300000000,
            "open": "68000.5",
            "high": "68150.0",
            "low": "67950.0",
            "close": "68100.0",
            "volume": 124.5
        }"#;
        let evt = parse_ws_message(msg, "5m").unwrap();
        match evt {
            WsMarketEvent::CandleUpdate {
                symbol,
                timeframe,
                candle,
            } => {
                assert_eq!(symbol, "BTCUSD");
                assert_eq!(timeframe, "5m");
                assert_eq!(candle.time, 1712745300);
                assert!((candle.close - 68100.0).abs() < 1e-6);
            }
            _ => panic!("expected CandleUpdate"),
        }
    }

    #[test]
    fn test_parse_ticker_ws() {
        let msg = r#"{
            "type": "v2/ticker",
            "symbol": "ETHUSD",
            "mark_price": "3450.25",
            "close": "3451.0",
            "spot_price": "3449.8"
        }"#;
        let evt = parse_ws_message(msg, "5m").unwrap();
        match evt {
            WsMarketEvent::TickerUpdate {
                symbol,
                mark_price,
                last_price,
                spot_price,
            } => {
                assert_eq!(symbol, "ETHUSD");
                assert_eq!(mark_price, Some(3450.25));
                assert_eq!(last_price, Some(3451.0));
                assert_eq!(spot_price, Some(3449.8));
            }
            _ => panic!("expected TickerUpdate"),
        }
    }

    #[test]
    fn test_parse_compact_public_socket_candle_and_ticker() {
        let candle_msg = r#"{
            "c": 46349.0,
            "cst": 1796580600000000,
            "h": 46497.0,
            "l": 46320.0,
            "o": 46481.0,
            "res": "5m",
            "sy": "BTCUSD",
            "ts": 1796580709434033,
            "type": "candlestick_5m",
            "v": 87996.0
        }"#;
        let evt = parse_ws_message(candle_msg, "1m").unwrap();
        match evt {
            WsMarketEvent::CandleUpdate {
                symbol,
                timeframe,
                candle,
            } => {
                assert_eq!(symbol, "BTCUSD");
                assert_eq!(timeframe, "5m");
                assert_eq!(candle.time, 1796580600);
                assert!((candle.close - 46349.0).abs() < 1e-6);
                assert!((candle.volume - 87996.0).abs() < 1e-6);
            }
            _ => panic!("expected CandleUpdate"),
        }

        let ticker_msg = r#"{
            "d": [{"i": 27, "m": "46342.11645271", "ohlc": [44619.5, 47289.0, 42531.0, 46355.5], "s": "BTCUSD"}],
            "sp": "46365.4",
            "sy": "BTCUSD",
            "ts": 1796580730299190,
            "type": "ticker"
        }"#;
        let tevt = parse_ws_message(ticker_msg, "5m").unwrap();
        match tevt {
            WsMarketEvent::TickerUpdate {
                symbol,
                mark_price,
                last_price,
                spot_price,
            } => {
                assert_eq!(symbol, "BTCUSD");
                assert_eq!(mark_price, Some(46342.11645271));
                assert_eq!(last_price, Some(46355.5));
                assert_eq!(spot_price, Some(46365.4));
            }
            _ => panic!("expected TickerUpdate"),
        }
    }
}
