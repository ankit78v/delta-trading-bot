use crate::exchange::account::AccountBalanceSnapshot;
use crate::exchange::orders::OrderLifecycleState;
use crate::exchange::positions::{ManagedPosition, PositionSide};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;
use tracing::info;

const MIGRATION_001: &str = include_str!("../../migrations/001_initial.sql");
const MIGRATION_002: &str = include_str!("../../migrations/002_portfolio_risk.sql");
const MIGRATION_003: &str = include_str!("../../migrations/003_idempotency.sql");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyRiskState {
    pub trading_date: String,
    pub starting_equity: f64,
    pub ending_equity: f64,
    pub realized_pnl: f64,
    pub unrealized_pnl: f64,
    pub trades_count: i64,
    pub wins_count: i64,
    pub losses_count: i64,
    pub consecutive_losses: i64,
    pub daily_loss_halted: bool,
}

#[derive(Clone)]
pub struct Storage {
    pool: SqlitePool,
}

impl Storage {
    pub async fn connect_and_migrate(database_url: &str) -> anyhow::Result<Self> {
        let normalized = normalize_sqlite_url(database_url)?;
        let opts = SqliteConnectOptions::from_str(&normalized)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(opts)
            .await?;

        let storage = Self { pool };
        storage.run_migrations().await?;
        info!(url = %database_url, "SQLite database initialized and migrated");
        Ok(storage)
    }

    pub async fn run_migrations(&self) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        for script in [MIGRATION_001, MIGRATION_002, MIGRATION_003] {
            for stmt in script.split(';') {
                let trimmed = stmt.trim();
                if trimmed.is_empty() {
                    continue;
                }
                sqlx::query(trimmed).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn record_lifecycle_event(
        &self,
        event_type: &str,
        trading_mode: &str,
        details: &str,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO bot_lifecycle_events (event_type, trading_mode, details, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(event_type)
        .bind(trading_mode)
        .bind(details)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn record_system_event(
        &self,
        component: &str,
        level: &str,
        message: &str,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO system_events (component, level, message, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(component)
        .bind(level)
        .bind(message)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn record_api_error(
        &self,
        endpoint: &str,
        status_code: Option<i64>,
        error_message: &str,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO api_errors (endpoint, status_code, error_message, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(endpoint)
        .bind(status_code)
        .bind(error_message)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn record_risk_event(
        &self,
        event_type: &str,
        severity: &str,
        symbol: Option<&str>,
        message: &str,
        metadata_json: Option<&str>,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO risk_events (event_type, severity, symbol, message, metadata_json, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(event_type)
        .bind(severity)
        .bind(symbol)
        .bind(message)
        .bind(metadata_json)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn record_balance_snapshot(
        &self,
        mode: &str,
        snap: &AccountBalanceSnapshot,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO balance_snapshots (mode, asset_symbol, total_wallet_balance, available_balance, used_margin, unrealized_pnl, realized_pnl, account_equity, recorded_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(mode)
        .bind(&snap.asset_symbol)
        .bind(snap.total_wallet_balance)
        .bind(snap.available_balance)
        .bind(snap.used_margin)
        .bind(snap.unrealized_pnl)
        .bind(snap.realized_pnl)
        .bind(snap.account_equity)
        .bind(snap.fetched_at.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn record_signal(
        &self,
        signal_id: &str,
        symbol: &str,
        timeframe: &str,
        candle_timestamp: i64,
        action: &str,
        confidence: f64,
        entry_price: f64,
        stop_loss: f64,
        take_profit: f64,
        risk_reward_ratio: f64,
        confirmations_met: i32,
        reason: &str,
        approved_by_risk: bool,
        rejection_reason: Option<&str>,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT OR REPLACE INTO strategy_signals (signal_id, symbol, timeframe, candle_timestamp, action, confidence, entry_price, stop_loss, take_profit, risk_reward_ratio, confirmations_met, reason, approved_by_risk, rejection_reason, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(signal_id)
        .bind(symbol)
        .bind(timeframe)
        .bind(candle_timestamp)
        .bind(action)
        .bind(confidence)
        .bind(entry_price)
        .bind(stop_loss)
        .bind(take_profit)
        .bind(risk_reward_ratio)
        .bind(confirmations_met)
        .bind(reason)
        .bind(if approved_by_risk { 1i64 } else { 0i64 })
        .bind(rejection_reason)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_order(
        &self,
        client_order_id: &str,
        exchange_order_id: Option<i64>,
        trade_id: Option<&str>,
        mode: &str,
        symbol: &str,
        product_id: i64,
        side: &str,
        order_type: &str,
        stop_order_type: Option<&str>,
        reduce_only: bool,
        requested_size: i64,
        filled_size: i64,
        limit_price: Option<f64>,
        stop_price: Option<f64>,
        average_fill_price: Option<f64>,
        paid_commission: f64,
        state: OrderLifecycleState,
        error_message: Option<&str>,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO orders (client_order_id, exchange_order_id, trade_id, mode, symbol, product_id, side, order_type, stop_order_type, reduce_only, requested_size, filled_size, limit_price, stop_price, average_fill_price, paid_commission, state, error_message, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(client_order_id) DO UPDATE SET
               exchange_order_id = COALESCE(excluded.exchange_order_id, orders.exchange_order_id),
               filled_size = excluded.filled_size,
               stop_price = COALESCE(excluded.stop_price, orders.stop_price),
               average_fill_price = COALESCE(excluded.average_fill_price, orders.average_fill_price),
               paid_commission = excluded.paid_commission,
               state = excluded.state,
               error_message = excluded.error_message,
               updated_at = excluded.updated_at",
        )
        .bind(client_order_id)
        .bind(exchange_order_id)
        .bind(trade_id)
        .bind(mode)
        .bind(symbol)
        .bind(product_id)
        .bind(side)
        .bind(order_type)
        .bind(stop_order_type)
        .bind(if reduce_only { 1i64 } else { 0i64 })
        .bind(requested_size)
        .bind(filled_size)
        .bind(limit_price)
        .bind(stop_price)
        .bind(average_fill_price)
        .bind(paid_commission)
        .bind(state.as_str())
        .bind(error_message)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn insert_open_trade(
        &self,
        mode: &str,
        pos: &ManagedPosition,
        signal_id: Option<&str>,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO trades (trade_id, mode, symbol, product_id, side, quantity, entry_price, stop_loss, take_profit, atr_at_entry, used_margin, entry_fee, status, sl_order_id, tp_order_id, signal_id, opened_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'OPEN', ?, ?, ?, ?)",
        )
        .bind(&pos.trade_id)
        .bind(mode)
        .bind(&pos.symbol)
        .bind(pos.product_id)
        .bind(pos.side.as_str())
        .bind(pos.size)
        .bind(pos.entry_price)
        .bind(pos.current_stop_loss)
        .bind(pos.take_profit)
        .bind(pos.atr_at_entry)
        .bind(pos.used_margin)
        .bind(pos.entry_fee)
        .bind(pos.sl_order_id)
        .bind(pos.tp_order_id)
        .bind(signal_id)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn update_trade_protection(
        &self,
        trade_id: &str,
        stop_loss: f64,
        sl_order_id: Option<i64>,
        tp_order_id: Option<i64>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE trades SET stop_loss = ?, sl_order_id = COALESCE(?, sl_order_id), tp_order_id = COALESCE(?, tp_order_id) WHERE trade_id = ?",
        )
        .bind(stop_loss)
        .bind(sl_order_id)
        .bind(tp_order_id)
        .bind(trade_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn close_trade(
        &self,
        trade_id: &str,
        exit_price: f64,
        exit_fee: f64,
        realized_pnl: f64,
        exit_reason: &str,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE trades SET exit_price = ?, exit_fee = ?, realized_pnl = ?, status = 'CLOSED', exit_reason = ?, closed_at = ? WHERE trade_id = ?",
        )
        .bind(exit_price)
        .bind(exit_fee)
        .bind(realized_pnl)
        .bind(exit_reason)
        .bind(&now)
        .bind(trade_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn load_open_trades(&self, mode: &str) -> anyhow::Result<Vec<ManagedPosition>> {
        let rows = sqlx::query(
            "SELECT trade_id, product_id, symbol, side, quantity, entry_price, stop_loss, take_profit, atr_at_entry, used_margin, entry_fee, sl_order_id, tp_order_id
             FROM trades WHERE status = 'OPEN' AND mode = ?",
        )
        .bind(mode)
        .fetch_all(&self.pool)
        .await?;

        let mut positions = Vec::with_capacity(rows.len());
        for row in rows {
            let side_str: String = row.get("side");
            let side = if side_str == "short" {
                PositionSide::Short
            } else {
                PositionSide::Long
            };
            let entry_price: f64 = row.get("entry_price");
            let sl: f64 = row.get("stop_loss");
            let risk_dist = (entry_price - sl).abs().max(entry_price * 0.001);
            positions.push(ManagedPosition {
                trade_id: row.get("trade_id"),
                product_id: row.get("product_id"),
                symbol: row.get("symbol"),
                side,
                size: row.get("quantity"),
                contract_value: 1.0,
                entry_price,
                initial_stop_loss: sl,
                current_stop_loss: sl,
                take_profit: row.get("take_profit"),
                atr_at_entry: row.get("atr_at_entry"),
                risk_distance: risk_dist,
                highest_price_seen: entry_price,
                lowest_price_seen: entry_price,
                break_even_moved: false,
                sl_order_id: row.get("sl_order_id"),
                tp_order_id: row.get("tp_order_id"),
                used_margin: row.get("used_margin"),
                entry_fee: row.get("entry_fee"),
                unrealized_pnl: 0.0,
            });
        }
        Ok(positions)
    }

    pub async fn record_position_snapshot(
        &self,
        pos: &ManagedPosition,
        mark_price: f64,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO position_snapshots (trade_id, symbol, side, quantity, entry_price, mark_price, current_stop_loss, take_profit, unrealized_pnl, recorded_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&pos.trade_id)
        .bind(&pos.symbol)
        .bind(pos.side.as_str())
        .bind(pos.size)
        .bind(pos.entry_price)
        .bind(mark_price)
        .bind(pos.current_stop_loss)
        .bind(pos.take_profit)
        .bind(pos.unrealized_pnl)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_or_init_daily_risk_state(
        &self,
        trading_date: &str,
        current_equity: f64,
    ) -> anyhow::Result<DailyRiskState> {
        let existing = sqlx::query(
            "SELECT trading_date, starting_equity, ending_equity, realized_pnl, unrealized_pnl, trades_count, wins_count, losses_count, consecutive_losses, daily_loss_halted
             FROM daily_pnl WHERE trading_date = ?",
        )
        .bind(trading_date)
        .fetch_optional(&self.pool)
        .await?;

        if let Some(row) = existing {
            return Ok(DailyRiskState {
                trading_date: row.get("trading_date"),
                starting_equity: row.get("starting_equity"),
                ending_equity: row.get("ending_equity"),
                realized_pnl: row.get("realized_pnl"),
                unrealized_pnl: row.get("unrealized_pnl"),
                trades_count: row.get("trades_count"),
                wins_count: row.get("wins_count"),
                losses_count: row.get("losses_count"),
                consecutive_losses: row.get("consecutive_losses"),
                daily_loss_halted: row.get::<i64, _>("daily_loss_halted") != 0,
            });
        }

        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO daily_pnl (trading_date, starting_equity, ending_equity, realized_pnl, unrealized_pnl, trades_count, wins_count, losses_count, consecutive_losses, daily_loss_halted, updated_at)
             VALUES (?, ?, ?, 0.0, 0.0, 0, 0, 0, 0, 0, ?)",
        )
        .bind(trading_date)
        .bind(current_equity)
        .bind(current_equity)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        Ok(DailyRiskState {
            trading_date: trading_date.to_string(),
            starting_equity: current_equity,
            ending_equity: current_equity,
            realized_pnl: 0.0,
            unrealized_pnl: 0.0,
            trades_count: 0,
            wins_count: 0,
            losses_count: 0,
            consecutive_losses: 0,
            daily_loss_halted: false,
        })
    }

    pub async fn save_daily_risk_state(&self, state: &DailyRiskState) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE daily_pnl SET ending_equity = ?, realized_pnl = ?, unrealized_pnl = ?, trades_count = ?, wins_count = ?, losses_count = ?, consecutive_losses = ?, daily_loss_halted = ?, updated_at = ? WHERE trading_date = ?",
        )
        .bind(state.ending_equity)
        .bind(state.realized_pnl)
        .bind(state.unrealized_pnl)
        .bind(state.trades_count)
        .bind(state.wins_count)
        .bind(state.losses_count)
        .bind(state.consecutive_losses)
        .bind(if state.daily_loss_halted { 1i64 } else { 0i64 })
        .bind(&now)
        .bind(&state.trading_date)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_kill_switch(&self, active: bool, reason: Option<&str>) -> anyhow::Result<()> {
        let now = if active {
            Some(Utc::now().to_rfc3339())
        } else {
            None
        };
        sqlx::query(
            "UPDATE kill_switch_state SET active = ?, reason = ?, activated_at = ? WHERE id = 1",
        )
        .bind(if active { 1i64 } else { 0i64 })
        .bind(reason)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn is_kill_switch_active(&self) -> anyhow::Result<(bool, Option<String>)> {
        let row = sqlx::query("SELECT active, reason FROM kill_switch_state WHERE id = 1")
            .fetch_one(&self.pool)
            .await?;
        Ok((row.get::<i64, _>("active") != 0, row.get("reason")))
    }

    pub async fn load_portfolio_risk_state(&self) -> anyhow::Result<(f64, i64)> {
        let row = sqlx::query("SELECT peak_equity, last_loss_epoch FROM portfolio_risk_state WHERE id = 1")
            .fetch_one(&self.pool)
            .await?;
        Ok((row.get("peak_equity"), row.get("last_loss_epoch")))
    }

    pub async fn save_portfolio_risk_state(
        &self,
        peak_equity: f64,
        last_loss_epoch: i64,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE portfolio_risk_state SET peak_equity = ?, last_loss_epoch = ?, updated_at = ? WHERE id = 1",
        )
        .bind(peak_equity)
        .bind(last_loss_epoch)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Atomically claims a persistent idempotency key for `(symbol, timeframe, candle_timestamp, side)`.
    /// Returns `Ok(true)` if newly claimed, `Ok(false)` if already processed previously.
    pub async fn try_claim_idempotency_key(
        &self,
        idempotency_key: &str,
        symbol: &str,
        timeframe: &str,
        candle_timestamp: i64,
        side: &str,
    ) -> anyhow::Result<bool> {
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "INSERT OR IGNORE INTO signal_idempotency (idempotency_key, symbol, timeframe, candle_timestamp, side, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(idempotency_key)
        .bind(symbol)
        .bind(timeframe)
        .bind(candle_timestamp)
        .bind(side)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    pub async fn mark_exchange_order_terminal(
        &self,
        exchange_order_id: i64,
        state: OrderLifecycleState,
        filled_size: i64,
        average_fill_price: Option<f64>,
        paid_commission: f64,
    ) -> anyhow::Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE orders SET state = ?, filled_size = ?, average_fill_price = COALESCE(?, average_fill_price), paid_commission = ?, updated_at = ?
             WHERE exchange_order_id = ?",
        )
        .bind(state.as_str())
        .bind(filled_size)
        .bind(average_fill_price)
        .bind(paid_commission)
        .bind(&now)
        .bind(exchange_order_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

fn normalize_sqlite_url(url: &str) -> anyhow::Result<String> {
    if url == "sqlite::memory:" {
        return Ok(url.to_string());
    }
    let raw_path = url.strip_prefix("sqlite://").unwrap_or(url);
    let p = Path::new(raw_path);
    if let Some(parent) = p.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    Ok(format!("sqlite://{raw_path}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_sqlite_migrations_and_trade_roundtrip() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test_trading.db");
        let url = format!("sqlite://{}", db_path.display());

        let storage = Storage::connect_and_migrate(&url).await.unwrap();
        storage
            .record_lifecycle_event("STARTUP", "PAPER", "test start")
            .await
            .unwrap();

        let pos = ManagedPosition {
            trade_id: "trade-1".into(),
            product_id: 27,
            symbol: "BTCUSD".into(),
            side: PositionSide::Long,
            size: 5,
            contract_value: 0.001,
            entry_price: 65000.0,
            initial_stop_loss: 64000.0,
            current_stop_loss: 64000.0,
            take_profit: 67000.0,
            atr_at_entry: 500.0,
            risk_distance: 1000.0,
            highest_price_seen: 65000.0,
            lowest_price_seen: 65000.0,
            break_even_moved: false,
            sl_order_id: Some(1001),
            tp_order_id: Some(1002),
            used_margin: 325.0,
            entry_fee: 0.25,
            unrealized_pnl: 0.0,
        };
        storage.insert_open_trade("PAPER", &pos, Some("sig-1")).await.unwrap();

        let loaded = storage.load_open_trades("PAPER").await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].symbol, "BTCUSD");
        assert_eq!(loaded[0].size, 5);

        storage
            .close_trade("trade-1", 67000.0, 0.25, 9.5, "TAKE_PROFIT")
            .await
            .unwrap();
        let after = storage.load_open_trades("PAPER").await.unwrap();
        assert!(after.is_empty());

        assert!(storage
            .try_claim_idempotency_key("BTCUSD:5m:1700000000:long", "BTCUSD", "5m", 1700000000, "long")
            .await
            .unwrap());
        assert!(!storage
            .try_claim_idempotency_key("BTCUSD:5m:1700000000:long", "BTCUSD", "5m", 1700000000, "long")
            .await
            .unwrap());
    }
}
