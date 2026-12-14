use crate::config::AppConfig;
use crate::exchange::account::AccountBalanceSnapshot;
use crate::exchange::rest::ProductSpec;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SizingError {
    #[error("invalid price or stop-loss parameters: {0}")]
    InvalidPriceGeometry(String),
    #[error("insufficient usable capital after reserve requirement (usable={usable:.4}, required_min={min_required:.4})")]
    InsufficientUsableCapital { usable: f64, min_required: f64 },
    #[error("capital utilization limit reached (used={used:.4}, max_allowed={max_allowed:.4})")]
    MaxUtilizationReached { used: f64, max_allowed: f64 },
    #[error("calculated contract size {raw_contracts:.4} is below exchange minimum (1 contract)")]
    BelowMinimumOrderSize { raw_contracts: f64 },
    #[error("invalid contract specification for {symbol}: {reason}")]
    InvalidContractSpec { symbol: String, reason: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PositionSizeResult {
    pub contracts: i64,
    pub notional_value: f64,
    pub required_margin: f64,
    pub risk_amount: f64,
    pub estimated_fees: f64,
    pub estimated_slippage: f64,
    pub leverage_used: f64,
}

/// Computes dynamic contract quantity strictly respecting:
/// - Realized wallet balance (no unrealized compounding unless explicitly configured)
/// - `AUTO_COMPOUND_PROFITS` policy (compounds equity growth dynamically when true; caps to baseline when false)
/// - Reserve balance percentage (never touch reserved funds)
/// - Max capital utilization & per-symbol exposure limit
/// - Risk per trade adjusted for stop-loss distance + estimated fees + slippage + funding
/// - Regime/AI conservative down-scaling (`size_multiplier <= 1.0`, never scales up)
/// - Instrument contract multiplier (`contract_value`), tick/lot precision, and leverage
pub fn calculate_position_size(
    cfg: &AppConfig,
    balance: &AccountBalanceSnapshot,
    product: &ProductSpec,
    entry_price: f64,
    stop_loss_price: f64,
    current_total_used_margin: f64,
    size_multiplier: f64,
) -> Result<PositionSizeResult, SizingError> {
    calculate_position_size_with_baseline(
        cfg,
        balance,
        product,
        entry_price,
        stop_loss_price,
        current_total_used_margin,
        size_multiplier,
        None,
    )
}

/// Same as `calculate_position_size`, with an optional baseline equity used to cap profit
/// compounding when `AUTO_COMPOUND_PROFITS=false`.
#[allow(clippy::too_many_arguments)]
pub fn calculate_position_size_with_baseline(
    cfg: &AppConfig,
    balance: &AccountBalanceSnapshot,
    product: &ProductSpec,
    entry_price: f64,
    stop_loss_price: f64,
    current_total_used_margin: f64,
    size_multiplier: f64,
    compounding_baseline: Option<f64>,
) -> Result<PositionSizeResult, SizingError> {
    if entry_price <= 0.0 || !entry_price.is_finite() {
        return Err(SizingError::InvalidPriceGeometry(
            "entry price must be finite and positive".into(),
        ));
    }

    let stop_distance = (entry_price - stop_loss_price).abs();
    if stop_distance <= 0.0 || !stop_distance.is_finite() {
        return Err(SizingError::InvalidPriceGeometry(
            "stop-loss price must differ from entry price".into(),
        ));
    }

    let contract_value = product.effective_contract_value();
    if contract_value <= 0.0 || !contract_value.is_finite() {
        return Err(SizingError::InvalidContractSpec {
            symbol: product.symbol.clone(),
            reason: "contract_value must be positive".into(),
        });
    }

    if product.effective_tick_size() <= 0.0 {
        return Err(SizingError::InvalidContractSpec {
            symbol: product.symbol.clone(),
            reason: "tick_size must be positive".into(),
        });
    }

    // Never compound using unrealized profits unless explicitly enabled in policy
    let raw_base_equity = if cfg.compound_unrealized_profits {
        balance.account_equity.max(0.0)
    } else {
        balance.total_wallet_balance.max(0.0)
    };
    let sizing_cap = |v: f64| -> f64 {
        if cfg.auto_compound_profits {
            v
        } else if let Some(base) = compounding_baseline.filter(|b| b.is_finite() && *b > 0.0) {
            v.min(base)
        } else {
            v
        }
    };
    let base_equity = sizing_cap(raw_base_equity);
    let sizing_wallet = sizing_cap(balance.total_wallet_balance.max(0.0));

    if base_equity <= 0.0 || balance.available_balance <= 0.0 {
        return Err(SizingError::InsufficientUsableCapital {
            usable: 0.0,
            min_required: 0.0,
        });
    }

    let safe_multiplier = size_multiplier.clamp(0.1, 1.0);

    // Reserve protection: keep RESERVE_BALANCE_PERCENT of total wallet balance untouched
    let reserved_floor = balance.total_wallet_balance * (cfg.reserve_balance_pct / 100.0);
    let usable_after_reserve = (balance.available_balance - reserved_floor).max(0.0);

    // Utilization cap across entire account + per-symbol exposure cap
    let max_utilization_budget = sizing_wallet * (cfg.max_capital_utilization_pct / 100.0);
    let remaining_utilization_budget =
        (max_utilization_budget - current_total_used_margin).max(0.0);

    if remaining_utilization_budget <= 0.0 {
        return Err(SizingError::MaxUtilizationReached {
            used: current_total_used_margin,
            max_allowed: max_utilization_budget,
        });
    }

    let max_symbol_margin = sizing_wallet * (cfg.max_exposure_per_symbol_pct / 100.0);
    let max_margin_for_trade = usable_after_reserve
        .min(remaining_utilization_budget)
        .min(max_symbol_margin);

    let fee_rate = product.effective_taker_fee(cfg.taker_fee_rate);
    let slippage_rate = cfg.estimated_slippage_bps / 10_000.0;
    let funding_rate = cfg.funding_rate_bps / 10_000.0;
    let leverage = (cfg.max_leverage.max(1) as f64).min(
        product
            .default_leverage
            .filter(|&l| l >= 1.0)
            .unwrap_or(cfg.max_leverage as f64),
    );

    // Effective risk per 1 contract includes SL distance + round-trip taker fees + slippage + funding
    let round_trip_cost_per_unit =
        entry_price * (2.0 * fee_rate + 2.0 * slippage_rate + funding_rate);
    let risk_per_contract = (stop_distance + round_trip_cost_per_unit) * contract_value;

    let risk_amount = base_equity * (cfg.risk_per_trade_pct / 100.0) * safe_multiplier;
    let raw_contracts_by_risk = risk_amount / risk_per_contract;

    let notional_per_contract = entry_price * contract_value;
    let margin_per_contract = (notional_per_contract / leverage) + (notional_per_contract * fee_rate);

    if max_margin_for_trade < margin_per_contract {
        return Err(SizingError::InsufficientUsableCapital {
            usable: max_margin_for_trade,
            min_required: margin_per_contract,
        });
    }

    let max_contracts_by_margin = max_margin_for_trade / margin_per_contract;
    let raw_contracts = raw_contracts_by_risk.min(max_contracts_by_margin);

    let mut contracts = raw_contracts.floor() as i64;

    if let Some(max_notional) = product.max_leverage_notional {
        if max_notional > 0.0 {
            let max_by_exchange = (max_notional / notional_per_contract).floor() as i64;
            contracts = contracts.min(max_by_exchange);
        }
    }

    if contracts < 1 {
        return Err(SizingError::BelowMinimumOrderSize { raw_contracts });
    }

    let final_risk_amount = (contracts as f64) * risk_per_contract;
    if final_risk_amount > risk_amount * 1.0001 {
        return Err(SizingError::BelowMinimumOrderSize { raw_contracts });
    }

    let notional_value = (contracts as f64) * notional_per_contract;
    let required_margin = (contracts as f64) * margin_per_contract;
    let estimated_fees = notional_value * (2.0 * fee_rate);
    let estimated_slippage = notional_value * (2.0 * slippage_rate);

    Ok(PositionSizeResult {
        contracts,
        notional_value,
        required_margin,
        risk_amount: final_risk_amount,
        estimated_fees,
        estimated_slippage,
        leverage_used: leverage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::collections::HashMap;

    fn test_config() -> AppConfig {
        let mut map = HashMap::new();
        map.insert("DELTA_API_KEY", "k");
        map.insert("DELTA_API_SECRET", "s");
        map.insert("RISK_PER_TRADE", "0.5");
        map.insert("MAX_CAPITAL_UTILIZATION", "25");
        map.insert("RESERVE_BALANCE_PERCENT", "50");
        map.insert("MAX_LEVERAGE", "1");
        AppConfig::from_lookup(|k| map.get(k).map(|v| v.to_string())).unwrap()
    }

    fn btc_product() -> ProductSpec {
        ProductSpec {
            id: 27,
            symbol: "BTCUSD".into(),
            description: None,
            contract_type: "perpetual_futures".into(),
            contract_value: Some(0.001),
            tick_size: Some(0.5),
            maker_commission_rate: Some(0.0002),
            taker_commission_rate: Some(0.0005),
            initial_margin: Some(0.01),
            maintenance_margin: Some(0.005),
            default_leverage: Some(10.0),
            state: Some("live".into()),
            settling_asset: None,
            quoting_asset: None,
            underlying_asset: None,
            max_leverage_notional: Some(1_000_000.0),
        }
    }

    #[test]
    fn test_dynamic_position_sizing_example() {
        let cfg = test_config();
        let bal = AccountBalanceSnapshot {
            asset_symbol: "USD".into(),
            total_wallet_balance: 20_000.0,
            available_balance: 20_000.0,
            used_margin: 0.0,
            unrealized_pnl: 0.0,
            realized_pnl: 0.0,
            account_equity: 20_000.0,
            fetched_at: Utc::now(),
        };
        let res =
            calculate_position_size(&cfg, &bal, &btc_product(), 50_000.0, 49_000.0, 0.0, 1.0)
                .unwrap();
        assert!(res.contracts >= 80 && res.contracts <= 100);
        assert!(res.required_margin <= 5_000.0);
        assert!(res.risk_amount <= 105.0);
    }

    #[test]
    fn test_insufficient_balance_rejected() {
        let cfg = test_config();
        let bal = AccountBalanceSnapshot {
            asset_symbol: "USD".into(),
            total_wallet_balance: 20.0,
            available_balance: 10.0,
            used_margin: 10.0,
            unrealized_pnl: 0.0,
            realized_pnl: 0.0,
            account_equity: 20.0,
            fetched_at: Utc::now(),
        };
        let err =
            calculate_position_size(&cfg, &bal, &btc_product(), 50_000.0, 49_000.0, 0.0, 1.0)
                .unwrap_err();
        assert!(matches!(err, SizingError::InsufficientUsableCapital { .. }));
    }

    #[test]
    fn test_never_compounds_unrealized_profits_by_default() {
        let cfg = test_config();
        let mut bal = AccountBalanceSnapshot {
            asset_symbol: "USD".into(),
            total_wallet_balance: 20_000.0,
            available_balance: 20_000.0,
            used_margin: 0.0,
            unrealized_pnl: 10_000.0,
            realized_pnl: 0.0,
            account_equity: 30_000.0,
            fetched_at: Utc::now(),
        };
        let with_unrealized =
            calculate_position_size(&cfg, &bal, &btc_product(), 50_000.0, 49_000.0, 0.0, 1.0)
                .unwrap();
        bal.unrealized_pnl = 0.0;
        bal.account_equity = 20_000.0;
        let without_unrealized =
            calculate_position_size(&cfg, &bal, &btc_product(), 50_000.0, 49_000.0, 0.0, 1.0)
                .unwrap();
        assert_eq!(with_unrealized.contracts, without_unrealized.contracts);
    }

    #[test]
    fn test_auto_compound_profits_scales_next_trade_size_on_growth() {
        let mut map = HashMap::new();
        map.insert("DELTA_API_KEY", "k");
        map.insert("DELTA_API_SECRET", "s");
        map.insert("ALGO_MODE", "auto_select");
        map.insert("AUTO_COMPOUND_PROFITS", "true");
        let cfg_compound = AppConfig::from_lookup(|k| map.get(k).map(|v| v.to_string())).unwrap();

        let xrp = ProductSpec {
            id: 1,
            symbol: "XRPUSD".into(),
            description: None,
            contract_type: "perpetual_futures".into(),
            contract_value: Some(1.0),
            tick_size: Some(0.0001),
            maker_commission_rate: Some(0.0002),
            taker_commission_rate: Some(0.0005),
            initial_margin: Some(0.05),
            maintenance_margin: Some(0.025),
            default_leverage: Some(10.0),
            state: Some("live".into()),
            settling_asset: None,
            quoting_asset: None,
            underlying_asset: None,
            max_leverage_notional: Some(100_000.0),
        };

        let make_bal = |amt: f64| AccountBalanceSnapshot {
            asset_symbol: "USD".into(),
            total_wallet_balance: amt,
            available_balance: amt,
            used_margin: 0.0,
            unrealized_pnl: 0.0,
            realized_pnl: 0.0,
            account_equity: amt,
            fetched_at: Utc::now(),
        };

        let at_50 = calculate_position_size_with_baseline(
            &cfg_compound,
            &make_bal(50.0),
            &xrp,
            0.80,
            0.77,
            0.0,
            1.0,
            Some(50.0),
        )
        .unwrap();
        let at_100 = calculate_position_size_with_baseline(
            &cfg_compound,
            &make_bal(100.0),
            &xrp,
            0.80,
            0.77,
            0.0,
            1.0,
            Some(50.0),
        )
        .unwrap();
        assert!(at_100.contracts > at_50.contracts);

        let at_1000 = calculate_position_size_with_baseline(
            &cfg_compound,
            &make_bal(1000.0),
            &xrp,
            0.80,
            0.77,
            0.0,
            1.0,
            Some(1000.0),
        )
        .unwrap();
        let at_1500 = calculate_position_size_with_baseline(
            &cfg_compound,
            &make_bal(1500.0),
            &xrp,
            0.80,
            0.77,
            0.0,
            1.0,
            Some(1000.0),
        )
        .unwrap();
        assert!(at_1500.contracts > at_1000.contracts);

        map.insert("AUTO_COMPOUND_PROFITS", "false");
        let cfg_no_compound = AppConfig::from_lookup(|k| map.get(k).map(|v| v.to_string())).unwrap();
        let capped = calculate_position_size_with_baseline(
            &cfg_no_compound,
            &make_bal(1500.0),
            &xrp,
            0.80,
            0.77,
            0.0,
            1.0,
            Some(1000.0),
        )
        .unwrap();
        assert_eq!(capped.contracts, at_1000.contracts);
    }
}
