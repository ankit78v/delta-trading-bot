use crate::exchange::rest::{DeltaRestClient, ExchangeError, ExchangePosition, WalletBalanceItem};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{error, info, warn};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountBalanceSnapshot {
    pub asset_symbol: String,
    pub total_wallet_balance: f64,
    pub available_balance: f64,
    pub used_margin: f64,
    pub unrealized_pnl: f64,
    pub realized_pnl: f64,
    pub account_equity: f64,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct AccountState {
    pub primary_asset: String,
    pub balances_by_asset: HashMap<String, AccountBalanceSnapshot>,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    pub stale_threshold_secs: i64,
}

impl AccountState {
    pub fn new(primary_asset: impl Into<String>, stale_threshold_secs: i64) -> Self {
        Self {
            primary_asset: primary_asset.into(),
            balances_by_asset: HashMap::new(),
            last_sync_at: None,
            consecutive_failures: 0,
            last_error: None,
            stale_threshold_secs,
        }
    }

    pub fn primary_snapshot(&self) -> Option<&AccountBalanceSnapshot> {
        self.balances_by_asset
            .get(&self.primary_asset)
            .or_else(|| self.balances_by_asset.values().next())
    }

    pub fn snapshot_for_asset(&self, asset: &str) -> Option<&AccountBalanceSnapshot> {
        self.balances_by_asset
            .get(asset)
            .or_else(|| self.primary_snapshot())
    }

    pub fn is_fresh(&self, now: DateTime<Utc>) -> bool {
        if self.consecutive_failures > 0 {
            return false;
        }
        match self.last_sync_at {
            Some(ts) => (now - ts).num_seconds() <= self.stale_threshold_secs,
            None => false,
        }
    }
}

#[derive(Clone)]
pub struct AccountManager {
    rest: DeltaRestClient,
    state: Arc<RwLock<AccountState>>,
}

impl AccountManager {
    pub fn new(
        rest: DeltaRestClient,
        primary_asset: impl Into<String>,
        stale_threshold_secs: i64,
    ) -> Self {
        Self {
            rest,
            state: Arc::new(RwLock::new(AccountState::new(
                primary_asset,
                stale_threshold_secs,
            ))),
        }
    }

    pub fn shared_state(&self) -> Arc<RwLock<AccountState>> {
        Arc::clone(&self.state)
    }

    /// Synchronizes wallet balances and margined positions from Delta Exchange.
    /// Returns the primary asset snapshot on success.
    pub async fn sync_once(&self) -> Result<AccountBalanceSnapshot, ExchangeError> {
        let balances_res = self.rest.get_wallet_balances().await;
        let positions_res = self.rest.get_margined_positions().await;

        match (balances_res, positions_res) {
            (Ok(wallet_items), Ok(positions)) => {
                let snapshots = build_snapshots(&wallet_items, &positions);
                let mut guard = self.state.write().await;
                let now = Utc::now();

                guard.balances_by_asset.clear();
                for snap in snapshots {
                    guard
                        .balances_by_asset
                        .insert(snap.asset_symbol.clone(), snap);
                }

                // Prefer USD/USDT/INR or first non-zero balance as primary if default not present
                if !guard.balances_by_asset.contains_key(&guard.primary_asset) {
                    if let Some(best) = select_primary_asset(&guard.balances_by_asset) {
                        guard.primary_asset = best;
                    }
                }

                guard.last_sync_at = Some(now);
                guard.consecutive_failures = 0;
                guard.last_error = None;

                let primary = guard.primary_snapshot().cloned().ok_or_else(|| {
                    ExchangeError::ParseError(
                        "Delta Exchange returned empty wallet balances".into(),
                    )
                })?;

                info!(
                    asset = %primary.asset_symbol,
                    wallet_balance = primary.total_wallet_balance,
                    available_balance = primary.available_balance,
                    used_margin = primary.used_margin,
                    unrealized_pnl = primary.unrealized_pnl,
                    account_equity = primary.account_equity,
                    "[INFO] Account Balance Synchronized"
                );
                Ok(primary)
            }
            (Err(err), _) | (_, Err(err)) => {
                let mut guard = self.state.write().await;
                guard.consecutive_failures = guard.consecutive_failures.saturating_add(1);
                guard.last_error = Some(err.to_string());
                error!(
                    failures = guard.consecutive_failures,
                    error = %err,
                    "Balance synchronization failed; marking balance state stale"
                );
                Err(err)
            }
        }
    }

    /// Ensures the account state is fresh and eligible for opening new trades.
    pub async fn require_fresh_balance(
        &self,
        asset: &str,
    ) -> Result<AccountBalanceSnapshot, String> {
        let guard = self.state.read().await;
        let now = Utc::now();
        if !guard.is_fresh(now) {
            return Err(format!(
                "balance state is stale or failing (failures={}, last_error={:?})",
                guard.consecutive_failures, guard.last_error
            ));
        }
        guard
            .snapshot_for_asset(asset)
            .cloned()
            .ok_or_else(|| format!("no balance snapshot available for asset {asset}"))
    }

    /// Updates local paper-mode simulated balance while preserving exchange connectivity checks.
    pub async fn apply_paper_adjustment(
        &self,
        asset: &str,
        realized_delta: f64,
        unrealized_pnl: f64,
        used_margin: f64,
    ) {
        let mut guard = self.state.write().await;
        let key = if guard.balances_by_asset.contains_key(asset) {
            Some(asset.to_string())
        } else {
            guard.balances_by_asset.keys().next().cloned()
        };
        if let Some(k) = key {
            if let Some(snap) = guard.balances_by_asset.get_mut(&k) {
                snap.total_wallet_balance = (snap.total_wallet_balance + realized_delta).max(0.0);
                snap.realized_pnl += realized_delta;
                snap.unrealized_pnl = unrealized_pnl;
                snap.used_margin = used_margin.max(0.0);
                snap.available_balance = (snap.total_wallet_balance - snap.used_margin).max(0.0);
                snap.account_equity = snap.total_wallet_balance + snap.unrealized_pnl;
                snap.fetched_at = Utc::now();
            }
        }
        guard.last_sync_at = Some(Utc::now());
        guard.consecutive_failures = 0;
    }

    pub async fn seed_for_backtest_or_test(&self, snapshot: AccountBalanceSnapshot) {
        let mut guard = self.state.write().await;
        guard.primary_asset = snapshot.asset_symbol.clone();
        guard
            .balances_by_asset
            .insert(snapshot.asset_symbol.clone(), snapshot);
        guard.last_sync_at = Some(Utc::now());
        guard.consecutive_failures = 0;
        guard.last_error = None;
    }
}

pub fn build_snapshots(
    wallet_items: &[WalletBalanceItem],
    positions: &[ExchangePosition],
) -> Vec<AccountBalanceSnapshot> {
    let now = Utc::now();
    let total_unrealized: f64 = positions
        .iter()
        .map(|p| p.unrealized_pnl.unwrap_or(0.0))
        .sum();
    let total_realized: f64 = positions
        .iter()
        .map(|p| p.realized_pnl.unwrap_or(0.0))
        .sum();

    if wallet_items.is_empty() {
        warn!("Wallet balances response contained 0 asset entries");
        return Vec::new();
    }

    wallet_items
        .iter()
        .map(|w| {
            let symbol = w
                .asset_symbol
                .clone()
                .unwrap_or_else(|| "USD".to_string());
            let used_margin = w
                .blocked_margin
                .unwrap_or_else(|| (w.order_margin + w.position_margin).max(0.0));
            let unrealized = w.unrealized_pnl.unwrap_or(total_unrealized);
            let realized = w.realized_pnl.unwrap_or(total_realized);
            let equity = w.balance + unrealized;

            AccountBalanceSnapshot {
                asset_symbol: symbol,
                total_wallet_balance: w.balance,
                available_balance: w.available_balance,
                used_margin,
                unrealized_pnl: unrealized,
                realized_pnl: realized,
                account_equity: equity,
                fetched_at: now,
            }
        })
        .collect()
}

fn select_primary_asset(map: &HashMap<String, AccountBalanceSnapshot>) -> Option<String> {
    for preferred in ["USD", "USDT", "INR", "USDC"] {
        if map.contains_key(preferred) {
            return Some(preferred.to_string());
        }
    }
    map.values()
        .max_by(|a, b| {
            a.total_wallet_balance
                .partial_cmp(&b.total_wallet_balance)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|s| s.asset_symbol.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_snapshots_computes_all_six_fields() {
        let wallets = vec![WalletBalanceItem {
            asset_id: Some(1),
            asset_symbol: Some("USD".into()),
            balance: 20_000.0,
            available_balance: 15_000.0,
            order_margin: 1_000.0,
            position_margin: 4_000.0,
            blocked_margin: Some(5_000.0),
            unrealized_pnl: None,
            realized_pnl: None,
            portfolio_margin: None,
        }];
        let positions = vec![ExchangePosition {
            user_id: Some(1),
            product_id: 27,
            product_symbol: Some("BTCUSD".into()),
            size: 10.0,
            entry_price: Some(65000.0),
            margin: Some(4000.0),
            liquidation_price: Some(60000.0),
            unrealized_pnl: Some(250.0),
            realized_pnl: Some(120.0),
            realized_funding: Some(0.0),
        }];

        let snaps = build_snapshots(&wallets, &positions);
        assert_eq!(snaps.len(), 1);
        let s = &snaps[0];
        assert_eq!(s.total_wallet_balance, 20_000.0);
        assert_eq!(s.available_balance, 15_000.0);
        assert_eq!(s.used_margin, 5_000.0);
        assert_eq!(s.unrealized_pnl, 250.0);
        assert_eq!(s.realized_pnl, 120.0);
        assert_eq!(s.account_equity, 20_250.0);
    }
}
