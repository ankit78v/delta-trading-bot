use crate::communication::pb::{
    AlgoMode as ProtoAlgoMode, AnalyzeMarketRequest, BacktestRequest, PositionContext,
    SignalAction, StrategyConfig,
};
use crate::communication::StrategyGrpcClient;
use crate::config::{AlgoMode, AppConfig, Timeframe, TradingMode};
use crate::engine::execution::ExecutionEngine;
use crate::engine::market_data::MarketDataStore;
use crate::exchange::account::AccountManager;
use crate::exchange::authentication::DeltaCredentials;
use crate::exchange::positions::PositionSide;
use crate::exchange::rest::{DeltaRestClient, ProductSpec};
use crate::exchange::websocket::{DeltaWebSocketClient, WsMarketEvent};
use crate::risk::kill_switch::KillSwitch;
use crate::risk::risk_manager::{RiskManager, SignalCandidate};
use crate::storage::Storage;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch, RwLock};
use tracing::{error, info, warn};

pub async fn run_trading_system(cfg: AppConfig) -> anyhow::Result<()> {
    let required_tfs = cfg.all_required_timeframes();
    let exec_tfs = cfg.signal_execution_timeframes();
    let primary_tf = cfg.primary_execution_timeframe();

    info!("[INFO] Delta Trading Bot Starting");
    info!(
        mode = cfg.trading_mode.as_str(),
        algo_mode = cfg.algo_mode.as_str(),
        timeframes = ?cfg.trading_timeframes.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
        mtf_feeds = ?required_tfs.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
        risk_per_trade = cfg.risk_per_trade_pct,
        max_utilization = cfg.max_capital_utilization_pct,
        reserve_pct = cfg.reserve_balance_pct,
        max_positions = cfg.max_open_positions,
        max_leverage = cfg.max_leverage,
        min_confirmations = cfg.min_signal_confirmations,
        min_adx = cfg.min_adx,
        "[INFO] Environment Loaded | Algo Mode: {}",
        cfg.algo_mode.as_str()
    );

    // 1. Initialize SQLite storage
    let storage = Storage::connect_and_migrate(&cfg.database_url).await?;
    storage
        .record_lifecycle_event(
            "STARTUP",
            cfg.trading_mode.as_str(),
            &format!(
                "algo_mode={}, symbols={:?}, timeframes={:?}",
                cfg.algo_mode.as_str(),
                cfg.trading_symbols,
                cfg.trading_timeframes.iter().map(|t| t.as_str()).collect::<Vec<_>>()
            ),
        )
        .await?;

    // 2. Build REST client and validate exchange connectivity + products
    let creds = if cfg.delta_api_key.is_empty() || cfg.delta_api_secret.is_empty() {
        None
    } else {
        Some(DeltaCredentials::new(
            cfg.delta_api_key.expose(),
            cfg.delta_api_secret.expose(),
        ))
    };

    let rest = DeltaRestClient::new(&cfg.delta_base_url, creds.clone(), cfg.request_timeout_seconds)?;

    let all_products = rest
        .get_products()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to connect to Delta Exchange /v2/products: {e}"))?;
    info!("[INFO] Exchange API Connected");

    let mut configured_products: HashMap<String, ProductSpec> = HashMap::new();
    for sym in &cfg.trading_symbols {
        let found = all_products
            .iter()
            .find(|p| p.symbol.eq_ignore_ascii_case(sym))
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Configured symbol '{sym}' was not found among live products on Delta Exchange"
                )
            })?;
        info!(
            symbol = %found.symbol,
            product_id = found.id,
            contract_type = %found.contract_type,
            contract_value = found.effective_contract_value(),
            tick_size = found.effective_tick_size(),
            "Validated exchange contract specification"
        );
        configured_products.insert(found.symbol.clone(), found);
    }
    let products_arc = Arc::new(RwLock::new(configured_products));

    let primary_settling = products_arc
        .read()
        .await
        .values()
        .next()
        .map(|p| p.settling_symbol().to_string())
        .unwrap_or_else(|| "USD".to_string());

    // 3. Connect to Python Strategy Engine over gRPC
    let grpc = Arc::new(StrategyGrpcClient::new(
        cfg.grpc_endpoint(),
        cfg.grpc_timeout_seconds,
    ));
    let health = grpc.wait_until_healthy(30).await?;
    info!(
        service = %health.service_name,
        strategies = ?health.available_strategies,
        "[INFO] Python Strategy Engine Started"
    );

    // 4. Handle BACKTEST mode cleanly
    if cfg.trading_mode == TradingMode::Backtest {
        return run_backtest_mode(&cfg, &rest, &grpc, &products_arc, primary_tf, &required_tfs).await;
    }

    // 5. Fetch account balance at startup (mandatory in PAPER & LIVE)
    let account = AccountManager::new(
        rest.clone(),
        primary_settling.clone(),
        cfg.balance_stale_seconds as i64,
    );
    let initial_bal = account.sync_once().await.map_err(|e| {
        anyhow::anyhow!("Failed to fetch initial account balance from Delta Exchange: {e}")
    })?;
    storage
        .record_balance_snapshot(cfg.trading_mode.as_str(), &initial_bal)
        .await?;

    info!("[INFO] Account Balance Retrieved");
    info!(
        available_balance = initial_bal.available_balance,
        asset = %initial_bal.asset_symbol,
        "[INFO] Available Balance: {} {}",
        initial_bal.available_balance,
        initial_bal.asset_symbol
    );

    // 6. Initialize Risk Manager & Kill Switch
    let kill_switch = KillSwitch::new(cfg.enable_emergency_kill_switch, cfg.kill_switch_file.clone());
    let risk = Arc::new(
        RiskManager::initialize(
            cfg.clone(),
            storage.clone(),
            kill_switch.clone(),
            initial_bal.account_equity,
        )
        .await?,
    );

    // 7. Initialize Execution Engine & Reconcile Open Positions
    let execution = Arc::new(ExecutionEngine::new(
        cfg.clone(),
        rest.clone(),
        account.clone(),
        Arc::clone(&risk),
        storage.clone(),
        Arc::clone(&products_arc),
    ));
    let rec = execution.reconcile_on_startup().await?;
    info!(
        adopted = rec.adopted_exchange_positions,
        orphan_closed = rec.orphan_local_trades_closed,
        "[INFO] Position Reconciliation Complete"
    );
    info!("[INFO] Rust Execution Engine Started");

    // 8. Seed historical candles across all symbols and required MTF timeframes
    let market_data = Arc::new(RwLock::new(MarketDataStore::new(
        primary_tf,
        cfg.candle_history_limit,
    )));
    for sym in &cfg.trading_symbols {
        for &tf in &required_tfs {
            let seeded = market_data
                .write()
                .await
                .seed_symbol_history(&rest, sym, tf, cfg.candle_history_limit)
                .await?;
            info!(symbol = %sym, candles = seeded, timeframe = tf.as_str(), "Seeded historical candles");
        }
    }

    // 9. Spawn separate Public Market Data WS & Private Authenticated Account WS
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (ws_tx, mut ws_rx) = mpsc::channel::<WsMarketEvent>(1024);
    let public_ws = DeltaWebSocketClient::new_public(
        &cfg.delta_public_ws_url,
        cfg.trading_symbols.clone(),
        required_tfs.clone(),
        cfg.market_data_stale_seconds as i64,
    );
    let ws_last_msg = public_ws.last_message_tracker();
    let ws_handle = tokio::spawn(public_ws.run(ws_tx.clone(), shutdown_rx.clone()));

    let private_ws_handle = if cfg.trading_mode == TradingMode::Live {
        creds.map(|c| {
            let pws = DeltaWebSocketClient::new_private(
                &cfg.delta_ws_url,
                c,
                cfg.market_data_stale_seconds as i64,
            );
            tokio::spawn(pws.run(ws_tx.clone(), shutdown_rx.clone()))
        })
    } else {
        None
    };

    // 10. Spawn periodic balance refresh task
    let bal_handle = {
        let cfg_b = cfg.clone();
        let account_b = account.clone();
        let risk_b = Arc::clone(&risk);
        let storage_b = storage.clone();
        let mut sd = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(cfg_b.balance_refresh_seconds));
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = sd.changed() => {
                        if *sd.borrow() { break; }
                    }
                    _ = ticker.tick() => {
                        if cfg_b.trading_mode == TradingMode::Live || cfg_b.auto_fetch_balance {
                            match account_b.sync_once().await {
                                Ok(snap) => {
                                    risk_b.set_exchange_outage(None).await;
                                    let _ = risk_b.refresh_day_and_equity(snap.account_equity).await;
                                    if cfg_b.trading_mode == TradingMode::Live {
                                        let _ = storage_b.record_balance_snapshot("LIVE", &snap).await;
                                    }
                                }
                                Err(e) => {
                                    let _ = storage_b.record_api_error("/v2/wallet/balances", None, &e.to_string()).await;
                                    if cfg_b.trading_mode == TradingMode::Live {
                                        risk_b.set_exchange_outage(Some(format!("balance sync failed: {e}"))).await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        })
    };

    // 11. Spawn live position reconciliation & kill-switch watchdog
    let watchdog_handle = {
        let exec_w = Arc::clone(&execution);
        let risk_w = Arc::clone(&risk);
        let storage_w = storage.clone();
        let mut sd = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(5));
            loop {
                tokio::select! {
                    _ = sd.changed() => {
                        if *sd.borrow() { break; }
                    }
                    _ = ticker.tick() => {
                        if risk_w.kill_switch().is_triggered() {
                            let reason = risk_w.kill_switch().reason().unwrap_or_else(|| "kill switch active".into());
                            warn!(reason = %reason, "Kill switch watchdog closing managed positions");
                            if let Err(e) = exec_w.emergency_close_all(&reason).await {
                                error!(error = %e, "Failed during emergency position close");
                            }
                        }
                        if let Err(e) = exec_w.sync_live_positions_with_exchange().await {
                            let _ = storage_w.record_api_error("/v2/positions/margined", None, &e.to_string()).await;
                        }
                    }
                }
            }
        })
    };

    info!("[INFO] Strategy Monitoring Active");
    info!("[INFO] Trading Mode: {}", cfg.trading_mode.as_str());

    // 12. Main event loop
    loop {
        tokio::select! {
            _ = shutdown_signal() => {
                info!("Graceful shutdown signal received; preserving open positions and protective orders");
                let _ = shutdown_tx.send(true);
                break;
            }
            maybe_evt = ws_rx.recv() => {
                let Some(evt) = maybe_evt else {
                    warn!("WebSocket event channel closed");
                    break;
                };
                match evt {
                    WsMarketEvent::Connected => {
                        risk.set_exchange_outage(None).await;
                    }
                    WsMarketEvent::Disconnected(reason) => {
                        warn!(reason = %reason, "WebSocket disconnected; waiting for reconnect");
                    }
                    WsMarketEvent::TickerUpdate { symbol, mark_price, last_price, spot_price } => {
                        if let Some(px) = mark_price.or(last_price).or(spot_price) {
                            market_data.write().await.on_ticker_price(&symbol, px);
                            if let Err(e) = execution.on_price_tick(&symbol, px).await {
                                error!(symbol = %symbol, error = %e, "Position monitor tick error");
                            }
                        }
                    }
                    WsMarketEvent::CandleUpdate { symbol, timeframe, candle } => {
                        let Ok(tf) = Timeframe::parse(&timeframe) else {
                            continue;
                        };
                        let price = candle.close;
                        let closed_ts = market_data.write().await.on_ws_candle(&symbol, tf, candle);
                        if tf == primary_tf {
                            if let Err(e) = execution.on_price_tick(&symbol, price).await {
                                error!(symbol = %symbol, error = %e, "Position monitor candle error");
                            }
                        }

                        if let Some(ts) = closed_ts {
                            if exec_tfs.contains(&tf) {
                                let strategy_cfg = build_proto_strategy_config_for_tf(&cfg, tf);
                                handle_closed_candle(
                                    &cfg,
                                    &symbol,
                                    tf,
                                    &required_tfs,
                                    ts,
                                    &strategy_cfg,
                                    &market_data,
                                    &products_arc,
                                    &account,
                                    &risk,
                                    &execution,
                                    &grpc,
                                    &storage,
                                    &ws_last_msg,
                                ).await;
                            }
                        }
                    }
                    WsMarketEvent::OrderUpdate { .. } | WsMarketEvent::PositionUpdate { .. } => {
                        if let Err(e) = execution.sync_live_positions_with_exchange().await {
                            warn!(error = %e, "Failed to sync private WS position/order update");
                        }
                    }
                }
            }
        }
    }

    let _ = tokio::time::timeout(Duration::from_secs(5), ws_handle).await;
    if let Some(ph) = private_ws_handle {
        let _ = tokio::time::timeout(Duration::from_secs(5), ph).await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), bal_handle).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), watchdog_handle).await;

    storage
        .record_lifecycle_event("SHUTDOWN", cfg.trading_mode.as_str(), "graceful shutdown completed")
        .await
        .ok();
    info!("[INFO] Delta Trading Bot Stopped Safely");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_closed_candle(
    cfg: &AppConfig,
    symbol: &str,
    tf: Timeframe,
    required_tfs: &[Timeframe],
    closed_ts: i64,
    strategy_cfg: &StrategyConfig,
    market_data: &Arc<RwLock<MarketDataStore>>,
    products_arc: &Arc<RwLock<HashMap<String, ProductSpec>>>,
    account: &AccountManager,
    risk: &Arc<RiskManager>,
    execution: &Arc<ExecutionEngine>,
    grpc: &Arc<StrategyGrpcClient>,
    storage: &Storage,
    ws_last_msg: &Arc<std::sync::atomic::AtomicI64>,
) {
    // Atomic per-symbol entry lock prevents concurrent 5M/15M or async race conditions
    let _sym_lock = execution.acquire_symbol_lock(symbol).await;

    let product = match products_arc.read().await.get(symbol).cloned() {
        Some(p) => p,
        None => return,
    };

    let (candles, mtf_series) = {
        let store = market_data.read().await;
        let main_bars = if cfg.use_closed_candles_only {
            store.closed_candles_for(symbol, tf)
        } else {
            store.all_candles_for(symbol, tf)
        };
        let mtf = store.mtf_series_for(symbol, required_tfs, cfg.use_closed_candles_only);
        (main_bars, mtf)
    };

    if candles.len() < 60 {
        return;
    }

    let existing_pos = execution.position_for_symbol(symbol).await;
    let pos_ctx = match &existing_pos {
        Some(p) => PositionContext {
            has_open_position: true,
            side: p.side.as_str().to_string(),
            size: p.size as f64,
            entry_price: p.entry_price,
            unrealized_pnl: p.unrealized_pnl,
        },
        None => PositionContext::default(),
    };

    let mut strategy_cfg = strategy_cfg.clone();
    strategy_cfg.fee_rate = product.effective_taker_fee(cfg.taker_fee_rate);

    let req = AnalyzeMarketRequest {
        symbol: symbol.to_string(),
        product_id: product.id,
        timeframe: tf.as_str().to_string(),
        candles,
        position: Some(pos_ctx),
        config: Some(strategy_cfg),
        tick_size: product.effective_tick_size(),
        mtf_series,
    };

    let resp = match grpc.analyze_market(req).await {
        Ok(r) => r,
        Err(e) => {
            error!(symbol = %symbol, timeframe = tf.as_str(), error = %e, "Python Strategy Engine gRPC AnalyzeMarket failed");
            let _ = storage
                .record_system_event("grpc_client", "ERROR", &e.to_string())
                .await;
            return;
        }
    };

    let action = SignalAction::try_from(resp.action).unwrap_or(SignalAction::Hold);
    if action == SignalAction::Hold || resp.duplicate_suppressed {
        return;
    }

    let side = match action {
        SignalAction::Buy => PositionSide::Long,
        SignalAction::Sell => PositionSide::Short,
        _ => return,
    };

    info!(
        symbol = %symbol,
        timeframe = tf.as_str(),
        action = ?action,
        candle_ts = closed_ts,
        strategy = %resp.selected_strategy,
        confirmations = format!("{}/{}", resp.confirmations_met, resp.confirmations_total),
        net_rr = resp.net_risk_reward_ratio,
        ai_note = %resp.ai_baseline_note,
        "[SIGNAL] {} {} ({})",
        symbol,
        if side == PositionSide::Long { "BUY" } else { "SELL" },
        tf.as_str()
    );

    let atr = resp.indicators.as_ref().map(|i| i.atr_14).unwrap_or(0.0);
    let raw_rr = if resp.risk_reward_ratio > 0.0 {
        resp.risk_reward_ratio
    } else {
        resp.net_risk_reward_ratio
    };
    let effective_rr = if resp.net_risk_reward_ratio > 0.0 {
        resp.net_risk_reward_ratio
    } else {
        resp.risk_reward_ratio
    };
    let size_mult = if resp.position_size_multiplier > 0.0 {
        resp.position_size_multiplier.clamp(0.1, 1.0)
    } else {
        1.0
    };

    let candidate = SignalCandidate {
        signal_id: resp.signal_id.clone(),
        symbol: symbol.to_string(),
        side,
        entry_price: resp.entry_price,
        stop_loss: resp.stop_loss_price,
        take_profit: resp.take_profit_price,
        risk_reward_ratio: raw_rr,
        atr,
        size_multiplier: size_mult,
        net_risk_reward_ratio: (resp.net_risk_reward_ratio > 0.0)
            .then_some(resp.net_risk_reward_ratio),
    };

    let settling = product.settling_symbol();
    let fresh_res = account.require_fresh_balance(settling).await;
    let (balance_opt, fresh_err) = match fresh_res {
        Ok(b) => (Some(b), None),
        Err(e) => (None, Some(e)),
    };

    let last_ws = ws_last_msg.load(Ordering::Relaxed);
    let market_age = if last_ws > 0 {
        Some((chrono::Utc::now().timestamp() - last_ws).max(0))
    } else {
        market_data.read().await.market_data_age_secs(symbol)
    };

    let open_map = execution.open_positions_snapshot().await;
    match risk
        .validate_signal(
            &candidate,
            &product,
            balance_opt.as_ref(),
            fresh_err.as_deref(),
            market_age,
            &open_map,
        )
        .await
    {
        Ok(approval) => {
            let idem_key = format!(
                "{}:{}:{}:{}",
                symbol,
                tf.as_str(),
                closed_ts,
                side.as_str()
            );
            let claimed = storage
                .try_claim_idempotency_key(&idem_key, symbol, tf.as_str(), closed_ts, side.as_str())
                .await
                .unwrap_or(false);
            if !claimed {
                warn!(symbol = %symbol, idem_key = %idem_key, "Persistent idempotency guard blocked duplicate entry");
                return;
            }

            let _ = storage
                .record_signal(
                    &resp.signal_id,
                    symbol,
                    &resp.timeframe,
                    resp.candle_timestamp,
                    if side == PositionSide::Long { "BUY" } else { "SELL" },
                    resp.confidence,
                    resp.entry_price,
                    resp.stop_loss_price,
                    resp.take_profit_price,
                    effective_rr,
                    resp.confirmations_met,
                    &resp.reason,
                    true,
                    None,
                )
                .await;

            if let Err(e) = execution
                .execute_approved_entry(&candidate, &approval, &product)
                .await
            {
                error!(symbol = %symbol, error = %e, "Order execution failed");
            }
        }
        Err(rej) => {
            risk.log_rejection(symbol, &rej).await;
            let _ = storage
                .record_signal(
                    &resp.signal_id,
                    symbol,
                    &resp.timeframe,
                    resp.candle_timestamp,
                    if side == PositionSide::Long { "BUY" } else { "SELL" },
                    resp.confidence,
                    resp.entry_price,
                    resp.stop_loss_price,
                    resp.take_profit_price,
                    effective_rr,
                    resp.confirmations_met,
                    &resp.reason,
                    false,
                    Some(&rej.to_string()),
                )
                .await;
        }
    }
}

async fn run_backtest_mode(
    cfg: &AppConfig,
    rest: &DeltaRestClient,
    grpc: &StrategyGrpcClient,
    products_arc: &Arc<RwLock<HashMap<String, ProductSpec>>>,
    primary_tf: Timeframe,
    required_tfs: &[Timeframe],
) -> anyhow::Result<()> {
    info!("[INFO] Trading Mode: BACKTEST");
    let mut store = MarketDataStore::new(primary_tf, cfg.backtest_candles.max(300));
    let strategy_cfg = build_proto_strategy_config(cfg);

    for sym in &cfg.trading_symbols {
        let mut count = 0usize;
        for &tf in required_tfs {
            let n = store
                .seed_symbol_history(rest, sym, tf, cfg.backtest_candles)
                .await?;
            if tf == primary_tf {
                count = n;
            }
        }
        let candles = store.closed_candles_for(sym, primary_tf);
        let mtf_series = store.mtf_series_for(sym, required_tfs, true);
        let contract_value = products_arc
            .read()
            .await
            .get(sym)
            .map(|p| p.effective_contract_value())
            .unwrap_or(0.001);

        info!(symbol = %sym, timeframe = primary_tf.as_str(), fetched = count, closed = candles.len(), "Running out-of-sample MTF backtest");

        let resp = grpc
            .run_backtest(BacktestRequest {
                symbol: sym.clone(),
                timeframe: primary_tf.as_str().to_string(),
                candles,
                config: Some(strategy_cfg.clone()),
                initial_capital: cfg.backtest_initial_capital,
                risk_per_trade_pct: cfg.risk_per_trade_pct,
                fee_rate: cfg.taker_fee_rate,
                slippage_bps: cfg.estimated_slippage_bps,
                train_ratio: cfg.backtest_train_ratio,
                enable_trailing_stop: cfg.trailing_stop_enabled,
                enable_break_even: cfg.break_even_enabled,
                contract_value,
                max_capital_utilization_pct: cfg.max_capital_utilization_pct,
                mtf_series,
                funding_rate_bps: cfg.funding_rate_bps,
            })
            .await?;

        println!("\n{}", resp.summary_report);
    }

    Ok(())
}

pub fn build_proto_strategy_config(cfg: &AppConfig) -> StrategyConfig {
    build_proto_strategy_config_for_tf(cfg, cfg.primary_execution_timeframe())
}

pub fn build_proto_strategy_config_for_tf(cfg: &AppConfig, tf: Timeframe) -> StrategyConfig {
    let proto_algo_mode = match cfg.algo_mode {
        AlgoMode::Low => ProtoAlgoMode::Low as i32,
        AlgoMode::Medium => ProtoAlgoMode::Medium as i32,
        AlgoMode::High => ProtoAlgoMode::High as i32,
        AlgoMode::MaxHigh => ProtoAlgoMode::MaxHigh as i32,
        AlgoMode::UltraHigh => ProtoAlgoMode::UltraHigh as i32,
        AlgoMode::AutoSelect => ProtoAlgoMode::AutoSelect as i32,
    };

    StrategyConfig {
        strategy_name: cfg.strategy_name.clone(),
        timeframe: tf.as_str().to_string(),
        use_closed_candles_only: cfg.use_closed_candles_only,
        min_confirmations: cfg.min_signal_confirmations,
        rsi_buy_min: cfg.rsi_buy_min,
        rsi_buy_max: cfg.rsi_buy_max,
        rsi_sell_min: cfg.rsi_sell_min,
        rsi_sell_max: cfg.rsi_sell_max,
        min_volume_ratio: cfg.min_volume_ratio,
        atr_sl_multiplier: cfg.atr_sl_multiplier,
        atr_tp_multiplier: cfg.atr_tp_multiplier,
        min_risk_reward: cfg.min_risk_reward,
        algo_mode: proto_algo_mode,
        min_adx: cfg.min_adx,
        cooldown_candles: cfg.cooldown_candles,
        require_primary_trend: cfg.require_primary_trend,
        fee_rate: cfg.taker_fee_rate,
        slippage_bps: cfg.estimated_slippage_bps,
        funding_rate_bps: cfg.funding_rate_bps,
        enable_ai_assist: cfg.enable_ai_assist,
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
            sigterm.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
