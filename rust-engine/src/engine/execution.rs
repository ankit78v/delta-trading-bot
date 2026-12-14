use crate::config::{AppConfig, TradingMode};
use crate::exchange::account::AccountManager;
use crate::exchange::orders::{
    cancel_order_safe, close_position_market, format_price_to_tick, generate_client_order_id,
    place_protective_stop_loss, place_protective_take_profit, submit_and_verify_order,
    update_stop_order_price, OrderLifecycleState,
};
use crate::exchange::positions::{
    exchange_pos_side_and_abs_size, ManagedPosition, PositionSide, ReconciliationReport,
};
use crate::exchange::rest::{
    DeltaRestClient, ExchangeError, ExchangeOrder, PlaceOrderRequest, ProductSpec,
};
use crate::risk::risk_manager::{RiskApproval, RiskManager, SignalCandidate};
use crate::storage::Storage;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, RwLock};
use tracing::{error, info, warn};
use uuid::Uuid;

pub struct ExecutionEngine {
    cfg: AppConfig,
    rest: DeltaRestClient,
    account: AccountManager,
    risk: Arc<RiskManager>,
    storage: Storage,
    products: Arc<RwLock<HashMap<String, ProductSpec>>>,
    open_positions: Arc<RwLock<HashMap<String, ManagedPosition>>>,
    in_flight_symbols: Arc<RwLock<HashSet<String>>>,
    symbol_locks: Arc<AsyncMutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
    live_sync_lock: AsyncMutex<()>,
}

impl ExecutionEngine {
    pub fn new(
        cfg: AppConfig,
        rest: DeltaRestClient,
        account: AccountManager,
        risk: Arc<RiskManager>,
        storage: Storage,
        products: Arc<RwLock<HashMap<String, ProductSpec>>>,
    ) -> Self {
        Self {
            cfg,
            rest,
            account,
            risk,
            storage,
            products,
            open_positions: Arc::new(RwLock::new(HashMap::new())),
            in_flight_symbols: Arc::new(RwLock::new(HashSet::new())),
            symbol_locks: Arc::new(AsyncMutex::new(HashMap::new())),
            live_sync_lock: AsyncMutex::new(()),
        }
    }

    /// Acquires an exclusive atomic per-symbol lock across signal validation and entry submission.
    pub async fn acquire_symbol_lock(&self, symbol: &str) -> OwnedMutexGuard<()> {
        let sym_mutex = {
            let mut guard = self.symbol_locks.lock().await;
            guard
                .entry(symbol.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        sym_mutex.lock_owned().await
    }

    pub async fn open_positions_snapshot(&self) -> HashMap<String, ManagedPosition> {
        self.open_positions.read().await.clone()
    }

    pub async fn position_for_symbol(&self, symbol: &str) -> Option<ManagedPosition> {
        self.open_positions.read().await.get(symbol).cloned()
    }

    /// Reconciles local persisted trades with live Delta Exchange positions & open orders.
    /// Exchange state is always authoritative.
    pub async fn reconcile_on_startup(&self) -> anyhow::Result<ReconciliationReport> {
        let mode_str = self.cfg.trading_mode.as_str();
        let local_open = self.storage.load_open_trades(mode_str).await?;

        if self.cfg.trading_mode == TradingMode::Paper {
            let products = self.products.read().await.clone();
            let mut guard = self.open_positions.write().await;
            for mut pos in local_open {
                if let Some(p) = products
                    .get(&pos.symbol)
                    .or_else(|| products.values().find(|p| p.id == pos.product_id))
                {
                    pos.contract_value = p.effective_contract_value();
                }
                guard.insert(pos.symbol.clone(), pos);
            }
            info!(
                recovered = guard.len(),
                "Recovered PAPER open positions from SQLite"
            );
            return Ok(ReconciliationReport {
                recovered_exchange_positions: Vec::new(),
                open_exchange_orders: Vec::new(),
                orphan_local_trades_closed: 0,
                adopted_exchange_positions: guard.len(),
            });
        }

        if self.cfg.trading_mode == TradingMode::Backtest {
            return Ok(ReconciliationReport {
                recovered_exchange_positions: Vec::new(),
                open_exchange_orders: Vec::new(),
                orphan_local_trades_closed: 0,
                adopted_exchange_positions: 0,
            });
        }

        // LIVE mode reconciliation against Delta Exchange
        let exchange_positions = self.rest.get_margined_positions().await?;
        let open_orders = self.rest.get_open_orders(None).await?;
        let products = self.products.read().await.clone();

        let mut active_by_product: HashMap<i64, _> = HashMap::new();
        let mut initial_active_pids: HashSet<i64> = HashSet::new();
        for ep in &exchange_positions {
            if ep.size.abs() > 0.0 {
                initial_active_pids.insert(ep.product_id);
                active_by_product.insert(ep.product_id, ep.clone());
            }
        }

        let mut orphan_closed = 0usize;
        let mut adopted = 0usize;
        let mut live_map: HashMap<String, ManagedPosition> = HashMap::new();

        for mut local in local_open {
            if let Some(ep) = active_by_product.remove(&local.product_id) {
                if let Some((side, abs_size)) = exchange_pos_side_and_abs_size(&ep) {
                    local.side = side;
                    local.size = abs_size;
                    if let Some(entry) = ep.entry_price {
                        local.entry_price = entry;
                    }
                    if let Some(p) = products
                        .get(&local.symbol)
                        .or_else(|| products.values().find(|p| p.id == local.product_id))
                    {
                        local.contract_value = p.effective_contract_value();
                    }
                    local.unrealized_pnl = ep.unrealized_pnl.unwrap_or(0.0);
                    live_map.insert(local.symbol.clone(), local);
                }
            } else {
                warn!(
                    trade_id = %local.trade_id,
                    symbol = %local.symbol,
                    "Local OPEN trade not found on exchange; reconciling as closed"
                );
                self.storage
                    .close_trade(
                        &local.trade_id,
                        local.entry_price,
                        0.0,
                        0.0,
                        "RECONCILED_CLOSED_OFFLINE",
                    )
                    .await?;
                orphan_closed += 1;
            }
        }

        // Adopt any exchange positions not present in local DB
        for (_pid, ep) in active_by_product {
            let Some((side, abs_size)) = exchange_pos_side_and_abs_size(&ep) else {
                continue;
            };
            let prod_opt = products
                .values()
                .find(|p| p.id == ep.product_id)
                .cloned();
            let symbol = ep
                .product_symbol
                .clone()
                .or_else(|| prod_opt.as_ref().map(|p| p.symbol.clone()))
                .unwrap_or_else(|| format!("PRODUCT_{}", ep.product_id));
            let entry_price = ep.entry_price.unwrap_or(0.0);
            let sl_price = match side {
                PositionSide::Long => entry_price * 0.98,
                PositionSide::Short => entry_price * 1.02,
            };
            let tp_price = match side {
                PositionSide::Long => entry_price * 1.04,
                PositionSide::Short => entry_price * 0.96,
            };

            let sl_order_id = find_open_stop_order(&open_orders, ep.product_id, "stop_loss_order");
            let tp_order_id =
                find_open_stop_order(&open_orders, ep.product_id, "take_profit_order");

            let contract_value = prod_opt
                .as_ref()
                .map(|p| p.effective_contract_value())
                .unwrap_or(1.0);
            let mut managed = ManagedPosition {
                trade_id: format!("adopted-{}", Uuid::new_v4().simple()),
                product_id: ep.product_id,
                symbol: symbol.clone(),
                side,
                size: abs_size,
                contract_value,
                entry_price,
                initial_stop_loss: sl_price,
                current_stop_loss: sl_price,
                take_profit: tp_price,
                atr_at_entry: (entry_price - sl_price).abs() / self.cfg.atr_sl_multiplier.max(1.0),
                risk_distance: (entry_price - sl_price).abs(),
                highest_price_seen: entry_price,
                lowest_price_seen: entry_price,
                break_even_moved: false,
                sl_order_id,
                tp_order_id,
                used_margin: ep.margin.unwrap_or(0.0),
                entry_fee: 0.0,
                unrealized_pnl: ep.unrealized_pnl.unwrap_or(0.0),
            };

            if managed.sl_order_id.is_none() && self.cfg.stop_loss_enabled {
                if let Some(prod) = &prod_opt {
                    match self
                        .place_safe_stop_loss_with_retry(
                            prod,
                            side,
                            abs_size,
                            entry_price,
                            entry_price,
                            sl_price,
                            tp_price,
                            "rec-sl",
                        )
                        .await
                    {
                        Ok((ord, _cid, safe_sl)) => {
                            managed.sl_order_id = Some(ord.id);
                            managed.initial_stop_loss = safe_sl;
                            managed.current_stop_loss = safe_sl;
                            managed.risk_distance = (entry_price - safe_sl).abs();
                            info!(symbol = %symbol, order_id = ord.id, stop_loss = safe_sl, "[PROTECTION] Attached Stop Loss to adopted position");
                        }
                        Err(e) => {
                            error!(symbol = %symbol, error = %e, "Failed to attach protective SL to adopted position");
                        }
                    }
                }
            }

            self.storage
                .insert_open_trade(mode_str, &managed, None)
                .await?;
            live_map.insert(symbol, managed);
            adopted += 1;
        }

        *self.open_positions.write().await = live_map;

        self.cleanup_orphan_protective_orders(&open_orders, &initial_active_pids)
            .await;

        Ok(ReconciliationReport {
            recovered_exchange_positions: exchange_positions,
            open_exchange_orders: open_orders,
            orphan_local_trades_closed: orphan_closed,
            adopted_exchange_positions: adopted,
        })
    }

    pub async fn execute_approved_entry(
        &self,
        candidate: &SignalCandidate,
        approval: &RiskApproval,
        product: &ProductSpec,
    ) -> anyhow::Result<()> {
        // Duplicate order guard
        {
            let mut in_flight = self.in_flight_symbols.write().await;
            if in_flight.contains(&candidate.symbol) {
                warn!(symbol = %candidate.symbol, "Order already in-flight; preventing duplicate submission");
                return Ok(());
            }
            if self.open_positions.read().await.contains_key(&candidate.symbol) {
                warn!(symbol = %candidate.symbol, "Position already open; preventing duplicate entry");
                return Ok(());
            }
            in_flight.insert(candidate.symbol.clone());
        }

        let res = self
            .execute_approved_entry_inner(candidate, approval, product)
            .await;

        self.in_flight_symbols
            .write()
            .await
            .remove(&candidate.symbol);
        res
    }

    async fn execute_approved_entry_inner(
        &self,
        candidate: &SignalCandidate,
        approval: &RiskApproval,
        product: &ProductSpec,
    ) -> anyhow::Result<()> {
        let contracts = approval.size_result.contracts;
        let mode_str = self.cfg.trading_mode.as_str();
        let trade_id = format!("trd-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let client_order_id = generate_client_order_id("ent", &candidate.symbol);

        match self.cfg.trading_mode {
            TradingMode::Paper => {
                let slippage_mult = self.cfg.estimated_slippage_bps / 10_000.0;
                let fill_price = match candidate.side {
                    PositionSide::Long => candidate.entry_price * (1.0 + slippage_mult),
                    PositionSide::Short => candidate.entry_price * (1.0 - slippage_mult),
                };
                let contract_val = product.effective_contract_value();
                let fee_rate = product.effective_taker_fee(self.cfg.taker_fee_rate);
                let entry_fee = (contracts as f64) * fill_price * contract_val * fee_rate;

                self.storage
                    .upsert_order(
                        &client_order_id,
                        None,
                        Some(&trade_id),
                        mode_str,
                        &candidate.symbol,
                        product.id,
                        candidate.side.entry_order_side(),
                        &self.cfg.default_order_type,
                        None,
                        false,
                        contracts,
                        contracts,
                        None,
                        None,
                        Some(fill_price),
                        entry_fee,
                        OrderLifecycleState::Filled,
                        None,
                    )
                    .await?;

                info!(symbol = %candidate.symbol, client_order_id = %client_order_id, size = contracts, "[ORDER] Order Submitted (PAPER)");
                info!(symbol = %candidate.symbol, fill_price, filled = contracts, "[ORDER] Execution Verified (PAPER)");

                let pos = ManagedPosition {
                    trade_id: trade_id.clone(),
                    product_id: product.id,
                    symbol: candidate.symbol.clone(),
                    side: candidate.side,
                    size: contracts,
                    contract_value: product.effective_contract_value(),
                    entry_price: fill_price,
                    initial_stop_loss: candidate.stop_loss,
                    current_stop_loss: candidate.stop_loss,
                    take_profit: candidate.take_profit,
                    atr_at_entry: candidate.atr,
                    risk_distance: (fill_price - candidate.stop_loss).abs(),
                    highest_price_seen: fill_price,
                    lowest_price_seen: fill_price,
                    break_even_moved: false,
                    sl_order_id: None,
                    tp_order_id: None,
                    used_margin: approval.size_result.required_margin,
                    entry_fee,
                    unrealized_pnl: 0.0,
                };

                self.storage
                    .insert_open_trade(mode_str, &pos, Some(&candidate.signal_id))
                    .await?;

                let total_margin: f64 = {
                    let mut guard = self.open_positions.write().await;
                    guard.insert(candidate.symbol.clone(), pos);
                    guard.values().map(|p| p.used_margin).sum()
                };

                self.account
                    .apply_paper_adjustment(product.settling_symbol(), -entry_fee, 0.0, total_margin)
                    .await;

                if self.cfg.stop_loss_enabled {
                    info!(symbol = %candidate.symbol, stop_loss = candidate.stop_loss, "[PROTECTION] Stop Loss Active (PAPER)");
                }
                if self.cfg.take_profit_enabled {
                    info!(symbol = %candidate.symbol, take_profit = candidate.take_profit, "[PROTECTION] Take Profit Active (PAPER)");
                }
                Ok(())
            }
            TradingMode::Live => {
                // Revalidate live account balance and margin immediately before placing order
                let live_bal = self.account.sync_once().await.map_err(|e| {
                    anyhow::anyhow!("Pre-order balance/margin revalidation failed: {e}")
                })?;
                if live_bal.available_balance < approval.size_result.required_margin {
                    anyhow::bail!(
                        "Pre-order margin revalidation failed: available {:.4} < required {:.4}",
                        live_bal.available_balance,
                        approval.size_result.required_margin
                    );
                }

                // Enforce leverage cap on exchange before entry
                if let Err(e) = self
                    .rest
                    .set_order_leverage(product.id, self.cfg.max_leverage)
                    .await
                {
                    warn!(symbol = %candidate.symbol, error = %e, "Could not update product leverage; continuing with verification");
                }

                let limit_price = if self.cfg.default_order_type == "limit_order" {
                    Some(format_price_to_tick(
                        candidate.entry_price,
                        product.effective_tick_size(),
                    ))
                } else {
                    None
                };

                let entry_req = PlaceOrderRequest {
                    product_id: product.id,
                    product_symbol: Some(candidate.symbol.clone()),
                    side: candidate.side.entry_order_side().to_string(),
                    order_type: self.cfg.default_order_type.clone(),
                    size: contracts,
                    limit_price,
                    stop_price: None,
                    trail_amount: None,
                    stop_order_type: None,
                    stop_trigger_method: None,
                    time_in_force: Some(
                        if self.cfg.default_order_type == "limit_order" {
                            "gtc".to_string()
                        } else {
                            "ioc".to_string()
                        },
                    ),
                    reduce_only: Some(false),
                    client_order_id: Some(client_order_id.clone()),
                    bracket_stop_loss_price: None,
                    bracket_take_profit_price: None,
                    bracket_stop_trigger_method: None,
                };

                self.storage
                    .upsert_order(
                        &client_order_id,
                        None,
                        Some(&trade_id),
                        mode_str,
                        &candidate.symbol,
                        product.id,
                        candidate.side.entry_order_side(),
                        &self.cfg.default_order_type,
                        None,
                        false,
                        contracts,
                        0,
                        None,
                        None,
                        None,
                        0.0,
                        OrderLifecycleState::Submitted,
                        None,
                    )
                    .await?;

                info!(symbol = %candidate.symbol, client_order_id = %client_order_id, size = contracts, "[ORDER] Order Submitted");

                let verified = match submit_and_verify_order(
                    &self.rest,
                    &entry_req,
                    self.cfg.order_timeout_seconds,
                )
                .await
                {
                    Ok(o) => o,
                    Err(e) => {
                        self.storage
                            .upsert_order(
                                &client_order_id,
                                None,
                                Some(&trade_id),
                                mode_str,
                                &candidate.symbol,
                                product.id,
                                candidate.side.entry_order_side(),
                                &self.cfg.default_order_type,
                                None,
                                false,
                                contracts,
                                0,
                                None,
                                None,
                                None,
                                0.0,
                                OrderLifecycleState::Rejected,
                                Some(&e.to_string()),
                            )
                            .await?;
                        self.storage
                            .record_api_error("/v2/orders", None, &e.to_string())
                            .await?;
                        return Err(e.into());
                    }
                };

                let filled_size = (verified.size - verified.unfilled_size).round().max(0.0) as i64;
                let order_state = OrderLifecycleState::from_exchange_state(
                    &verified.state,
                    verified.size,
                    verified.unfilled_size,
                );

                // Cancel remaining unfilled portion of timed-out limit order
                if verified.unfilled_size > 0.0
                    && matches!(
                        verified.state.to_ascii_lowercase().as_str(),
                        "open" | "pending"
                    )
                {
                    warn!(order_id = verified.id, unfilled = verified.unfilled_size, "Cancelling unfilled remainder after order timeout");
                    let _ = cancel_order_safe(&self.rest, verified.id, product.id).await;
                }

                let fill_price = verified.average_fill_price.unwrap_or(candidate.entry_price);
                let paid_fee = verified.paid_commission.unwrap_or(0.0);

                self.storage
                    .upsert_order(
                        &client_order_id,
                        Some(verified.id),
                        Some(&trade_id),
                        mode_str,
                        &candidate.symbol,
                        product.id,
                        candidate.side.entry_order_side(),
                        &self.cfg.default_order_type,
                        None,
                        false,
                        contracts,
                        filled_size,
                        verified.limit_price,
                        None,
                        Some(fill_price),
                        paid_fee,
                        order_state,
                        None,
                    )
                    .await?;

                if filled_size <= 0 {
                    warn!(symbol = %candidate.symbol, order_id = verified.id, "Entry order produced 0 filled contracts");
                    return Ok(());
                }

                info!(
                    symbol = %candidate.symbol,
                    order_id = verified.id,
                    filled_size,
                    fill_price,
                    "[ORDER] Execution Verified"
                );

                // Attach mandatory exchange-side protective Stop Loss & Take Profit for exact filled quantity.
                // Re-anchor SL/TP to actual fill_price and live mark_price so micro-tick spread/slippage
                // does not trigger immediate_execution_stop_order (400) rejections.
                let tick_size = product.effective_tick_size();
                let mut effective_sl = candidate.stop_loss;
                let mut effective_tp = candidate.take_profit;
                let mut live_mark = self
                    .rest
                    .get_ticker(&candidate.symbol)
                    .await
                    .ok()
                    .and_then(|t| t.mark_price);

                if let Ok((safe_sl, safe_tp)) = compute_safe_protective_prices(
                    candidate.side,
                    candidate.entry_price,
                    fill_price,
                    candidate.stop_loss,
                    candidate.take_profit,
                    live_mark,
                    tick_size,
                    0,
                ) {
                    effective_sl = safe_sl;
                    effective_tp = safe_tp;
                }

                let mut sl_order_id = None;
                let mut tp_order_id = None;

                if self.cfg.stop_loss_enabled {
                    match self
                        .place_safe_stop_loss_with_retry(
                            product,
                            candidate.side,
                            filled_size,
                            candidate.entry_price,
                            fill_price,
                            candidate.stop_loss,
                            candidate.take_profit,
                            "sl",
                        )
                        .await
                    {
                        Ok((sl_ord, sl_cid, placed_sl)) => {
                            effective_sl = placed_sl;
                            sl_order_id = Some(sl_ord.id);
                            self.storage
                                .upsert_order(
                                    &sl_cid,
                                    Some(sl_ord.id),
                                    Some(&trade_id),
                                    mode_str,
                                    &candidate.symbol,
                                    product.id,
                                    candidate.side.exit_order_side(),
                                    "market_order",
                                    Some("stop_loss_order"),
                                    true,
                                    filled_size,
                                    0,
                                    None,
                                    Some(effective_sl),
                                    None,
                                    0.0,
                                    OrderLifecycleState::Open,
                                    None,
                                )
                                .await?;
                            info!(symbol = %candidate.symbol, sl_order_id = sl_ord.id, stop_loss = effective_sl, "[PROTECTION] Stop Loss Active");
                        }
                        Err(err) => {
                            error!(
                                symbol = %candidate.symbol,
                                error = %err,
                                "CRITICAL: Protective Stop Loss placement failed; executing emergency market close"
                            );
                            let emg_cid = generate_client_order_id("emg", &candidate.symbol);
                            let _ = close_position_market(
                                &self.rest,
                                product,
                                candidate.side.exit_order_side(),
                                filled_size,
                                emg_cid,
                            )
                            .await;
                            self.storage
                                .record_risk_event(
                                    "SL_PROTECTION_FAILURE",
                                    "CRITICAL",
                                    Some(&candidate.symbol),
                                    &format!("Emergency closed position because SL placement failed: {err}"),
                                    None,
                                )
                                .await?;
                            return Err(err);
                        }
                    }
                }

                if self.cfg.take_profit_enabled {
                    for attempt in 0..2usize {
                        if attempt > 0 {
                            live_mark = self
                                .rest
                                .get_ticker(&candidate.symbol)
                                .await
                                .ok()
                                .and_then(|t| t.mark_price)
                                .or(live_mark);
                            if let Ok((_, safe_tp)) = compute_safe_protective_prices(
                                candidate.side,
                                candidate.entry_price,
                                fill_price,
                                candidate.stop_loss,
                                candidate.take_profit,
                                live_mark,
                                tick_size,
                                attempt * 3,
                            ) {
                                effective_tp = safe_tp;
                            }
                        }
                        let tp_cid = generate_client_order_id("tp", &candidate.symbol);
                        match place_protective_take_profit(
                            &self.rest,
                            product,
                            candidate.side.exit_order_side(),
                            filled_size,
                            effective_tp,
                            &self.cfg.stop_trigger_method,
                            tp_cid.clone(),
                        )
                        .await
                        {
                            Ok(tp_ord) => {
                                tp_order_id = Some(tp_ord.id);
                                self.storage
                                    .upsert_order(
                                        &tp_cid,
                                        Some(tp_ord.id),
                                        Some(&trade_id),
                                        mode_str,
                                        &candidate.symbol,
                                        product.id,
                                        candidate.side.exit_order_side(),
                                        "market_order",
                                        Some("take_profit_order"),
                                        true,
                                        filled_size,
                                        0,
                                        None,
                                        Some(effective_tp),
                                        None,
                                        0.0,
                                        OrderLifecycleState::Open,
                                        None,
                                    )
                                    .await?;
                                info!(symbol = %candidate.symbol, tp_order_id = tp_ord.id, take_profit = effective_tp, "[PROTECTION] Take Profit Active");
                                break;
                            }
                            Err(err) if is_immediate_execution_stop_error(&err) && attempt == 0 => {
                                warn!(symbol = %candidate.symbol, error = %err, "Retrying Take Profit after immediate_execution_stop_order");
                            }
                            Err(err) => {
                                warn!(symbol = %candidate.symbol, error = %err, "Take Profit order placement failed; local monitor will manage TP");
                                break;
                            }
                        }
                    }
                }

                let pos = ManagedPosition {
                    trade_id,
                    product_id: product.id,
                    symbol: candidate.symbol.clone(),
                    side: candidate.side,
                    size: filled_size,
                    contract_value: product.effective_contract_value(),
                    entry_price: fill_price,
                    initial_stop_loss: effective_sl,
                    current_stop_loss: effective_sl,
                    take_profit: effective_tp,
                    atr_at_entry: candidate.atr,
                    risk_distance: (fill_price - effective_sl).abs().max(tick_size),
                    highest_price_seen: fill_price,
                    lowest_price_seen: fill_price,
                    break_even_moved: false,
                    sl_order_id,
                    tp_order_id,
                    used_margin: approval.size_result.required_margin,
                    entry_fee: paid_fee,
                    unrealized_pnl: 0.0,
                };

                self.storage
                    .insert_open_trade(mode_str, &pos, Some(&candidate.signal_id))
                    .await?;
                self.open_positions
                    .write()
                    .await
                    .insert(candidate.symbol.clone(), pos);

                Ok(())
            }
            TradingMode::Backtest => Ok(()),
        }
    }

    /// Evaluates open positions on every live ticker/candle update:
    /// - Updates unrealized P&L
    /// - Applies break-even stop shift
    /// - Applies ATR trailing stop ratchet
    /// - Executes PAPER exits when SL/TP is hit
    pub async fn on_price_tick(&self, symbol: &str, price: f64) -> anyhow::Result<()> {
        let product = match self.products.read().await.get(symbol).cloned() {
            Some(p) => p,
            None => return Ok(()),
        };

        let mut pos = match self.open_positions.read().await.get(symbol).cloned() {
            Some(p) => p,
            None => return Ok(()),
        };

        let contract_val = product.effective_contract_value();
        pos.unrealized_pnl = pos.unrealized_pnl_at(price, contract_val);
        if price > pos.highest_price_seen {
            pos.highest_price_seen = price;
        }
        if price < pos.lowest_price_seen {
            pos.lowest_price_seen = price;
        }

        // Check SL / TP hit in PAPER mode
        if self.cfg.trading_mode == TradingMode::Paper {
            let sl_hit = match pos.side {
                PositionSide::Long => self.cfg.stop_loss_enabled && price <= pos.current_stop_loss,
                PositionSide::Short => self.cfg.stop_loss_enabled && price >= pos.current_stop_loss,
            };
            let tp_hit = match pos.side {
                PositionSide::Long => self.cfg.take_profit_enabled && price >= pos.take_profit,
                PositionSide::Short => self.cfg.take_profit_enabled && price <= pos.take_profit,
            };

            if sl_hit || tp_hit {
                let reason = if sl_hit {
                    if pos.break_even_moved {
                        "TRAILING_OR_BREAKEVEN_STOP"
                    } else {
                        "STOP_LOSS"
                    }
                } else {
                    "TAKE_PROFIT"
                };
                self.close_paper_position(&pos, &product, price, reason)
                    .await?;
                return Ok(());
            }
        }

        // Break-even & Trailing Stop management
        let mut new_sl: Option<f64> = None;
        let mut moved_to_be = false;
        let r_mult = pos.current_r_multiple(price);

        if self.cfg.break_even_enabled && !pos.break_even_moved && r_mult >= self.cfg.break_even_trigger_r {
            let round_trip_cost_frac = 2.0 * product.effective_taker_fee(self.cfg.taker_fee_rate)
                + 2.0 * (self.cfg.estimated_slippage_bps / 10_000.0);
            let fee_buffer = pos.entry_price * round_trip_cost_frac;
            let be_price = match pos.side {
                PositionSide::Long => pos.entry_price + fee_buffer,
                PositionSide::Short => pos.entry_price - fee_buffer,
            };
            let improves = match pos.side {
                PositionSide::Long => be_price > pos.current_stop_loss && be_price >= pos.initial_stop_loss,
                PositionSide::Short => be_price < pos.current_stop_loss && be_price <= pos.initial_stop_loss,
            };
            if improves {
                moved_to_be = true;
                new_sl = Some(be_price);
                info!(symbol = %pos.symbol, be_price, "[PROTECTION] Moving Stop Loss to Fee+Slippage-Adjusted Break-Even");
            }
        }

        if self.cfg.trailing_stop_enabled && r_mult >= self.cfg.trailing_start_r {
            let trail_dist = (pos.atr_at_entry * self.cfg.trailing_atr_multiplier)
                .max(pos.risk_distance * 0.65);
            let candidate_sl = match pos.side {
                PositionSide::Long => pos.highest_price_seen - trail_dist,
                PositionSide::Short => pos.lowest_price_seen + trail_dist,
            };
            let current = new_sl.unwrap_or(pos.current_stop_loss);
            // Monotonic safety: never move SL farther away than current or initial SL, and skip sub-tick churn
            let min_step = product.effective_tick_size().max(1e-12);
            let tightens = match pos.side {
                PositionSide::Long => candidate_sl >= current + min_step && candidate_sl >= pos.initial_stop_loss,
                PositionSide::Short => candidate_sl <= current - min_step && candidate_sl <= pos.initial_stop_loss,
            };
            if tightens {
                new_sl = Some(candidate_sl);
            }
        }

        if let Some(updated_sl) = new_sl {
            let mut apply_update = true;
            if self.cfg.trading_mode == TradingMode::Live {
                if let Some(sl_oid) = pos.sl_order_id {
                    if let Err(e) = update_stop_order_price(&self.rest, sl_oid, &product, updated_sl).await {
                        warn!(symbol = %pos.symbol, sl_oid, error = %e, "Failed to modify exchange SL order");
                        apply_update = false;
                    }
                }
            }
            if apply_update {
                if moved_to_be {
                    pos.break_even_moved = true;
                }
                pos.current_stop_loss = updated_sl;
                self.storage
                    .update_trade_protection(&pos.trade_id, updated_sl, pos.sl_order_id, pos.tp_order_id)
                    .await?;
            }
        }

        // Only update in-memory state if the position has not already been closed concurrently
        {
            let mut guard = self.open_positions.write().await;
            if let Some(slot) = guard.get_mut(symbol) {
                *slot = pos;
            }
        }
        Ok(())
    }

    /// Periodic exchange position reconciliation in LIVE mode to detect SL/TP fills on exchange.
    pub async fn sync_live_positions_with_exchange(&self) -> anyhow::Result<()> {
        if self.cfg.trading_mode != TradingMode::Live {
            return Ok(());
        }
        let _sync_guard = self.live_sync_lock.lock().await;

        let exchange_positions = self.rest.get_margined_positions().await?;
        let active_pids: HashSet<i64> = exchange_positions
            .iter()
            .filter(|p| p.size.abs() > 0.0)
            .map(|p| p.product_id)
            .collect();

        let tracked = self.open_positions.read().await.clone();
        let products = self.products.read().await.clone();
        let mut any_closed = false;
        for (sym, pos) in tracked {
            if !active_pids.contains(&pos.product_id) {
                any_closed = true;
                info!(symbol = %sym, trade_id = %pos.trade_id, "Position closed on exchange (SL/TP/manual exit)");
                // Cancel any sibling open protective order and determine which protective order filled
                let mut exit_price: Option<f64> = None;
                let mut exit_fee: f64 = 0.0;
                let mut exit_reason = "EXCHANGE_CLOSED".to_string();

                for (oid_opt, label) in [(pos.sl_order_id, "STOP_LOSS"), (pos.tp_order_id, "TAKE_PROFIT")] {
                    if let Some(oid) = oid_opt {
                        if let Ok(ord) = self.rest.get_order(oid).await {
                            let st = ord.state.to_ascii_lowercase();
                            if matches!(st.as_str(), "closed" | "filled") && ord.unfilled_size <= 0.0 {
                                exit_price = ord.average_fill_price;
                                exit_fee = ord.paid_commission.unwrap_or(0.0);
                                exit_reason = label.to_string();
                                let _ = self
                                    .storage
                                    .mark_exchange_order_terminal(
                                        oid,
                                        OrderLifecycleState::Filled,
                                        ord.size.round() as i64,
                                        ord.average_fill_price,
                                        exit_fee,
                                    )
                                    .await;
                            } else {
                                let _ = cancel_order_safe(&self.rest, oid, pos.product_id).await;
                                let _ = self
                                    .storage
                                    .mark_exchange_order_terminal(
                                        oid,
                                        OrderLifecycleState::Cancelled,
                                        0,
                                        None,
                                        0.0,
                                    )
                                    .await;
                            }
                        } else {
                            let _ = cancel_order_safe(&self.rest, oid, pos.product_id).await;
                        }
                    }
                }

                let fills = self.rest.get_fills(25).await.unwrap_or_default();
                let exit_side = pos.side.exit_order_side();
                if exit_price.is_none() {
                    if let Some(f) = fills.iter().find(|f| {
                        f.product_id == Some(pos.product_id)
                            && f.side.as_deref() == Some(exit_side)
                    }) {
                        exit_price = f.price;
                        exit_fee = f.commission.unwrap_or(0.0);
                    }
                }

                let final_exit_price = exit_price.unwrap_or(pos.entry_price);
                let contract_val = products
                    .get(&sym)
                    .map(|p| p.effective_contract_value())
                    .unwrap_or(pos.contract_value);
                let gross_pnl = pos.unrealized_pnl_at(final_exit_price, contract_val);
                let net_realized = gross_pnl - pos.entry_fee - exit_fee;

                self.storage
                    .close_trade(&pos.trade_id, final_exit_price, exit_fee, net_realized, &exit_reason)
                    .await?;
                self.open_positions.write().await.remove(&sym);

                if let Ok(bal) = self.account.sync_once().await {
                    self.risk
                        .record_closed_trade_pnl(net_realized, bal.account_equity)
                        .await?;
                }
            }
        }

        if any_closed {
            if let Ok(open_orders) = self.rest.get_open_orders(None).await {
                self.cleanup_orphan_protective_orders(&open_orders, &active_pids)
                    .await;
            }
        }
        Ok(())
    }

    async fn close_paper_position(
        &self,
        pos: &ManagedPosition,
        product: &ProductSpec,
        raw_exit_price: f64,
        reason: &str,
    ) -> anyhow::Result<()> {
        let slippage_mult = self.cfg.estimated_slippage_bps / 10_000.0;
        let fill_price = match pos.side {
            PositionSide::Long => raw_exit_price * (1.0 - slippage_mult),
            PositionSide::Short => raw_exit_price * (1.0 + slippage_mult),
        };
        let contract_val = product.effective_contract_value();
        let fee_rate = product.effective_taker_fee(self.cfg.taker_fee_rate);
        let exit_fee = (pos.size as f64) * fill_price * contract_val * fee_rate;
        let gross_pnl = pos.unrealized_pnl_at(fill_price, contract_val);
        let net_pnl = gross_pnl - exit_fee;

        let exit_cid = generate_client_order_id("ext", &pos.symbol);
        self.storage
            .upsert_order(
                &exit_cid,
                None,
                Some(&pos.trade_id),
                self.cfg.trading_mode.as_str(),
                &pos.symbol,
                pos.product_id,
                pos.side.exit_order_side(),
                "market_order",
                None,
                true,
                pos.size,
                pos.size,
                None,
                None,
                Some(fill_price),
                exit_fee,
                OrderLifecycleState::Filled,
                None,
            )
            .await?;

        self.storage
            .close_trade(&pos.trade_id, fill_price, exit_fee, net_pnl, reason)
            .await?;

        let remaining_margin: f64 = {
            let mut guard = self.open_positions.write().await;
            guard.remove(&pos.symbol);
            guard.values().map(|p| p.used_margin).sum()
        };

        self.account
            .apply_paper_adjustment(product.settling_symbol(), net_pnl, 0.0, remaining_margin)
            .await;

        if let Some(snap) = self
            .account
            .shared_state()
            .read()
            .await
            .snapshot_for_asset(product.settling_symbol())
            .cloned()
        {
            self.risk
                .record_closed_trade_pnl(net_pnl, snap.account_equity)
                .await?;
            self.storage
                .record_balance_snapshot(self.cfg.trading_mode.as_str(), &snap)
                .await?;
        }

        info!(
            symbol = %pos.symbol,
            reason = %reason,
            exit_price = fill_price,
            net_pnl,
            "[ORDER] Position Closed (PAPER)"
        );
        Ok(())
    }

    /// Places an exchange stop-loss order safely re-anchored to live mark/fill price,
    /// retrying with a widened tick buffer when Delta returns `immediate_execution_stop_order`.
    async fn place_safe_stop_loss_with_retry(
        &self,
        product: &ProductSpec,
        side: PositionSide,
        size: i64,
        signal_entry: f64,
        fill_price: f64,
        signal_sl: f64,
        signal_tp: f64,
        cid_prefix: &str,
    ) -> anyhow::Result<(ExchangeOrder, String, f64)> {
        let tick_size = product.effective_tick_size();
        let mut live_mark: Option<f64> = None;

        for attempt in 0..3usize {
            live_mark = self
                .rest
                .get_ticker(&product.symbol)
                .await
                .ok()
                .and_then(|t| t.mark_price)
                .or(live_mark);

            let (safe_sl, _) = compute_safe_protective_prices(
                side,
                signal_entry,
                fill_price,
                signal_sl,
                signal_tp,
                live_mark,
                tick_size,
                attempt * 3,
            )
            .map_err(|msg| anyhow::anyhow!(msg))?;

            let sl_cid = generate_client_order_id(cid_prefix, &product.symbol);
            match place_protective_stop_loss(
                &self.rest,
                product,
                side.exit_order_side(),
                size,
                safe_sl,
                &self.cfg.stop_trigger_method,
                sl_cid.clone(),
            )
            .await
            {
                Ok(sl_ord) => return Ok((sl_ord, sl_cid, safe_sl)),
                Err(err) if is_immediate_execution_stop_error(&err) && attempt < 2 => {
                    warn!(
                        symbol = %product.symbol,
                        attempt = attempt + 1,
                        attempted_sl = safe_sl,
                        error = %err,
                        "Protective Stop Loss rejected with immediate_execution_stop_order; widening tick buffer and retrying"
                    );
                }
                Err(err) => return Err(err.into()),
            }
        }

        Err(anyhow::anyhow!(
            "Protective Stop Loss placement failed after retries for {}",
            product.symbol
        ))
    }

    async fn cleanup_orphan_protective_orders(
        &self,
        open_orders: &[ExchangeOrder],
        active_product_ids: &HashSet<i64>,
    ) {
        for ord in open_orders {
            if is_orphan_protective_order(ord, active_product_ids) {
                info!(
                    order_id = ord.id,
                    product_id = ord.product_id,
                    symbol = ?ord.product_symbol,
                    stop_order_type = ?ord.stop_order_type,
                    "Cancelling orphan protective order for flat position"
                );
                let _ = cancel_order_safe(&self.rest, ord.id, ord.product_id).await;
                let _ = self
                    .storage
                    .mark_exchange_order_terminal(
                        ord.id,
                        OrderLifecycleState::Cancelled,
                        0,
                        None,
                        0.0,
                    )
                    .await;
            }
        }
    }

    pub async fn emergency_close_all(&self, reason: &str) -> anyhow::Result<()> {
        let tracked = self.open_positions.read().await.clone();
        let products = self.products.read().await.clone();

        for (symbol, pos) in tracked {
            let Some(product) = products.get(&symbol) else {
                continue;
            };
            if self.cfg.trading_mode == TradingMode::Paper {
                self.close_paper_position(&pos, product, pos.entry_price, reason)
                    .await?;
            } else if self.cfg.trading_mode == TradingMode::Live {
                if let Some(sl_id) = pos.sl_order_id {
                    let _ = cancel_order_safe(&self.rest, sl_id, pos.product_id).await;
                }
                if let Some(tp_id) = pos.tp_order_id {
                    let _ = cancel_order_safe(&self.rest, tp_id, pos.product_id).await;
                }
                let cid = generate_client_order_id("kill", &symbol);
                if let Ok(ord) = close_position_market(
                    &self.rest,
                    product,
                    pos.side.exit_order_side(),
                    pos.size,
                    cid,
                )
                .await
                {
                    let exit_p = ord.average_fill_price.unwrap_or(pos.entry_price);
                    let pnl = pos.unrealized_pnl_at(exit_p, product.effective_contract_value());
                    self.storage
                        .close_trade(&pos.trade_id, exit_p, ord.paid_commission.unwrap_or(0.0), pnl, reason)
                        .await?;
                    self.open_positions.write().await.remove(&symbol);
                }
            }
        }
        Ok(())
    }
}

fn is_orphan_protective_order(ord: &ExchangeOrder, active_product_ids: &HashSet<i64>) -> bool {
    if active_product_ids.contains(&ord.product_id) {
        return false;
    }
    if !matches!(ord.state.to_ascii_lowercase().as_str(), "open" | "pending") {
        return false;
    }
    let is_protective_stop = matches!(
        ord.stop_order_type.as_deref(),
        Some("stop_loss_order" | "take_profit_order")
    );
    let is_bot_protective_cid = ord.client_order_id.as_deref().is_some_and(|cid| {
        cid.starts_with("sl-") || cid.starts_with("tp-") || cid.starts_with("rec-sl-")
    });
    (ord.reduce_only == Some(true) && (is_protective_stop || is_bot_protective_cid))
        || (is_protective_stop && is_bot_protective_cid)
}

fn find_open_stop_order(orders: &[ExchangeOrder], product_id: i64, stop_type: &str) -> Option<i64> {
    orders
        .iter()
        .find(|o| {
            o.product_id == product_id
                && o.stop_order_type.as_deref() == Some(stop_type)
                && matches!(o.state.to_ascii_lowercase().as_str(), "open" | "pending")
        })
        .map(|o| o.id)
}

fn is_immediate_execution_stop_error(err: &ExchangeError) -> bool {
    matches!(
        err,
        ExchangeError::ApiError { status: 400, message }
            if message.contains("immediate_execution_stop_order")
    )
}

fn round_away_from_ref(price: f64, tick_size: f64, round_down: bool) -> f64 {
    let tick = if tick_size > 0.0 { tick_size } else { 0.01 };
    let ticks = if round_down {
        (price / tick + 1e-9).floor()
    } else {
        (price / tick - 1e-9).ceil()
    };
    (ticks * tick).max(tick)
}

/// Re-anchors protective SL and TP to the actual fill price and live mark price, ensuring at
/// least `3 + extra_step_ticks` ticks of clearance so Delta Exchange does not reject with
/// `immediate_execution_stop_order`. Aborts with an error if live mark has already breached
/// beyond 2.5x the planned stop distance (in which case emergency market close should execute).
fn compute_safe_protective_prices(
    side: PositionSide,
    signal_entry: f64,
    fill_price: f64,
    signal_sl: f64,
    signal_tp: f64,
    live_mark: Option<f64>,
    tick_size: f64,
    extra_step_ticks: usize,
) -> Result<(f64, f64), String> {
    let tick = if tick_size > 0.0 { tick_size } else { 0.01 };
    let min_gap = (3 + extra_step_ticks) as f64 * tick;
    let orig_sl_dist = (signal_entry - signal_sl).abs().max(tick * 4.0);
    let orig_tp_dist = (signal_tp - signal_entry).abs().max(tick * 5.0);
    let max_sl_dist = (orig_sl_dist * 2.5).max(tick * 12.0);
    let valid_mark = live_mark.filter(|m| m.is_finite() && *m > 0.0);

    match side {
        PositionSide::Long => {
            let sl_ref = valid_mark.map_or(fill_price, |m| fill_price.min(m));
            let anchored_sl = (fill_price - orig_sl_dist).min(sl_ref - min_gap);
            let safe_sl = round_away_from_ref(anchored_sl, tick, true);
            if (fill_price - safe_sl).abs() > max_sl_dist {
                return Err(format!(
                    "live mark ({sl_ref}) breached max safe SL cap (fill={fill_price}, safe_sl={safe_sl}, max_dist={max_sl_dist})"
                ));
            }

            let tp_ref = valid_mark.map_or(fill_price, |m| fill_price.max(m));
            let anchored_tp = (fill_price + orig_tp_dist).max(tp_ref + min_gap);
            let safe_tp = round_away_from_ref(anchored_tp, tick, false);
            Ok((safe_sl, safe_tp))
        }
        PositionSide::Short => {
            let sl_ref = valid_mark.map_or(fill_price, |m| fill_price.max(m));
            let anchored_sl = (fill_price + orig_sl_dist).max(sl_ref + min_gap);
            let safe_sl = round_away_from_ref(anchored_sl, tick, false);
            if (safe_sl - fill_price).abs() > max_sl_dist {
                return Err(format!(
                    "live mark ({sl_ref}) breached max safe SL cap (fill={fill_price}, safe_sl={safe_sl}, max_dist={max_sl_dist})"
                ));
            }

            let tp_ref = valid_mark.map_or(fill_price, |m| fill_price.min(m));
            let anchored_tp = (fill_price - orig_tp_dist).min(tp_ref - min_gap);
            let safe_tp = round_away_from_ref(anchored_tp, tick, true);
            Ok((safe_sl, safe_tp))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn micro_tick_long_reanchors_sl_below_fill_and_live_mark() {
        // Reproduces 1000SATSUSD case: signal=6.22e-6, SL=6.20e-6, fill=6.21e-6, mark=6.20e-6
        let tick = 1e-8;
        let (sl, tp) = compute_safe_protective_prices(
            PositionSide::Long,
            6.22e-6,
            6.21e-6,
            6.20e-6,
            6.26e-6,
            Some(6.20e-6),
            tick,
            0,
        )
        .expect("should keep SL safely below live mark without emergency close");

        assert!(sl <= 6.20e-6 - 3.0 * tick + 1e-15, "sl={sl} too close to mark");
        assert!(tp >= 6.25e-6 - 1e-15, "tp={tp} too close to fill");
    }

    #[test]
    fn retry_step_widens_sl_buffer_on_immediate_execution_error() {
        let tick = 1e-8;
        let (sl0, _) = compute_safe_protective_prices(
            PositionSide::Long,
            6.22e-6,
            6.21e-6,
            6.20e-6,
            6.26e-6,
            Some(6.20e-6),
            tick,
            0,
        )
        .unwrap();
        let (sl1, _) = compute_safe_protective_prices(
            PositionSide::Long,
            6.22e-6,
            6.21e-6,
            6.20e-6,
            6.26e-6,
            Some(6.20e-6),
            tick,
            3,
        )
        .unwrap();
        assert!(sl1 < sl0, "retry SL ({sl1}) must step further below ({sl0})");
    }

    #[test]
    fn flash_crash_past_max_cap_triggers_abort_instead_of_widening() {
        let tick = 0.01;
        let err = compute_safe_protective_prices(
            PositionSide::Long,
            100.0,
            100.0,
            99.0, // orig_sl_dist = 1.0, max_sl_dist = 2.5
            102.0,
            Some(96.0), // crashed 4.0 > 2.5 cap
            tick,
            0,
        );
        assert!(err.is_err());
    }

    #[test]
    fn short_side_reanchors_sl_above_mark_and_tp_below() {
        let tick = 0.0001;
        let (sl, tp) = compute_safe_protective_prices(
            PositionSide::Short,
            0.7950,
            0.7945,
            0.7970,
            0.7910,
            Some(0.7960),
            tick,
            0,
        )
        .unwrap();
        assert!(sl >= 0.7960 + 3.0 * tick - 1e-12);
        assert!(tp <= 0.7910 + 1e-12);
    }

    #[test]
    fn detects_immediate_execution_stop_order_api_error() {
        let matching = ExchangeError::ApiError {
            status: 400,
            message: r#"{"error":{"code":"immediate_execution_stop_order","context":{"stop_order_type":"stop_loss_order"}},"success":false}"#.into(),
        };
        let other = ExchangeError::ApiError {
            status: 400,
            message: "insufficient_margin".into(),
        };
        assert!(is_immediate_execution_stop_error(&matching));
        assert!(!is_immediate_execution_stop_error(&other));
        assert!(!is_immediate_execution_stop_error(&ExchangeError::Timeout));
    }

    #[test]
    fn detects_only_orphan_protective_orders_on_flat_products() {
        let mut active = HashSet::new();
        active.insert(27); // BTCUSD has open position

        let base_order = |id: i64, pid: i64, stop_type: Option<&str>, reduce_only: Option<bool>, cid: Option<&str>| ExchangeOrder {
            id,
            user_id: None,
            product_id: pid,
            product_symbol: Some("AKEUSD".into()),
            side: "sell".into(),
            order_type: "market_order".into(),
            state: "pending".into(),
            size: 2.0,
            unfilled_size: 2.0,
            limit_price: None,
            stop_price: Some(0.0005208),
            average_fill_price: None,
            paid_commission: None,
            stop_order_type: stop_type.map(str::to_string),
            reduce_only,
            client_order_id: cid.map(str::to_string),
            created_at: None,
            updated_at: None,
        };

        // Flat AKEUSD (143333) with pending reduce_only SL -> ORPHAN (should cancel)
        let orphan_sl = base_order(1, 143333, Some("stop_loss_order"), Some(true), Some("sl-AKEUSD-1"));
        assert!(is_orphan_protective_order(&orphan_sl, &active));

        // Open BTCUSD (27) with pending SL -> NOT orphan (keep)
        let active_sl = base_order(2, 27, Some("stop_loss_order"), Some(true), Some("sl-BTCUSD-1"));
        assert!(!is_orphan_protective_order(&active_sl, &active));

        // Flat AKEUSD manual user limit entry order (reduce_only=false, no stop_order_type) -> NOT orphan (never touch)
        let manual_entry = base_order(3, 143333, None, Some(false), None);
        assert!(!is_orphan_protective_order(&manual_entry, &active));
    }
}
