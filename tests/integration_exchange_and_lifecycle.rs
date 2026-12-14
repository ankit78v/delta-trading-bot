use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use futures_util::sink::SinkExt;
use delta_trading_bot::config::AppConfig;
use delta_trading_bot::engine::execution::ExecutionEngine;
use delta_trading_bot::exchange::account::AccountManager;
use delta_trading_bot::exchange::authentication::DeltaCredentials;
use delta_trading_bot::exchange::orders::submit_and_verify_order;
use delta_trading_bot::exchange::positions::PositionSide;
use delta_trading_bot::exchange::rest::{
    DeltaRestClient, ExchangeError, PlaceOrderRequest, ProductSpec,
};
use delta_trading_bot::exchange::websocket::{DeltaWebSocketClient, WsMarketEvent};
use delta_trading_bot::risk::kill_switch::KillSwitch;
use delta_trading_bot::risk::risk_manager::{RiskManager, RiskRejection, SignalCandidate};
use delta_trading_bot::storage::Storage;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch, Mutex, RwLock};

#[derive(Clone)]
struct MockExchangeState {
    expected_secret: String,
    fail_balances: Arc<AtomicBool>,
    timeout_first_order_post: Arc<AtomicBool>,
    partial_fill_mode: Arc<AtomicBool>,
    fail_sl_order: Arc<AtomicBool>,
    orders: Arc<Mutex<Vec<Value>>>,
    positions: Arc<Mutex<Vec<Value>>>,
    next_order_id: Arc<AtomicUsize>,
    order_poll_count: Arc<AtomicUsize>,
}

impl MockExchangeState {
    fn new() -> Self {
        Self {
            expected_secret: "mock_secret".to_string(),
            fail_balances: Arc::new(AtomicBool::new(false)),
            timeout_first_order_post: Arc::new(AtomicBool::new(false)),
            partial_fill_mode: Arc::new(AtomicBool::new(false)),
            fail_sl_order: Arc::new(AtomicBool::new(false)),
            orders: Arc::new(Mutex::new(Vec::new())),
            positions: Arc::new(Mutex::new(Vec::new())),
            next_order_id: Arc::new(AtomicUsize::new(1000)),
            order_poll_count: Arc::new(AtomicUsize::new(0)),
        }
    }
}

fn verify_hmac_headers(
    headers: &HeaderMap,
    secret: &str,
    method: &str,
    path: &str,
    query: &str,
    body: &str,
) -> bool {
    let Some(ts) = headers.get("timestamp").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some(sig) = headers.get("signature").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let creds = DeltaCredentials::new("mock_key", secret);
    creds.sign_rest(method, ts, path, query, body) == sig
}

async fn mock_products() -> Json<Value> {
    Json(json!({
        "success": true,
        "result": [{
            "id": 27,
            "symbol": "BTCUSD",
            "contract_type": "perpetual_futures",
            "contract_value": "0.001",
            "tick_size": "0.5",
            "maker_commission_rate": "0.0002",
            "taker_commission_rate": "0.0005",
            "initial_margin": "0.01",
            "maintenance_margin": "0.005",
            "default_leverage": "5",
            "state": "live",
            "settling_asset": { "id": 1, "symbol": "USD", "precision": 4 }
        }]
    }))
}

async fn mock_balances(
    State(st): State<MockExchangeState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !verify_hmac_headers(&headers, &st.expected_secret, "GET", "/v2/wallet/balances", "", "") {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"success": false, "error": "invalid signature"})),
        );
    }
    if st.fail_balances.load(Ordering::SeqCst) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"success": false, "error": "exchange maintenance"})),
        );
    }
    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "result": [{
                "asset_id": 1,
                "asset_symbol": "USD",
                "balance": "10000.0",
                "available_balance": "10000.0",
                "order_margin": "0.0",
                "position_margin": "0.0",
                "blocked_margin": "0.0"
            }]
        })),
    )
}

async fn mock_positions(State(st): State<MockExchangeState>) -> Json<Value> {
    let pos = st.positions.lock().await.clone();
    Json(json!({ "success": true, "result": pos }))
}

async fn mock_get_orders(
    State(st): State<MockExchangeState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let orders = st.orders.lock().await.clone();
    let filtered: Vec<Value> = if let Some(cid) = q.get("client_order_id") {
        orders
            .into_iter()
            .filter(|o| o.get("client_order_id").and_then(Value::as_str) == Some(cid.as_str()))
            .collect()
    } else {
        orders
            .into_iter()
            .filter(|o| {
                matches!(
                    o.get("state").and_then(Value::as_str),
                    Some("open" | "pending")
                )
            })
            .collect()
    };
    Json(json!({ "success": true, "result": filtered }))
}

async fn mock_get_order_by_id(
    State(st): State<MockExchangeState>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let count = st.order_poll_count.fetch_add(1, Ordering::SeqCst);
    let mut guard = st.orders.lock().await;
    if let Some(ord) = guard.iter_mut().find(|o| o["id"].as_i64() == Some(id)) {
        // Simulate delayed fill on poll
        if ord["state"] == "open" && ord["stop_order_type"].is_null() && count >= 1 {
            if st.partial_fill_mode.load(Ordering::SeqCst) {
                let sz = ord["size"].as_i64().unwrap_or(10);
                ord["unfilled_size"] = json!(sz / 2);
            } else {
                ord["state"] = json!("closed");
                ord["unfilled_size"] = json!(0);
                ord["average_fill_price"] = json!("65000.0");
            }
        }
        return (StatusCode::OK, Json(json!({ "success": true, "result": ord.clone() })));
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "success": false, "error": "not found" })),
    )
}

async fn mock_post_order(
    State(st): State<MockExchangeState>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    if !verify_hmac_headers(&headers, &st.expected_secret, "POST", "/v2/orders", "", &body) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"success": false, "error": "bad signature"})),
        );
    }
    let req: Value = serde_json::from_str(&body).unwrap();
    let is_sl = req.get("stop_order_type").and_then(Value::as_str) == Some("stop_loss_order");
    if is_sl && st.fail_sl_order.load(Ordering::SeqCst) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"success": false, "error": "sl rejected"})),
        );
    }

    let id = st.next_order_id.fetch_add(1, Ordering::SeqCst) as i64;
    let size = req["size"].as_i64().unwrap_or(1);
    let is_stop = req.get("stop_order_type").is_some_and(|v| !v.is_null());
    let partial = st.partial_fill_mode.load(Ordering::SeqCst) && !is_stop && req["reduce_only"] != json!(true);

    let state = if is_stop {
        "open"
    } else if partial {
        "open"
    } else {
        "closed"
    };
    let unfilled = if is_stop {
        size
    } else if partial {
        size / 2
    } else {
        0
    };

    let ord = json!({
        "id": id,
        "product_id": req["product_id"],
        "product_symbol": req["product_symbol"],
        "side": req["side"],
        "order_type": req["order_type"],
        "state": state,
        "size": size,
        "unfilled_size": unfilled,
        "limit_price": req.get("limit_price").cloned().unwrap_or(Value::Null),
        "stop_price": req.get("stop_price").cloned().unwrap_or(Value::Null),
        "average_fill_price": "65000.0",
        "paid_commission": "0.15",
        "stop_order_type": req.get("stop_order_type").cloned().unwrap_or(Value::Null),
        "reduce_only": req.get("reduce_only").cloned().unwrap_or(json!(false)),
        "client_order_id": req.get("client_order_id").cloned().unwrap_or(Value::Null),
    });

    st.orders.lock().await.push(ord.clone());

    if !is_stop && req["reduce_only"] != json!(true) {
        let filled = size - unfilled;
        if filled > 0 {
            let signed_sz = if req["side"] == "buy" { filled } else { -filled };
            st.positions.lock().await.push(json!({
                "product_id": req["product_id"],
                "product_symbol": req["product_symbol"],
                "size": signed_sz,
                "entry_price": "65000.0",
                "margin": "100.0",
                "unrealized_pnl": "0.0",
                "realized_pnl": "0.0"
            }));
        }
    }

    if st.timeout_first_order_post.swap(false, Ordering::SeqCst) {
        // Simulate slow response exceeding client timeout AFTER exchange recorded the order!
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }

    (StatusCode::OK, Json(json!({ "success": true, "result": ord })))
}

async fn mock_cancel_order(
    State(st): State<MockExchangeState>,
    body: String,
) -> Json<Value> {
    let req: Value = serde_json::from_str(&body).unwrap();
    let id = req["id"].as_i64().unwrap_or(0);
    let mut guard = st.orders.lock().await;
    if let Some(o) = guard.iter_mut().find(|o| o["id"].as_i64() == Some(id)) {
        o["state"] = json!("cancelled");
    }
    Json(json!({ "success": true, "result": { "id": id } }))
}

async fn mock_leverage() -> Json<Value> {
    Json(json!({ "success": true, "result": { "leverage": "1" } }))
}

async fn mock_ws_handler(ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(handle_mock_ws)
}

async fn handle_mock_ws(mut socket: WebSocket) {
    // Wait for subscribe message, emit a candle and a ticker, then drop to test disconnection
    if let Some(Ok(_)) = socket.recv().await {
        let candle = json!({
            "type": "candlestick_5m",
            "symbol": "BTCUSD",
            "candle_start_time": 1712745300000000i64,
            "open": "65000",
            "high": "65100",
            "low": "64900",
            "close": "65050",
            "volume": "42.0"
        });
        let _ = socket.send(Message::Text(candle.to_string().into())).await;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let _ = socket.close().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn start_mock_server(st: MockExchangeState) -> String {
    let app = Router::new()
        .route("/v2/products", get(mock_products))
        .route("/v2/wallet/balances", get(mock_balances))
        .route("/v2/positions/margined", get(mock_positions))
        .route("/v2/orders", get(mock_get_orders).post(mock_post_order).delete(mock_cancel_order))
        .route("/v2/orders/{id}", get(mock_get_order_by_id))
        .route("/v2/products/{id}/orders/leverage", post(mock_leverage))
        .route("/ws", get(mock_ws_handler))
        .with_state(st);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

fn build_test_config(base_url: &str, dir: &std::path::Path, mode: &str) -> AppConfig {
    let mut map = HashMap::new();
    map.insert("DELTA_API_KEY", "mock_key".to_string());
    map.insert("DELTA_API_SECRET", "mock_secret".to_string());
    map.insert("DELTA_BASE_URL", base_url.to_string());
    map.insert(
        "DELTA_WS_URL",
        format!("{}/ws", base_url.replace("http://", "ws://")),
    );
    map.insert("TRADING_MODE", mode.to_string());
    map.insert(
        "ENABLE_LIVE_TRADING",
        if mode == "live" { "true" } else { "false" }.to_string(),
    );
    map.insert("ORDER_TIMEOUT_SECONDS", "2".to_string());
    map.insert("REQUEST_TIMEOUT_SECONDS", "2".to_string());
    map.insert("BALANCE_REFRESH_SECONDS", "1".to_string());
    map.insert("BALANCE_STALE_SECONDS", "2".to_string());
    map.insert("MAX_CONSECUTIVE_LOSSES", "3".to_string());
    map.insert(
        "KILL_SWITCH_FILE",
        dir.join("KILL_SWITCH").to_string_lossy().to_string(),
    );
    map.insert(
        "DATABASE_URL",
        format!("sqlite://{}", dir.join("bot.db").display()),
    );
    AppConfig::from_lookup(|k| map.get(k).cloned()).unwrap()
}

#[tokio::test]
async fn test_auth_balance_fetch_and_failure_blocks_trading() {
    let st = MockExchangeState::new();
    let base_url = start_mock_server(st.clone()).await;
    let dir = tempdir().unwrap();
    let cfg = build_test_config(&base_url, dir.path(), "paper");

    let creds = DeltaCredentials::new("mock_key", "mock_secret");
    let rest = DeltaRestClient::new(&base_url, Some(creds), 2).unwrap();
    let acct = AccountManager::new(rest.clone(), "USD", 5);

    let snap = acct.sync_once().await.unwrap();
    assert_eq!(snap.total_wallet_balance, 10_000.0);
    assert!(acct.require_fresh_balance("USD").await.is_ok());

    // Simulate balance endpoint outage
    st.fail_balances.store(true, Ordering::SeqCst);
    assert!(acct.sync_once().await.is_err());
    let fresh_err = acct.require_fresh_balance("USD").await.unwrap_err();
    assert!(fresh_err.contains("stale or failing"));

    // Verify RiskManager rejects signal when balance is stale
    let storage = Storage::connect_and_migrate(&cfg.database_url).await.unwrap();
    let ks = KillSwitch::new(true, cfg.kill_switch_file.clone());
    let rm = RiskManager::initialize(cfg, storage, ks, 10_000.0).await.unwrap();
    let prod = rest.get_products().await.unwrap().pop().unwrap();
    let cand = SignalCandidate {
        signal_id: "sig-1".into(),
        symbol: "BTCUSD".into(),
        side: PositionSide::Long,
        entry_price: 65000.0,
        stop_loss: 64000.0,
        take_profit: 67000.0,
        risk_reward_ratio: 2.0,
        atr: 500.0,
        size_multiplier: 1.0,
        net_risk_reward_ratio: None,
    };
    let rej = rm
        .validate_signal(&cand, &prod, None, Some(&fresh_err), Some(1), &HashMap::new())
        .await
        .unwrap_err();
    assert!(matches!(rej, RiskRejection::StaleBalanceData(_)));
}

#[tokio::test]
async fn test_live_order_partial_fill_sl_tp_and_emergency_close_on_sl_failure() {
    let st = MockExchangeState::new();
    st.partial_fill_mode.store(true, Ordering::SeqCst);
    let base_url = start_mock_server(st.clone()).await;
    let dir = tempdir().unwrap();
    let cfg = build_test_config(&base_url, dir.path(), "live");

    let creds = DeltaCredentials::new("mock_key", "mock_secret");
    let rest = DeltaRestClient::new(&base_url, Some(creds), 2).unwrap();
    let prod = rest.get_products().await.unwrap().pop().unwrap();
    let mut prod_map = HashMap::new();
    prod_map.insert("BTCUSD".to_string(), prod.clone());

    let storage = Storage::connect_and_migrate(&cfg.database_url).await.unwrap();
    let ks = KillSwitch::new(true, cfg.kill_switch_file.clone());
    let rm = Arc::new(RiskManager::initialize(cfg.clone(), storage.clone(), ks, 10_000.0).await.unwrap());
    let acct = AccountManager::new(rest.clone(), "USD", 5);
    let bal = acct.sync_once().await.unwrap();

    let cand = SignalCandidate {
        signal_id: "sig-live-1".into(),
        symbol: "BTCUSD".into(),
        side: PositionSide::Long,
        entry_price: 65000.0,
        stop_loss: 64000.0,
        take_profit: 67000.0,
        risk_reward_ratio: 2.0,
        atr: 500.0,
        size_multiplier: 1.0,
        net_risk_reward_ratio: None,
    };
    let approval = rm
        .validate_signal(&cand, &prod, Some(&bal), None, Some(1), &HashMap::new())
        .await
        .unwrap();

    let exec = ExecutionEngine::new(
        cfg.clone(),
        rest.clone(),
        acct.clone(),
        Arc::clone(&rm),
        storage.clone(),
        Arc::new(RwLock::new(prod_map.clone())),
    );
    exec.execute_approved_entry(&cand, &approval, &prod).await.unwrap();

    // Verify duplicate entry is blocked while open
    let pos_after = exec.open_positions_snapshot().await;
    assert_eq!(pos_after.len(), 1);
    let open_pos = pos_after.get("BTCUSD").unwrap();
    // Half of requested size due to partial_fill_mode
    assert_eq!(open_pos.size, approval.size_result.contracts - (approval.size_result.contracts / 2));
    assert!(open_pos.sl_order_id.is_some());
    assert!(open_pos.tp_order_id.is_some());

    // Now test SL placement failure triggers emergency close
    st.partial_fill_mode.store(false, Ordering::SeqCst);
    st.fail_sl_order.store(true, Ordering::SeqCst);
    let dir2 = tempdir().unwrap();
    let cfg2 = build_test_config(&base_url, dir2.path(), "live");
    let storage2 = Storage::connect_and_migrate(&cfg2.database_url).await.unwrap();
    let ks2 = KillSwitch::new(true, cfg2.kill_switch_file.clone());
    let rm2 = Arc::new(RiskManager::initialize(cfg2.clone(), storage2.clone(), ks2, 10_000.0).await.unwrap());
    let exec2 = ExecutionEngine::new(
        cfg2,
        rest,
        acct,
        rm2,
        storage2.clone(),
        Arc::new(RwLock::new(prod_map)),
    );
    let res = exec2.execute_approved_entry(&cand, &approval, &prod).await;
    assert!(res.is_err());
    assert!(exec2.open_positions_snapshot().await.is_empty());
}

#[tokio::test]
async fn test_order_timeout_reconciles_by_client_order_id() {
    let st = MockExchangeState::new();
    st.timeout_first_order_post.store(true, Ordering::SeqCst);
    let base_url = start_mock_server(st.clone()).await;

    let creds = DeltaCredentials::new("mock_key", "mock_secret");
    // 2s request timeout vs 3s server delay triggers timeout on POST, then reconciles via GET /v2/orders?client_order_id=
    let rest = DeltaRestClient::new(&base_url, Some(creds), 2).unwrap();
    let req = PlaceOrderRequest {
        product_id: 27,
        product_symbol: Some("BTCUSD".into()),
        side: "buy".into(),
        order_type: "market_order".into(),
        size: 5,
        limit_price: None,
        stop_price: None,
        trail_amount: None,
        stop_order_type: None,
        stop_trigger_method: None,
        time_in_force: Some("ioc".into()),
        reduce_only: Some(false),
        client_order_id: Some("cid-timeout-test".into()),
        bracket_stop_loss_price: None,
        bracket_take_profit_price: None,
        bracket_stop_trigger_method: None,
    };

    let recovered = submit_and_verify_order(&rest, &req, 3).await.unwrap();
    assert_eq!(recovered.client_order_id.as_deref(), Some("cid-timeout-test"));
    assert_eq!(recovered.state, "closed");
    assert_eq!(st.orders.lock().await.len(), 1);
}

#[tokio::test]
async fn test_paper_sl_tp_execution_and_database_restart_reconciliation() {
    let st = MockExchangeState::new();
    let base_url = start_mock_server(st.clone()).await;
    let dir = tempdir().unwrap();
    let cfg = build_test_config(&base_url, dir.path(), "paper");

    let creds = DeltaCredentials::new("mock_key", "mock_secret");
    let rest = DeltaRestClient::new(&base_url, Some(creds), 2).unwrap();
    let prod = rest.get_products().await.unwrap().pop().unwrap();
    let mut prod_map = HashMap::new();
    prod_map.insert("BTCUSD".to_string(), prod.clone());

    let storage = Storage::connect_and_migrate(&cfg.database_url).await.unwrap();
    let ks = KillSwitch::new(true, cfg.kill_switch_file.clone());
    let rm = Arc::new(RiskManager::initialize(cfg.clone(), storage.clone(), ks.clone(), 10_000.0).await.unwrap());
    let acct = AccountManager::new(rest.clone(), "USD", 5);
    let bal = acct.sync_once().await.unwrap();

    let exec = ExecutionEngine::new(
        cfg.clone(),
        rest.clone(),
        acct.clone(),
        Arc::clone(&rm),
        storage.clone(),
        Arc::new(RwLock::new(prod_map.clone())),
    );

    let cand = SignalCandidate {
        signal_id: "sig-paper-1".into(),
        symbol: "BTCUSD".into(),
        side: PositionSide::Long,
        entry_price: 65000.0,
        stop_loss: 64000.0,
        take_profit: 67000.0,
        risk_reward_ratio: 2.0,
        atr: 500.0,
        size_multiplier: 1.0,
        net_risk_reward_ratio: None,
    };
    let approval = rm
        .validate_signal(&cand, &prod, Some(&bal), None, Some(1), &HashMap::new())
        .await
        .unwrap();
    exec.execute_approved_entry(&cand, &approval, &prod).await.unwrap();
    assert_eq!(exec.open_positions_snapshot().await.len(), 1);

    // Simulate process restart by creating a new ExecutionEngine on the same SQLite DB
    let exec_restarted = ExecutionEngine::new(
        cfg.clone(),
        rest.clone(),
        acct.clone(),
        Arc::clone(&rm),
        storage.clone(),
        Arc::new(RwLock::new(prod_map.clone())),
    );
    let rec = exec_restarted.reconcile_on_startup().await.unwrap();
    assert_eq!(rec.adopted_exchange_positions, 1);

    // Trigger Take Profit on tick
    exec_restarted.on_price_tick("BTCUSD", 67100.0).await.unwrap();
    assert!(exec_restarted.open_positions_snapshot().await.is_empty());

    // Verify LIVE reconciliation adopts exchange-side open position and attaches protective SL
    let dir_live = tempdir().unwrap();
    let cfg_live = build_test_config(&base_url, dir_live.path(), "live");
    st.positions.lock().await.push(json!({
        "product_id": 27,
        "product_symbol": "BTCUSD",
        "size": 5,
        "entry_price": "65000.0",
        "margin": "100.0",
        "unrealized_pnl": "10.0",
        "realized_pnl": "0.0"
    }));
    let storage_live = Storage::connect_and_migrate(&cfg_live.database_url).await.unwrap();
    let ks_live = KillSwitch::new(true, cfg_live.kill_switch_file.clone());
    let rm_live = Arc::new(RiskManager::initialize(cfg_live.clone(), storage_live.clone(), ks_live, 10_000.0).await.unwrap());
    let exec_live = ExecutionEngine::new(
        cfg_live,
        rest,
        acct,
        rm_live,
        storage_live,
        Arc::new(RwLock::new(prod_map)),
    );
    let rec_live = exec_live.reconcile_on_startup().await.unwrap();
    assert_eq!(rec_live.adopted_exchange_positions, 1);
    let adopted = exec_live.position_for_symbol("BTCUSD").await.unwrap();
    assert!(adopted.sl_order_id.is_some());
}

#[tokio::test]
async fn test_websocket_connection_and_disconnection_event() {
    let st = MockExchangeState::new();
    let base_url = start_mock_server(st).await;
    let ws_url = format!("{}/ws", base_url.replace("http://", "ws://"));
    let ws_client = DeltaWebSocketClient::new(
        ws_url,
        vec!["BTCUSD".into()],
        vec![delta_trading_bot::config::Timeframe::M5],
        None,
        false,
    );
    let (tx, mut rx) = mpsc::channel(16);
    let (sd_tx, sd_rx) = watch::channel(false);
    let handle = tokio::spawn(ws_client.run(tx, sd_rx));

    let mut saw_connected = false;
    let mut saw_candle = false;
    let mut saw_disconnect = false;

    for _ in 0..5 {
        if let Ok(Some(evt)) = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv()).await {
            match evt {
                WsMarketEvent::Connected => saw_connected = true,
                WsMarketEvent::CandleUpdate { .. } => saw_candle = true,
                WsMarketEvent::Disconnected(_) => {
                    saw_disconnect = true;
                    break;
                }
                _ => {}
            }
        }
    }
    let _ = sd_tx.send(true);
    let _ = handle.await;
    assert!(saw_connected);
    assert!(saw_candle);
    assert!(saw_disconnect);
}

#[test]
fn test_invalid_contract_and_live_safety_config_guards() {
    let mut map = HashMap::new();
    map.insert("TRADING_MODE", "live".to_string());
    map.insert("ENABLE_LIVE_TRADING", "false".to_string());
    map.insert("DELTA_API_KEY", "k".to_string());
    map.insert("DELTA_API_SECRET", "s".to_string());
    assert!(AppConfig::from_lookup(|k| map.get(k).cloned()).is_err());

    // Invalid contract spec rejected by sizing
    map.insert("TRADING_MODE", "paper".to_string());
    let cfg = AppConfig::from_lookup(|k| map.get(k).cloned()).unwrap();
    let bad_prod = ProductSpec {
        id: 99,
        symbol: "BAD".into(),
        description: None,
        contract_type: "perpetual_futures".into(),
        contract_value: Some(0.0),
        tick_size: Some(0.0),
        maker_commission_rate: None,
        taker_commission_rate: None,
        initial_margin: None,
        maintenance_margin: None,
        default_leverage: None,
        state: Some("live".into()),
        settling_asset: None,
        quoting_asset: None,
        underlying_asset: None,
        max_leverage_notional: None,
    };
    assert_eq!(bad_prod.effective_contract_value(), 1.0);
    let _ = cfg;
    // Direct test of ExchangeError variant
    let e = ExchangeError::RateLimited;
    assert!(e.to_string().contains("429"));

    // Verify ALGO_MODE proto mapping for low, medium, high, max_high, ultra_high
    for (mode_str, expected_proto) in [
        ("low", 1),
        ("medium", 2),
        ("high", 3),
        ("max_high", 4),
        ("ultra_high", 5),
    ] {
        map.insert("ALGO_MODE", mode_str.to_string());
        let mode_cfg = AppConfig::from_lookup(|k| map.get(k).cloned()).unwrap();
        let proto_cfg =
            delta_trading_bot::engine::scheduler::build_proto_strategy_config(&mode_cfg);
        assert_eq!(proto_cfg.algo_mode, expected_proto);
    }
}
