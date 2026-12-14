use crate::config::{AppConfig, TradingMode};
use crate::exchange::account::AccountBalanceSnapshot;
use crate::exchange::positions::{ManagedPosition, PositionSide};
use crate::exchange::rest::ProductSpec;
use crate::risk::kill_switch::KillSwitch;
use crate::risk::position_sizing::{calculate_position_size_with_baseline, PositionSizeResult};
use crate::storage::{DailyRiskState, Storage};
use chrono::Utc;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{info, warn};

#[derive(Debug, Clone)]
pub struct SignalCandidate {
    pub signal_id: String,
    pub symbol: String,
    pub side: PositionSide,
    pub entry_price: f64,
    pub stop_loss: f64,
    pub take_profit: f64,
    pub risk_reward_ratio: f64,
    pub atr: f64,
    pub size_multiplier: f64,
    pub net_risk_reward_ratio: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct RiskApproval {
    pub size_result: PositionSizeResult,
}

#[derive(Debug, Clone)]
pub enum RiskRejection {
    KillSwitchActive(String),
    DailyLossLimitReached { loss_pct: f64, limit_pct: f64 },
    MaxDrawdownReached { drawdown_pct: f64, limit_pct: f64 },
    ConsecutiveLossLockout { losses: u32, max: u32 },
    PostLossCooldownActive { remaining_secs: i64 },
    PortfolioRiskLimitReached { current_pct: f64, max_pct: f64 },
    StaleBalanceData(String),
    StaleMarketData { age_secs: i64, max_secs: u64 },
    ExchangeUnhealthy(String),
    DuplicatePosition { symbol: String },
    MaxOpenPositionsReached { current: usize, max: usize },
    CorrelationLimitReached { side: String, current: usize, max: usize },
    ShortUnsupported { symbol: String },
    InsufficientRiskReward { rr: f64, min_rr: f64 },
    PositionSizingFailed(String),
}

impl std::fmt::Display for RiskRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::KillSwitchActive(r) => write!(f, "kill switch active: {r}"),
            Self::DailyLossLimitReached { loss_pct, limit_pct } => {
                write!(f, "daily loss limit reached ({loss_pct:.2}% >= {limit_pct:.2}%)")
            }
            Self::MaxDrawdownReached { drawdown_pct, limit_pct } => {
                write!(f, "max drawdown reached ({drawdown_pct:.2}% >= {limit_pct:.2}%)")
            }
            Self::ConsecutiveLossLockout { losses, max } => {
                write!(f, "consecutive loss lockout ({losses}/{max})")
            }
            Self::PostLossCooldownActive { remaining_secs } => {
                write!(f, "post-loss cooldown active ({remaining_secs}s remaining)")
            }
            Self::PortfolioRiskLimitReached { current_pct, max_pct } => {
                write!(f, "portfolio risk limit reached ({current_pct:.2}% >= {max_pct:.2}%)")
            }
            Self::StaleBalanceData(msg) => write!(f, "stale balance data: {msg}"),
            Self::StaleMarketData { age_secs, max_secs } => {
                write!(f, "stale market data ({age_secs}s > {max_secs}s)")
            }
            Self::ExchangeUnhealthy(msg) => write!(f, "exchange unhealthy: {msg}"),
            Self::DuplicatePosition { symbol } => {
                write!(f, "duplicate position blocked for {symbol}")
            }
            Self::MaxOpenPositionsReached { current, max } => {
                write!(f, "max open positions reached ({current}/{max})")
            }
            Self::CorrelationLimitReached { side, current, max } => {
                write!(f, "correlation limit reached for {side} exposure ({current}/{max})")
            }
            Self::ShortUnsupported { symbol } => {
                write!(f, "short selling not supported for spot instrument {symbol}")
            }
            Self::InsufficientRiskReward { rr, min_rr } => {
                write!(f, "net risk/reward {rr:.2} below minimum {min_rr:.2}")
            }
            Self::PositionSizingFailed(e) => write!(f, "position sizing failed: {e}"),
        }
    }
}

pub struct RiskManager {
    cfg: AppConfig,
    storage: Storage,
    kill_switch: KillSwitch,
    daily_state: Arc<RwLock<DailyRiskState>>,
    peak_equity: Arc<RwLock<f64>>,
    compounding_baseline: Arc<RwLock<f64>>,
    last_loss_epoch: Arc<RwLock<i64>>,
    exchange_outage: Arc<RwLock<Option<String>>>,
}

impl RiskManager {
    pub async fn initialize(
        cfg: AppConfig,
        storage: Storage,
        kill_switch: KillSwitch,
        initial_equity: f64,
    ) -> anyhow::Result<Self> {
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let mut daily = storage
            .get_or_init_daily_risk_state(&today, initial_equity.max(0.0))
            .await?;
        if Self::maybe_apply_deposit_rebaseline(&mut daily, initial_equity.max(0.0), cfg.max_daily_loss_pct).is_some() {
            let _ = storage.save_daily_risk_state(&daily).await;
        }

        let (persisted_peak, persisted_last_loss) = storage
            .load_portfolio_risk_state()
            .await
            .unwrap_or((initial_equity.max(0.0), 0));
        let effective_peak = persisted_peak.max(initial_equity.max(0.0));
        let _ = storage
            .save_portfolio_risk_state(effective_peak, persisted_last_loss)
            .await;

        kill_switch.sync_from_storage_and_file(&storage).await?;

        info!("[INFO] Risk Manager Initialized");
        Ok(Self {
            cfg,
            storage,
            kill_switch,
            daily_state: Arc::new(RwLock::new(daily)),
            peak_equity: Arc::new(RwLock::new(effective_peak)),
            compounding_baseline: Arc::new(RwLock::new(initial_equity.max(0.0))),
            last_loss_epoch: Arc::new(RwLock::new(persisted_last_loss)),
            exchange_outage: Arc::new(RwLock::new(None)),
        })
    }

    pub fn kill_switch(&self) -> &KillSwitch {
        &self.kill_switch
    }

    pub async fn set_exchange_outage(&self, outage: Option<String>) {
        *self.exchange_outage.write().await = outage;
    }

    fn maybe_apply_deposit_rebaseline(
        daily: &mut DailyRiskState,
        current_equity: f64,
        max_daily_loss_pct: f64,
    ) -> Option<f64> {
        if daily.ending_equity > 0.0
            && current_equity > daily.ending_equity * 1.15
            && current_equity > daily.starting_equity * 1.15
        {
            let deposit_delta = current_equity - daily.ending_equity;
            daily.starting_equity += deposit_delta;
            daily.ending_equity = current_equity;
            if daily.daily_loss_halted && daily.starting_equity > 0.0 {
                let loss_pct = ((-daily.realized_pnl) / daily.starting_equity) * 100.0;
                if loss_pct < max_daily_loss_pct {
                    daily.daily_loss_halted = false;
                }
            }
            info!(
                deposit_delta,
                new_starting_equity = daily.starting_equity,
                "Detected external deposit; re-baselined daily starting equity"
            );
            return Some(deposit_delta);
        }
        None
    }

    pub async fn refresh_day_and_equity(&self, current_equity: f64) -> anyhow::Result<()> {
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let mut deposit_delta = None;
        let mut guard = self.daily_state.write().await;
        if guard.trading_date != today {
            let new_day = self
                .storage
                .get_or_init_daily_risk_state(&today, current_equity.max(0.0))
                .await?;
            *guard = new_day;
            info!(date = %today, starting_equity = current_equity, "Rolled over daily risk tracking");
        } else if let Some(delta) = Self::maybe_apply_deposit_rebaseline(
            &mut guard,
            current_equity,
            self.cfg.max_daily_loss_pct,
        ) {
            deposit_delta = Some(delta);
            let _ = self.storage.save_daily_risk_state(&guard).await;
        } else {
            guard.ending_equity = current_equity;
        }
        drop(guard);

        if let Some(delta) = deposit_delta {
            let mut base = self.compounding_baseline.write().await;
            *base += delta;
        } else {
            let mut base = self.compounding_baseline.write().await;
            if *base <= 0.0 && current_equity > 0.0 {
                *base = current_equity;
            }
        }

        let mut peak = self.peak_equity.write().await;
        if current_equity > *peak {
            *peak = current_equity;
            let last_loss = *self.last_loss_epoch.read().await;
            let _ = self
                .storage
                .save_portfolio_risk_state(*peak, last_loss)
                .await;
        }
        Ok(())
    }

    pub async fn record_closed_trade_pnl(
        &self,
        realized_pnl: f64,
        new_equity: f64,
    ) -> anyhow::Result<()> {
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let mut guard = self.daily_state.write().await;
        if guard.trading_date != today {
            *guard = self
                .storage
                .get_or_init_daily_risk_state(&today, new_equity.max(0.0))
                .await?;
        }
        guard.realized_pnl += realized_pnl;
        guard.ending_equity = new_equity;
        guard.trades_count += 1;

        if realized_pnl >= 0.0 {
            guard.wins_count += 1;
            guard.consecutive_losses = 0;
        } else {
            guard.losses_count += 1;
            guard.consecutive_losses += 1;
            let now_ts = Utc::now().timestamp();
            *self.last_loss_epoch.write().await = now_ts;
            let peak_val = *self.peak_equity.read().await;
            let _ = self
                .storage
                .save_portfolio_risk_state(peak_val, now_ts)
                .await;
        }

        if guard.starting_equity > 0.0 {
            let loss_pct = ((-guard.realized_pnl) / guard.starting_equity) * 100.0;
            if loss_pct >= self.cfg.max_daily_loss_pct {
                guard.daily_loss_halted = true;
                self.storage
                    .record_risk_event(
                        "DAILY_LOSS_LIMIT",
                        "HIGH",
                        None,
                        &format!(
                            "Daily loss limit hit ({loss_pct:.2}% >= {:.2}%); blocking new entries for {}",
                            self.cfg.max_daily_loss_pct, guard.trading_date
                        ),
                        None,
                    )
                    .await?;
            }
        }

        self.storage.save_daily_risk_state(&guard).await?;
        drop(guard);

        let mut peak_guard = self.peak_equity.write().await;
        if new_equity > *peak_guard {
            *peak_guard = new_equity;
            let last_loss = *self.last_loss_epoch.read().await;
            let _ = self
                .storage
                .save_portfolio_risk_state(*peak_guard, last_loss)
                .await;
        }
        let peak = *peak_guard;
        drop(peak_guard);
        if peak > 0.0 {
            let dd_pct = ((peak - new_equity) / peak) * 100.0;
            if dd_pct >= self.cfg.max_drawdown_pct && self.cfg.enable_emergency_kill_switch {
                self.kill_switch
                    .trigger(
                        &self.storage,
                        &format!(
                            "Account drawdown {dd_pct:.2}% breached max drawdown {:.2}%",
                            self.cfg.max_drawdown_pct
                        ),
                    )
                    .await?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn validate_signal(
        &self,
        candidate: &SignalCandidate,
        product: &ProductSpec,
        balance: Option<&AccountBalanceSnapshot>,
        balance_fresh_error: Option<&str>,
        last_market_data_age_secs: Option<i64>,
        open_positions: &HashMap<String, ManagedPosition>,
    ) -> Result<RiskApproval, RiskRejection> {
        if self.kill_switch.is_triggered() {
            return Err(RiskRejection::KillSwitchActive(
                self.kill_switch
                    .reason()
                    .unwrap_or_else(|| "manual or automatic trigger".into()),
            ));
        }

        if let Some(outage) = self.exchange_outage.read().await.as_ref() {
            return Err(RiskRejection::ExchangeUnhealthy(outage.clone()));
        }

        if self.cfg.trading_mode != TradingMode::Backtest {
            if let Some(err) = balance_fresh_error {
                return Err(RiskRejection::StaleBalanceData(err.to_string()));
            }
            if let Some(age) = last_market_data_age_secs {
                if age > self.cfg.market_data_stale_seconds as i64 {
                    return Err(RiskRejection::StaleMarketData {
                        age_secs: age,
                        max_secs: self.cfg.market_data_stale_seconds,
                    });
                }
            }
        }

        let balance = balance.ok_or_else(|| {
            RiskRejection::StaleBalanceData("missing account balance snapshot".into())
        })?;

        self.refresh_day_and_equity(balance.account_equity)
            .await
            .ok();

        let daily = self.daily_state.read().await.clone();
        if daily.daily_loss_halted {
            let loss_pct = if daily.starting_equity > 0.0 {
                ((-daily.realized_pnl) / daily.starting_equity) * 100.0
            } else {
                self.cfg.max_daily_loss_pct
            };
            return Err(RiskRejection::DailyLossLimitReached {
                loss_pct,
                limit_pct: self.cfg.max_daily_loss_pct,
            });
        }

        if daily.starting_equity > 0.0 {
            let total_daily_pnl = daily.realized_pnl + balance.unrealized_pnl;
            let loss_pct = ((-total_daily_pnl) / daily.starting_equity) * 100.0;
            if loss_pct >= self.cfg.max_daily_loss_pct {
                return Err(RiskRejection::DailyLossLimitReached {
                    loss_pct,
                    limit_pct: self.cfg.max_daily_loss_pct,
                });
            }
        }

        let peak = *self.peak_equity.read().await;
        if peak > 0.0 {
            let dd_pct = ((peak - balance.account_equity) / peak) * 100.0;
            if dd_pct >= self.cfg.max_drawdown_pct {
                return Err(RiskRejection::MaxDrawdownReached {
                    drawdown_pct: dd_pct,
                    limit_pct: self.cfg.max_drawdown_pct,
                });
            }
        }

        if (daily.consecutive_losses as u32) >= self.cfg.max_consecutive_losses {
            return Err(RiskRejection::ConsecutiveLossLockout {
                losses: daily.consecutive_losses as u32,
                max: self.cfg.max_consecutive_losses,
            });
        }

        if self.cfg.cooldown_after_loss_seconds > 0 {
            let last_loss = *self.last_loss_epoch.read().await;
            if last_loss > 0 {
                let elapsed = Utc::now().timestamp() - last_loss;
                if elapsed >= 0 && (elapsed as u64) < self.cfg.cooldown_after_loss_seconds {
                    return Err(RiskRejection::PostLossCooldownActive {
                        remaining_secs: (self.cfg.cooldown_after_loss_seconds as i64) - elapsed,
                    });
                }
            }
        }

        if candidate.side == PositionSide::Short && !product.supports_short() {
            return Err(RiskRejection::ShortUnsupported {
                symbol: candidate.symbol.clone(),
            });
        }

        if open_positions.contains_key(&candidate.symbol) {
            return Err(RiskRejection::DuplicatePosition {
                symbol: candidate.symbol.clone(),
            });
        }

        if open_positions.len() >= self.cfg.max_open_positions {
            return Err(RiskRejection::MaxOpenPositionsReached {
                current: open_positions.len(),
                max: self.cfg.max_open_positions,
            });
        }

        // Correlation check: limit simultaneous correlated majors / same-side directional exposure
        let same_side_count = open_positions
            .values()
            .filter(|p| p.side == candidate.side)
            .count();
        if same_side_count >= self.cfg.max_correlated_positions {
            return Err(RiskRejection::CorrelationLimitReached {
                side: candidate.side.as_str().to_string(),
                current: same_side_count,
                max: self.cfg.max_correlated_positions,
            });
        }

        // Extra correlation guard specifically for BTC/ETH majors in the same direction
        if is_correlated_major(&candidate.symbol) {
            let major_same_side = open_positions
                .values()
                .filter(|p| is_correlated_major(&p.symbol) && p.side == candidate.side)
                .count();
            if major_same_side >= 1 && self.cfg.max_correlated_positions <= 2 && !open_positions.is_empty() {
                // Allowed only if correlated slots permit; block if already at cap
                if major_same_side >= self.cfg.max_correlated_positions {
                    return Err(RiskRejection::CorrelationLimitReached {
                        side: format!("BTC/ETH {}", candidate.side.as_str()),
                        current: major_same_side,
                        max: self.cfg.max_correlated_positions,
                    });
                }
            }
        }

        if candidate.risk_reward_ratio < self.cfg.min_risk_reward {
            return Err(RiskRejection::InsufficientRiskReward {
                rr: candidate.risk_reward_ratio,
                min_rr: self.cfg.min_risk_reward,
            });
        }

        if let Some(net_rr) = candidate.net_risk_reward_ratio {
            let min_net_rr = self.cfg.effective_min_net_risk_reward();
            if net_rr < min_net_rr {
                return Err(RiskRejection::InsufficientRiskReward {
                    rr: net_rr,
                    min_rr: min_net_rr,
                });
            }
        }

        // Portfolio total open risk check
        if balance.total_wallet_balance > 0.0 {
            let existing_open_risk: f64 = open_positions
                .values()
                .map(|p| p.open_risk_usd())
                .sum();
            let existing_risk_pct = (existing_open_risk / balance.total_wallet_balance) * 100.0;
            if existing_risk_pct + (self.cfg.risk_per_trade_pct * candidate.size_multiplier)
                > self.cfg.max_portfolio_risk_pct
            {
                return Err(RiskRejection::PortfolioRiskLimitReached {
                    current_pct: existing_risk_pct,
                    max_pct: self.cfg.max_portfolio_risk_pct,
                });
            }
        }

        let current_used_margin: f64 = open_positions.values().map(|p| p.used_margin).sum();
        let baseline_equity = *self.compounding_baseline.read().await;
        let size_result = calculate_position_size_with_baseline(
            &self.cfg,
            balance,
            product,
            candidate.entry_price,
            candidate.stop_loss,
            current_used_margin.max(balance.used_margin),
            candidate.size_multiplier,
            Some(baseline_equity),
        )
        .map_err(|e| RiskRejection::PositionSizingFailed(e.to_string()))?;

        info!(
            symbol = %candidate.symbol,
            side = candidate.side.as_str(),
            contracts = size_result.contracts,
            margin = size_result.required_margin,
            risk = size_result.risk_amount,
            "[RISK] Position Size Calculated"
        );

        Ok(RiskApproval { size_result })
    }

    pub async fn log_rejection(&self, symbol: &str, rej: &RiskRejection) {
        warn!(symbol = %symbol, reason = %rej, "[RISK] Trade Rejected");
        let _ = self
            .storage
            .record_risk_event("SIGNAL_REJECTED", "WARN", Some(symbol), &rej.to_string(), None)
            .await;
    }
}

fn is_correlated_major(symbol: &str) -> bool {
    matches!(symbol, "BTCUSD" | "ETHUSD" | "SOLUSD")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn make_cfg(dir: &std::path::Path) -> AppConfig {
        let mut map = HashMap::new();
        map.insert("DELTA_API_KEY", "k".to_string());
        map.insert("DELTA_API_SECRET", "s".to_string());
        map.insert("MAX_DAILY_LOSS", "2.0".to_string());
        map.insert("MAX_CONSECUTIVE_LOSSES", "3".to_string());
        map.insert("MAX_OPEN_POSITIONS", "2".to_string());
        map.insert("COOLDOWN_AFTER_LOSS_SECONDS", "0".to_string());
        map.insert(
            "KILL_SWITCH_FILE",
            dir.join("KILL_SWITCH").to_string_lossy().to_string(),
        );
        map.insert(
            "DATABASE_URL",
            format!("sqlite://{}", dir.join("risk.db").display()),
        );
        AppConfig::from_lookup(|k| map.get(k).cloned()).unwrap()
    }

    fn make_product() -> ProductSpec {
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
            default_leverage: Some(5.0),
            state: Some("live".into()),
            settling_asset: None,
            quoting_asset: None,
            underlying_asset: None,
            max_leverage_notional: None,
        }
    }

    #[tokio::test]
    async fn test_daily_loss_limit_and_kill_switch() {
        let dir = tempdir().unwrap();
        let cfg = make_cfg(dir.path());
        let storage = Storage::connect_and_migrate(&cfg.database_url).await.unwrap();
        let ks = KillSwitch::new(true, cfg.kill_switch_file.clone());
        let rm = RiskManager::initialize(cfg.clone(), storage.clone(), ks.clone(), 10_000.0)
            .await
            .unwrap();

        let bal = AccountBalanceSnapshot {
            asset_symbol: "USD".into(),
            total_wallet_balance: 10_000.0,
            available_balance: 10_000.0,
            used_margin: 0.0,
            unrealized_pnl: 0.0,
            realized_pnl: 0.0,
            account_equity: 10_000.0,
            fetched_at: Utc::now(),
        };

        let cand = SignalCandidate {
            signal_id: "s1".into(),
            symbol: "BTCUSD".into(),
            side: PositionSide::Long,
            entry_price: 50_000.0,
            stop_loss: 49_000.0,
            take_profit: 52_000.0,
            risk_reward_ratio: 2.0,
            atr: 500.0,
            size_multiplier: 1.0,
            net_risk_reward_ratio: None,
        };
        let open = HashMap::new();
        assert!(rm
            .validate_signal(&cand, &make_product(), Some(&bal), None, Some(2), &open)
            .await
            .is_ok());

        rm.record_closed_trade_pnl(-250.0, 9_750.0).await.unwrap();
        let res = rm
            .validate_signal(&cand, &make_product(), Some(&bal), None, Some(2), &open)
            .await;
        assert!(matches!(res, Err(RiskRejection::DailyLossLimitReached { .. })));

        ks.trigger(&storage, "manual emergency").await.unwrap();
        let res2 = rm
            .validate_signal(&cand, &make_product(), Some(&bal), None, Some(2), &open)
            .await;
        assert!(matches!(res2, Err(RiskRejection::KillSwitchActive(_))));
    }

    #[tokio::test]
    async fn test_multi_symbol_portfolio_risk_uses_each_positions_contract_value() {
        let dir = tempdir().unwrap();
        let cfg = make_cfg(dir.path());
        let storage = Storage::connect_and_migrate(&cfg.database_url).await.unwrap();
        let ks = KillSwitch::new(true, cfg.kill_switch_file.clone());
        let rm = RiskManager::initialize(cfg.clone(), storage.clone(), ks.clone(), 100.0)
            .await
            .unwrap();

        let bal = AccountBalanceSnapshot {
            asset_symbol: "USD".into(),
            total_wallet_balance: 100.0,
            available_balance: 100.0,
            used_margin: 0.0,
            unrealized_pnl: 0.0,
            realized_pnl: 0.0,
            account_equity: 100.0,
            fetched_at: Utc::now(),
        };

        // Open MEMEUSD position with contract_value=100, risk = 0.00001 * 5 * 100 = 0.005 USD (0.005%)
        let mut open = HashMap::new();
        open.insert(
            "MEMEUSD".to_string(),
            ManagedPosition {
                trade_id: "t-meme".into(),
                product_id: 18286,
                symbol: "MEMEUSD".into(),
                side: PositionSide::Long,
                size: 5,
                contract_value: 100.0,
                entry_price: 0.00042,
                initial_stop_loss: 0.00041,
                current_stop_loss: 0.00041,
                take_profit: 0.00045,
                atr_at_entry: 0.00001,
                risk_distance: 0.00001,
                highest_price_seen: 0.00042,
                lowest_price_seen: 0.00042,
                break_even_moved: false,
                sl_order_id: None,
                tp_order_id: None,
                used_margin: 0.1,
                entry_fee: 0.0001,
                unrealized_pnl: 0.0,
            },
        );

        // Candidate on 1000SATSUSD with huge contract_value=100000: old bug would compute
        // MEMEUSD risk as 0.00001 * 5 * 100000 = 5.0 USD (5% > 3% cap) and falsely reject!
        let mut sats_prod = make_product();
        sats_prod.id = 50354;
        sats_prod.symbol = "1000SATSUSD".into();
        sats_prod.contract_value = Some(100_000.0);
        sats_prod.tick_size = Some(0.00000001);
        let cand = SignalCandidate {
            signal_id: "s-sats".into(),
            symbol: "1000SATSUSD".into(),
            side: PositionSide::Long,
            entry_price: 0.0000060,
            stop_loss: 0.0000059,
            take_profit: 0.0000063,
            risk_reward_ratio: 2.5,
            atr: 0.0000001,
            size_multiplier: 1.0,
            net_risk_reward_ratio: Some(0.95),
        };

        let res = rm
            .validate_signal(&cand, &sats_prod, Some(&bal), None, Some(2), &open)
            .await;
        assert!(res.is_ok(), "unexpected rejection: {res:?}");

        let mut low_net_cand = cand.clone();
        low_net_cand.net_risk_reward_ratio = Some(0.55);
        let rej = rm
            .validate_signal(&low_net_cand, &sats_prod, Some(&bal), None, Some(2), &open)
            .await
            .unwrap_err();
        assert!(matches!(rej, RiskRejection::InsufficientRiskReward { .. }));
    }

    #[tokio::test]
    async fn test_deposit_rebaselines_daily_starting_equity_without_false_halt() {
        let dir = tempdir().unwrap();
        let cfg = make_cfg(dir.path());
        let storage = Storage::connect_and_migrate(&cfg.database_url).await.unwrap();
        let ks = KillSwitch::new(true, cfg.kill_switch_file.clone());
        let rm = RiskManager::initialize(cfg.clone(), storage, ks, 2_000.0)
            .await
            .unwrap();

        // Simulate external deposit from $2,000 -> $25,000
        rm.refresh_day_and_equity(25_000.0).await.unwrap();
        // Record $100 loss (0.4% of $25,000; would have been 5% >= 2% halt on $2,000!)
        rm.record_closed_trade_pnl(-100.0, 24_900.0).await.unwrap();

        let bal = AccountBalanceSnapshot {
            asset_symbol: "USD".into(),
            total_wallet_balance: 24_900.0,
            available_balance: 24_900.0,
            used_margin: 0.0,
            unrealized_pnl: 0.0,
            realized_pnl: -100.0,
            account_equity: 24_900.0,
            fetched_at: Utc::now(),
        };
        let cand = SignalCandidate {
            signal_id: "s-dep".into(),
            symbol: "BTCUSD".into(),
            side: PositionSide::Long,
            entry_price: 50_000.0,
            stop_loss: 49_000.0,
            take_profit: 52_000.0,
            risk_reward_ratio: 2.0,
            atr: 500.0,
            size_multiplier: 1.0,
            net_risk_reward_ratio: None,
        };
        let res = rm
            .validate_signal(&cand, &make_product(), Some(&bal), None, Some(2), &HashMap::new())
            .await;
        assert!(res.is_ok(), "unexpected false halt after deposit: {res:?}");
    }
}
