use crate::exchange::rest::{ExchangeOrder, ExchangePosition};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PositionSide {
    Long,
    Short,
}

impl PositionSide {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Long => "long",
            Self::Short => "short",
        }
    }

    pub fn entry_order_side(&self) -> &'static str {
        match self {
            Self::Long => "buy",
            Self::Short => "sell",
        }
    }

    pub fn exit_order_side(&self) -> &'static str {
        match self {
            Self::Long => "sell",
            Self::Short => "buy",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedPosition {
    pub trade_id: String,
    pub product_id: i64,
    pub symbol: String,
    pub side: PositionSide,
    pub size: i64,
    #[serde(default = "default_contract_value")]
    pub contract_value: f64,
    pub entry_price: f64,
    pub initial_stop_loss: f64,
    pub current_stop_loss: f64,
    pub take_profit: f64,
    pub atr_at_entry: f64,
    pub risk_distance: f64,
    pub highest_price_seen: f64,
    pub lowest_price_seen: f64,
    pub break_even_moved: bool,
    pub sl_order_id: Option<i64>,
    pub tp_order_id: Option<i64>,
    pub used_margin: f64,
    pub entry_fee: f64,
    pub unrealized_pnl: f64,
}

fn default_contract_value() -> f64 {
    1.0
}

impl ManagedPosition {
    pub fn open_risk_usd(&self) -> f64 {
        self.risk_distance.max(0.0) * (self.size as f64) * self.contract_value.max(0.0)
    }

    pub fn unrealized_pnl_at(&self, price: f64, contract_value: f64) -> f64 {
        let diff = match self.side {
            PositionSide::Long => price - self.entry_price,
            PositionSide::Short => self.entry_price - price,
        };
        diff * (self.size as f64) * contract_value
    }

    pub fn current_r_multiple(&self, price: f64) -> f64 {
        if self.risk_distance <= 0.0 {
            return 0.0;
        }
        let favorable = match self.side {
            PositionSide::Long => price - self.entry_price,
            PositionSide::Short => self.entry_price - price,
        };
        favorable / self.risk_distance
    }
}

#[derive(Debug, Clone)]
pub struct ReconciliationReport {
    pub recovered_exchange_positions: Vec<ExchangePosition>,
    pub open_exchange_orders: Vec<ExchangeOrder>,
    pub orphan_local_trades_closed: usize,
    pub adopted_exchange_positions: usize,
}

pub fn exchange_pos_side_and_abs_size(pos: &ExchangePosition) -> Option<(PositionSide, i64)> {
    let abs_size = pos.size.abs().round() as i64;
    if abs_size == 0 {
        return None;
    }
    if pos.size > 0.0 {
        Some((PositionSide::Long, abs_size))
    } else {
        Some((PositionSide::Short, abs_size))
    }
}
