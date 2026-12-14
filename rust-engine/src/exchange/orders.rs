use crate::exchange::rest::{
    CancelOrderRequest, DeltaRestClient, EditOrderRequest, ExchangeError, ExchangeOrder,
    PlaceOrderRequest, ProductSpec,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderLifecycleState {
    New,
    Submitted,
    Open,
    PartiallyFilled,
    Filled,
    Cancelled,
    Rejected,
    TimeoutReconciling,
}

impl OrderLifecycleState {
    pub fn from_exchange_state(state: &str, size: f64, unfilled: f64) -> Self {
        match state.to_ascii_lowercase().as_str() {
            "closed" | "filled" => {
                if unfilled <= 0.0 {
                    Self::Filled
                } else {
                    Self::PartiallyFilled
                }
            }
            "cancelled" | "canceled" => {
                if unfilled < size && unfilled > 0.0 {
                    Self::PartiallyFilled
                } else {
                    Self::Cancelled
                }
            }
            "rejected" => Self::Rejected,
            "open" | "pending" => {
                if unfilled < size && unfilled > 0.0 {
                    Self::PartiallyFilled
                } else {
                    Self::Open
                }
            }
            _ => Self::Submitted,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::New => "NEW",
            Self::Submitted => "SUBMITTED",
            Self::Open => "OPEN",
            Self::PartiallyFilled => "PARTIALLY_FILLED",
            Self::Filled => "FILLED",
            Self::Cancelled => "CANCELLED",
            Self::Rejected => "REJECTED",
            Self::TimeoutReconciling => "TIMEOUT_RECONCILING",
        }
    }
}

pub fn generate_client_order_id(prefix: &str, symbol: &str) -> String {
    let short_id = &Uuid::new_v4().simple().to_string()[..10];
    format!("{prefix}-{symbol}-{short_id}")
}

pub fn format_price_to_tick(price: f64, tick_size: f64) -> String {
    let tick = if tick_size > 0.0 { tick_size } else { 0.01 };
    let rounded = (price / tick).round() * tick;
    let decimals = decimal_places_for_step(tick);
    format!("{rounded:.decimals$}")
}

fn decimal_places_for_step(step: f64) -> usize {
    let s = format!("{step:.10}");
    let trimmed = s.trim_end_matches('0');
    match trimmed.find('.') {
        Some(idx) => trimmed.len() - idx - 1,
        None => 0,
    }
}

/// Submits an order safely and verifies actual exchange fill/status.
/// On ambiguous transport timeout, reconciles via `client_order_id` before taking action.
pub async fn submit_and_verify_order(
    rest: &DeltaRestClient,
    req: &PlaceOrderRequest,
    timeout_secs: u64,
) -> Result<ExchangeOrder, ExchangeError> {
    let submitted = match rest.place_order(req).await {
        Ok(order) => order,
        Err(ExchangeError::Timeout) | Err(ExchangeError::Transport(_)) => {
            warn!(
                client_order_id = ?req.client_order_id,
                "Order submission encountered ambiguous network error/timeout; reconciling by client_order_id"
            );
            if let Some(cid) = &req.client_order_id {
                tokio::time::sleep(Duration::from_millis(800)).await;
                let matches = rest.get_orders_by_client_id(cid).await?;
                if let Some(found) = matches.into_iter().next() {
                    info!(
                        order_id = found.id,
                        state = %found.state,
                        "Recovered order after ambiguous submission timeout"
                    );
                    found
                } else {
                    return Err(ExchangeError::Timeout);
                }
            } else {
                return Err(ExchangeError::Timeout);
            }
        }
        Err(e) => return Err(e),
    };

    verify_order_execution(rest, submitted, timeout_secs).await
}

pub async fn verify_order_execution(
    rest: &DeltaRestClient,
    initial: ExchangeOrder,
    timeout_secs: u64,
) -> Result<ExchangeOrder, ExchangeError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs.max(3));
    let mut current = initial;

    loop {
        let state_lc = current.state.to_ascii_lowercase();
        if matches!(state_lc.as_str(), "closed" | "filled" | "cancelled" | "rejected") {
            return Ok(current);
        }

        // For resting protective stop orders, open/pending IS the verified target state!
        if current.stop_order_type.is_some() && matches!(state_lc.as_str(), "open" | "pending") {
            return Ok(current);
        }

        if tokio::time::Instant::now() >= deadline {
            warn!(
                order_id = current.id,
                state = %current.state,
                unfilled = current.unfilled_size,
                "Order verification reached timeout"
            );
            return Ok(current);
        }

        tokio::time::sleep(Duration::from_millis(500)).await;
        match rest.get_order(current.id).await {
            Ok(updated) => current = updated,
            Err(e) => {
                warn!(order_id = current.id, error = %e, "Polling order status failed, retrying");
            }
        }
    }
}

pub async fn place_protective_stop_loss(
    rest: &DeltaRestClient,
    product: &ProductSpec,
    close_side: &str,
    size: i64,
    stop_price: f64,
    trigger_method: &str,
    client_order_id: String,
) -> Result<ExchangeOrder, ExchangeError> {
    let req = PlaceOrderRequest {
        product_id: product.id,
        product_symbol: Some(product.symbol.clone()),
        side: close_side.to_string(),
        order_type: "market_order".to_string(),
        size,
        limit_price: None,
        stop_price: Some(format_price_to_tick(
            stop_price,
            product.effective_tick_size(),
        )),
        trail_amount: None,
        stop_order_type: Some("stop_loss_order".to_string()),
        stop_trigger_method: Some(trigger_method.to_string()),
        time_in_force: Some("gtc".to_string()),
        reduce_only: Some(true),
        client_order_id: Some(client_order_id),
        bracket_stop_loss_price: None,
        bracket_take_profit_price: None,
        bracket_stop_trigger_method: None,
    };
    submit_and_verify_order(rest, &req, 5).await
}

pub async fn place_protective_take_profit(
    rest: &DeltaRestClient,
    product: &ProductSpec,
    close_side: &str,
    size: i64,
    tp_price: f64,
    trigger_method: &str,
    client_order_id: String,
) -> Result<ExchangeOrder, ExchangeError> {
    let req = PlaceOrderRequest {
        product_id: product.id,
        product_symbol: Some(product.symbol.clone()),
        side: close_side.to_string(),
        order_type: "market_order".to_string(),
        size,
        limit_price: None,
        stop_price: Some(format_price_to_tick(
            tp_price,
            product.effective_tick_size(),
        )),
        trail_amount: None,
        stop_order_type: Some("take_profit_order".to_string()),
        stop_trigger_method: Some(trigger_method.to_string()),
        time_in_force: Some("gtc".to_string()),
        reduce_only: Some(true),
        client_order_id: Some(client_order_id),
        bracket_stop_loss_price: None,
        bracket_take_profit_price: None,
        bracket_stop_trigger_method: None,
    };
    submit_and_verify_order(rest, &req, 5).await
}

pub async fn update_stop_order_price(
    rest: &DeltaRestClient,
    order_id: i64,
    product: &ProductSpec,
    new_stop_price: f64,
) -> Result<ExchangeOrder, ExchangeError> {
    let req = EditOrderRequest {
        id: order_id,
        product_id: product.id,
        size: None,
        limit_price: None,
        stop_price: Some(format_price_to_tick(
            new_stop_price,
            product.effective_tick_size(),
        )),
        trail_amount: None,
    };
    rest.edit_order(&req).await
}

pub async fn close_position_market(
    rest: &DeltaRestClient,
    product: &ProductSpec,
    close_side: &str,
    size: i64,
    client_order_id: String,
) -> Result<ExchangeOrder, ExchangeError> {
    let req = PlaceOrderRequest {
        product_id: product.id,
        product_symbol: Some(product.symbol.clone()),
        side: close_side.to_string(),
        order_type: "market_order".to_string(),
        size,
        limit_price: None,
        stop_price: None,
        trail_amount: None,
        stop_order_type: None,
        stop_trigger_method: None,
        time_in_force: Some("ioc".to_string()),
        reduce_only: Some(true),
        client_order_id: Some(client_order_id),
        bracket_stop_loss_price: None,
        bracket_take_profit_price: None,
        bracket_stop_trigger_method: None,
    };
    submit_and_verify_order(rest, &req, 10).await
}

pub async fn cancel_order_safe(
    rest: &DeltaRestClient,
    order_id: i64,
    product_id: i64,
) -> Result<(), ExchangeError> {
    rest.cancel_order(&CancelOrderRequest {
        id: order_id,
        product_id,
    })
    .await
    .map(|_| ())
}
