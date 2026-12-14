use crate::exchange::authentication::DeltaCredentials;
use crate::monitoring::redact_secrets;
use rand::Rng;
use reqwest::{Client, Method, StatusCode};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use thiserror::Error;
use tracing::{debug, warn};

#[derive(Debug, Error)]
pub enum ExchangeError {
    #[error("HTTP transport error: {0}")]
    Transport(String),
    #[error("rate limited by Delta Exchange (429)")]
    RateLimited,
    #[error("authentication failed ({status}): {message}")]
    AuthenticationFailed { status: u16, message: String },
    #[error("exchange API error ({status}): {message}")]
    ApiError { status: u16, message: String },
    #[error("response deserialization error: {0}")]
    ParseError(String),
    #[error("request timed out")]
    Timeout,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiEnvelope<T> {
    pub success: bool,
    pub result: Option<T>,
    pub error: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AssetInfo {
    pub id: Option<i64>,
    pub symbol: String,
    pub precision: Option<i32>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProductSpec {
    pub id: i64,
    pub symbol: String,
    pub description: Option<String>,
    pub contract_type: String,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub contract_value: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub tick_size: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub maker_commission_rate: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub taker_commission_rate: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub initial_margin: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub maintenance_margin: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub default_leverage: Option<f64>,
    pub state: Option<String>,
    pub settling_asset: Option<AssetInfo>,
    pub quoting_asset: Option<AssetInfo>,
    pub underlying_asset: Option<AssetInfo>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub max_leverage_notional: Option<f64>,
}

impl ProductSpec {
    pub fn effective_contract_value(&self) -> f64 {
        self.contract_value.filter(|&v| v > 0.0).unwrap_or(1.0)
    }

    pub fn effective_tick_size(&self) -> f64 {
        self.tick_size.filter(|&v| v > 0.0).unwrap_or(0.01)
    }

    pub fn effective_taker_fee(&self, default_fee: f64) -> f64 {
        self.taker_commission_rate
            .filter(|&v| v >= 0.0)
            .unwrap_or(default_fee)
    }

    pub fn supports_short(&self) -> bool {
        matches!(
            self.contract_type.as_str(),
            "perpetual_futures" | "futures" | "call_options" | "put_options"
        )
    }

    pub fn settling_symbol(&self) -> &str {
        self.settling_asset
            .as_ref()
            .map(|a| a.symbol.as_str())
            .unwrap_or("USD")
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WalletBalanceItem {
    pub asset_id: Option<i64>,
    pub asset_symbol: Option<String>,
    #[serde(default, deserialize_with = "de_f64_from_any")]
    pub balance: f64,
    #[serde(default, deserialize_with = "de_f64_from_any")]
    pub available_balance: f64,
    #[serde(default, deserialize_with = "de_f64_from_any")]
    pub order_margin: f64,
    #[serde(default, deserialize_with = "de_f64_from_any")]
    pub position_margin: f64,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub blocked_margin: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub unrealized_pnl: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub realized_pnl: Option<f64>,
    #[serde(default)]
    pub portfolio_margin: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ExchangePosition {
    pub user_id: Option<i64>,
    pub product_id: i64,
    pub product_symbol: Option<String>,
    #[serde(default, deserialize_with = "de_f64_from_any")]
    pub size: f64,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub entry_price: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub margin: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub liquidation_price: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub unrealized_pnl: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub realized_pnl: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub realized_funding: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ExchangeOrder {
    pub id: i64,
    pub user_id: Option<i64>,
    pub product_id: i64,
    pub product_symbol: Option<String>,
    pub side: String,
    pub order_type: String,
    pub state: String,
    #[serde(default, deserialize_with = "de_f64_from_any")]
    pub size: f64,
    #[serde(default, deserialize_with = "de_f64_from_any")]
    pub unfilled_size: f64,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub limit_price: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub stop_price: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub average_fill_price: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub paid_commission: Option<f64>,
    pub stop_order_type: Option<String>,
    pub reduce_only: Option<bool>,
    pub client_order_id: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CandleBar {
    pub time: i64,
    #[serde(deserialize_with = "de_f64_from_any")]
    pub open: f64,
    #[serde(deserialize_with = "de_f64_from_any")]
    pub high: f64,
    #[serde(deserialize_with = "de_f64_from_any")]
    pub low: f64,
    #[serde(deserialize_with = "de_f64_from_any")]
    pub close: f64,
    #[serde(default, deserialize_with = "de_f64_from_any")]
    pub volume: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TickerSnapshot {
    pub symbol: String,
    pub product_id: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub mark_price: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub spot_price: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub close: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub volume: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FillRecord {
    pub id: i64,
    pub order_id: Option<i64>,
    pub product_id: Option<i64>,
    pub product_symbol: Option<String>,
    pub side: Option<String>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub size: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub price: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub commission: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_from_any")]
    pub realized_pnl: Option<f64>,
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaceOrderRequest {
    pub product_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_symbol: Option<String>,
    pub side: String,
    pub order_type: String,
    pub size: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trail_amount: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_order_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_trigger_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_in_force: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reduce_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_order_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bracket_stop_loss_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bracket_take_profit_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bracket_stop_trigger_method: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EditOrderRequest {
    pub id: i64,
    pub product_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trail_amount: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CancelOrderRequest {
    pub id: i64,
    pub product_id: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SetLeverageRequest {
    pub leverage: String,
}

#[derive(Clone)]
pub struct DeltaRestClient {
    http: Client,
    base_url: String,
    credentials: Option<DeltaCredentials>,
    max_retries: usize,
}

impl DeltaRestClient {
    pub fn new(
        base_url: impl Into<String>,
        credentials: Option<DeltaCredentials>,
        timeout_secs: u64,
    ) -> anyhow::Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(timeout_secs.max(2)))
            .connect_timeout(Duration::from_secs(5))
            .user_agent("delta-trading-bot/0.1.0")
            .build()?;

        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            credentials,
            max_retries: 3,
        })
    }

    pub async fn get_products(&self) -> Result<Vec<ProductSpec>, ExchangeError> {
        self.request_with_retry(Method::GET, "/v2/products", "?states=live", None, false, true)
            .await
    }

    pub async fn get_ticker(&self, symbol: &str) -> Result<TickerSnapshot, ExchangeError> {
        let path = format!("/v2/tickers/{symbol}");
        self.request_with_retry(Method::GET, &path, "", None, false, true)
            .await
    }

    pub async fn get_historical_candles(
        &self,
        symbol: &str,
        resolution: &str,
        start_secs: i64,
        end_secs: i64,
    ) -> Result<Vec<CandleBar>, ExchangeError> {
        let query = format!(
            "?resolution={resolution}&symbol={symbol}&start={start_secs}&end={end_secs}"
        );
        self.request_with_retry(Method::GET, "/v2/history/candles", &query, None, false, true)
            .await
    }

    pub async fn get_wallet_balances(&self) -> Result<Vec<WalletBalanceItem>, ExchangeError> {
        self.request_with_retry(Method::GET, "/v2/wallet/balances", "", None, true, true)
            .await
    }

    pub async fn get_margined_positions(&self) -> Result<Vec<ExchangePosition>, ExchangeError> {
        self.request_with_retry(Method::GET, "/v2/positions/margined", "", None, true, true)
            .await
    }

    pub async fn get_positions_by_product(
        &self,
        product_id: i64,
    ) -> Result<Value, ExchangeError> {
        let query = format!("?product_id={product_id}");
        self.request_with_retry(Method::GET, "/v2/positions", &query, None, true, true)
            .await
    }

    pub async fn get_open_orders(
        &self,
        product_id: Option<i64>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        let query = match product_id {
            Some(pid) => format!("?states=open,pending&product_id={pid}"),
            None => "?states=open,pending".to_string(),
        };
        self.request_with_retry(Method::GET, "/v2/orders", &query, None, true, true)
            .await
    }

    pub async fn get_order(&self, order_id: i64) -> Result<ExchangeOrder, ExchangeError> {
        let path = format!("/v2/orders/{order_id}");
        self.request_with_retry(Method::GET, &path, "", None, true, true)
            .await
    }

    pub async fn get_orders_by_client_id(
        &self,
        client_order_id: &str,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        let query = format!("?client_order_id={client_order_id}");
        self.request_with_retry(Method::GET, "/v2/orders", &query, None, true, true)
            .await
    }

    pub async fn get_fills(&self, page_size: usize) -> Result<Vec<FillRecord>, ExchangeError> {
        let query = format!("?page_size={page_size}");
        self.request_with_retry(Method::GET, "/v2/fills", &query, None, true, true)
            .await
    }

    /// Never automatically retries non-idempotent POST order submission on network timeout.
    pub async fn place_order(
        &self,
        req: &PlaceOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        let body = serde_json::to_string(req)
            .map_err(|e| ExchangeError::ParseError(e.to_string()))?;
        self.request_with_retry(Method::POST, "/v2/orders", "", Some(body), true, false)
            .await
    }

    pub async fn edit_order(
        &self,
        req: &EditOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        let body = serde_json::to_string(req)
            .map_err(|e| ExchangeError::ParseError(e.to_string()))?;
        self.request_with_retry(Method::PUT, "/v2/orders", "", Some(body), true, false)
            .await
    }

    pub async fn cancel_order(
        &self,
        req: &CancelOrderRequest,
    ) -> Result<Value, ExchangeError> {
        let body = serde_json::to_string(req)
            .map_err(|e| ExchangeError::ParseError(e.to_string()))?;
        self.request_with_retry(Method::DELETE, "/v2/orders", "", Some(body), true, true)
            .await
    }

    pub async fn set_order_leverage(
        &self,
        product_id: i64,
        leverage: u32,
    ) -> Result<Value, ExchangeError> {
        let path = format!("/v2/products/{product_id}/orders/leverage");
        let body = serde_json::to_string(&SetLeverageRequest {
            leverage: leverage.to_string(),
        })
        .map_err(|e| ExchangeError::ParseError(e.to_string()))?;
        self.request_with_retry(Method::POST, &path, "", Some(body), true, true)
            .await
    }

    async fn request_with_retry<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query_string: &str,
        body: Option<String>,
        authenticated: bool,
        allow_retry: bool,
    ) -> Result<T, ExchangeError> {
        let attempts = if allow_retry { self.max_retries + 1 } else { 1 };
        let url = format!("{}{}{}", self.base_url, path, query_string);
        let body_str = body.unwrap_or_default();

        for attempt in 0..attempts {
            let mut req_builder = self.http.request(method.clone(), &url);
            if authenticated {
                let creds = self.credentials.as_ref().ok_or_else(|| {
                    ExchangeError::AuthenticationFailed {
                        status: 401,
                        message: "missing API credentials".into(),
                    }
                })?;
                let headers = creds
                    .build_auth_headers(method.as_str(), path, query_string, &body_str)
                    .map_err(|e| ExchangeError::AuthenticationFailed {
                        status: 401,
                        message: e.to_string(),
                    })?;
                req_builder = req_builder.headers(headers);
            } else {
                req_builder = req_builder.header("accept", "application/json");
            }

            if !body_str.is_empty() {
                req_builder = req_builder.body(body_str.clone());
            }

            debug!(method = %method, path = %path, attempt = attempt + 1, "Dispatching Delta REST request");
            let resp_res = req_builder.send().await;

            match resp_res {
                Ok(resp) => {
                    let status = resp.status();
                    let raw_text = resp
                        .text()
                        .await
                        .map_err(|e| ExchangeError::Transport(e.to_string()))?;

                    let sanitized_err = if let Some(creds) = &self.credentials {
                        redact_secrets(&raw_text, &creds.api_key, &creds.api_secret)
                    } else {
                        raw_text.clone()
                    };

                    if status == StatusCode::TOO_MANY_REQUESTS {
                        if attempt + 1 < attempts {
                            let wait_ms = backoff_ms(attempt, 1000);
                            warn!(path = %path, wait_ms, "Rate limited (429), backing off");
                            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                            continue;
                        }
                        return Err(ExchangeError::RateLimited);
                    }

                    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                        return Err(ExchangeError::AuthenticationFailed {
                            status: status.as_u16(),
                            message: sanitized_err,
                        });
                    }

                    if status.is_server_error() {
                        if attempt + 1 < attempts {
                            let wait_ms = backoff_ms(attempt, 500);
                            warn!(status = status.as_u16(), path = %path, wait_ms, "Exchange 5xx, retrying");
                            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                            continue;
                        }
                        return Err(ExchangeError::ApiError {
                            status: status.as_u16(),
                            message: sanitized_err,
                        });
                    }

                    if !status.is_success() {
                        return Err(ExchangeError::ApiError {
                            status: status.as_u16(),
                            message: sanitized_err,
                        });
                    }

                    let envelope: ApiEnvelope<T> = serde_json::from_str(&raw_text).map_err(|e| {
                        ExchangeError::ParseError(format!("{e}; body={sanitized_err}"))
                    })?;

                    if !envelope.success {
                        return Err(ExchangeError::ApiError {
                            status: status.as_u16(),
                            message: format!(
                                "API returned success=false: {:?}",
                                envelope.error
                            ),
                        });
                    }

                    return envelope.result.ok_or_else(|| {
                        ExchangeError::ParseError("missing 'result' field in API envelope".into())
                    });
                }
                Err(err) => {
                    let is_timeout = err.is_timeout();
                    if attempt + 1 < attempts {
                        let wait_ms = backoff_ms(attempt, 400);
                        warn!(path = %path, wait_ms, error = %err, "REST transport error, retrying");
                        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                        continue;
                    }
                    if is_timeout {
                        return Err(ExchangeError::Timeout);
                    }
                    return Err(ExchangeError::Transport(err.to_string()));
                }
            }
        }

        Err(ExchangeError::Transport("exhausted retry budget".into()))
    }
}

fn backoff_ms(attempt: usize, base_ms: u64) -> u64 {
    let jitter: u64 = rand::thread_rng().gen_range(50..250);
    base_ms * (1u64 << attempt.min(5)) + jitter
}

fn de_f64_from_any<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    match val {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| serde::de::Error::custom("invalid number")),
        Value::String(s) => {
            if s.trim().is_empty() {
                Ok(0.0)
            } else {
                s.trim().parse::<f64>().map_err(serde::de::Error::custom)
            }
        }
        Value::Null => Ok(0.0),
        other => Err(serde::de::Error::custom(format!("expected float or string, got {other}"))),
    }
}

fn de_opt_f64_from_any<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<Value>::deserialize(deserializer)?;
    match opt {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(n.as_f64()),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(None)
            } else {
                t.parse::<f64>()
                    .map(Some)
                    .map_err(serde::de::Error::custom)
            }
        }
        Some(other) => Err(serde::de::Error::custom(format!(
            "expected optional float or string, got {other}"
        ))),
    }
}
