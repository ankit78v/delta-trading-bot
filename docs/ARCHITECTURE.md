# Delta Exchange Automated Crypto Trading Bot — Architecture & Implementation Plan

## 1. System Overview

This project is a backend-only automated cryptocurrency trading system for **Delta Exchange India** (`https://api.india.delta.exchange`, public market data `wss://public-socket.india.delta.exchange`, private authenticated updates `wss://socket.india.delta.exchange`) built with a **Rust execution & risk core** and a **Python adaptive quantitative strategy & validation engine**, communicating over **gRPC** with strict Protocol Buffer schemas.

### Core Design Principles
1. **Capital Preservation First**: Every signal from Python must pass the Rust Risk Manager (including portfolio open risk, per-symbol exposure, daily loss lock, drawdown lock, post-loss cooldown, and post-rounding risk budget checks) before any order is submitted. Protective stop-loss and take-profit orders are mandatory in `LIVE` mode.
2. **Exchange as Single Source of Truth**: Account balance, margin, positions, and order states are continuously synced from Delta Exchange (`10s` REST polling + private WebSocket updates). Local state is reconciled against the exchange on startup, on position close, and after any network ambiguity.
3. **Zero Look-Ahead & Atomic Idempotency**: Signals are evaluated exclusively on closed candles with strict `timestamp <= decision_ts` MTF slicing (`1h` primary trend, `15m` regime confirmation, `5m` sole entry trigger, optional `1m` spike refinement), guarded by per-symbol execution locks and persistent `signal_idempotency` keys.
4. **Restart Safety & Observability**: All orders, trades, balances, signals, idempotency keys, risk events, API errors, and lifecycle transitions are persisted transactionally in SQLite (WAL mode, migrations `001`–`003`). File logs (`logs/delta-bot.log.*`) suppress consecutive duplicate lines via `ChangeOnlyMakeWriter`.

---

## 2. Architecture Diagram

```text
+-------------------------------------------------------------------+
|                     Delta Exchange India API                      |
|   REST:       https://api.india.delta.exchange                    |
|   Public WS:  wss://public-socket.india.delta.exchange            |
|   Private WS: wss://socket.india.delta.exchange                   |
+---------------------------+-----------------------+---------------+
                            | HMAC-SHA256 REST      | Split Public + Auth WS
                            v                       v
+-------------------------------------------------------------------+
|                      RUST EXECUTION ENGINE                        |
|                                                                   |
|  [Exchange Client]  ---> [Account & Balance Tracker (10s sync)]   |
|  [Split WS Feeds]   ---> [MTF Candle & Price Store (1m,5m,15m,1h)]|
|                              | (on closed 5m trigger candle)      |
|                              v                                    |
|                     [gRPC Client (Tonic)]                         |
|                              |                                    |
|                              v                                    |
|  [Risk Manager] <---- [Per-Symbol Lock + Idempotency Key]         |
|    - Dynamic Position Sizing (Reserve, Cap, Post-Rounding Assert) |
|    - Portfolio Risk (Per-Position Contract Value), Daily/DD Locks |
|                              | (approved order intent)            |
|                              v                                    |
|  [Execution Engine & Order State Machine]                         |
|    - Pre-Order Live Balance/Margin Revalidation                   |
|    - Order Verification + Partial Fills + Timeout Reconciliation  |
|    - Mandatory SL/TP, +0.7R Break-Even, ATR Trailing, P&L Sync    |
|                              |                                    |
|                              v                                    |
|            [SQLite Storage (WAL + Migrations 001-003)]            |
+------------------------------+------------------------------------+
                               | gRPC (HTTP/2 + Protobuf)
                               v
+-------------------------------------------------------------------+
|                     PYTHON STRATEGY ENGINE                        |
|                                                                   |
|  [gRPC Server] ---> [Signal Engine]                               |
|                        |-- Indicators (EMA 9/21/50/200, Donchian, |
|                        |   ADX, ATR, BB, RSI, MACD, Supertrend,   |
|                        |   VWAP, Volume Ratio)                    |
|                        |-- Market Regime Detector (7 regimes)     |
|                        |-- Adaptive Quant + MTF + Net R:R Filter  |
|                        '-- Bounded AI Selector (scale <= 1.0x)    |
|                 ---> [Backtesting & Validation Engine]            |
|                        '-- Walk-Forward, Monte Carlo, Sortino/R   |
+-------------------------------------------------------------------+
```

---

## 3. Component & Module Responsibilities

### 3.1 Protocol Buffer Contract (`proto/trading_engine.proto`)
- `StrategyService`:
  - `HealthCheck(HealthRequest) -> HealthResponse`
  - `AnalyzeMarket(AnalyzeMarketRequest) -> SignalResponse`
  - `RunBacktest(BacktestRequest) -> BacktestResponse`
- Strictly typed messages for `Candle`, `TimeframeSeries` (`mtf_series`), `MarketRegime`, `AlgoMode` (`LOW`, `MEDIUM`, `HIGH`, `MAX_HIGH`), `PositionContext`, `StrategyConfig`, `IndicatorSnapshot`, `SignalAction` (`HOLD`, `BUY`, `SELL`), `BacktestMetrics` (including Sortino, avg R-multiple, and Risk of Ruin), and `BacktestTrade`.

### 3.2 Rust Engine (`rust-engine/src/`)
- `config.rs`: Loads & validates `.env` configuration including `ALGO_MODE` (`low`, `medium`, `high`, `max_high`) dynamic presets (`max_open_positions` `6/8/11/15`, `max_correlated_positions` `4/5/7/10`, `max_portfolio_risk_pct` `1.5%/4.0%/8.5%/15.0%`), `DELTA_PUBLIC_WS_URL`/`DELTA_WS_URL`, and `TRADING_TIMEFRAME` roles (`signal_execution_timeframes()` selects `5m` as the sole entry trigger; `all_required_timeframes()` ensures `15m` and `1h` feeds). Enforces `LIVE` safety guards and redacts secrets in `Debug`/`Display`.
- `exchange/authentication.rs`: Implements Delta Exchange HMAC-SHA256 REST signing (`METHOD + TIMESTAMP + PATH + QUERY + BODY`) and WebSocket `/live` `key-auth` signing.
- `exchange/rest.rs`: Async Reqwest client with rate-limit backoff (`429`), transient retry with exponential backoff + jitter (only safe idempotent retries; never blind-retries `POST /v2/orders`), and typed models for `/v2/products`, `/v2/wallet/balances`, `/v2/positions/margined`, `/v2/positions`, `/v2/orders`, `/v2/orders/{id}`, `/v2/history/candles`, `/v2/tickers`, `/v2/fills`.
- `exchange/websocket.rs`: Split WebSocket clients via `new_public` (`wss://public-socket.india.delta.exchange`) and `new_private` (`wss://socket.india.delta.exchange`). Supports both compact `public-socket` payloads (`sy`, `cst`, `o`/`h`/`l`/`c`/`v`, `ticker`) and long `socket` payloads (`candlestick_{tf}`, `v2/ticker`), awaits `key-auth` ack before subscribing `orders`/`positions` (`"symbols": ["all"]`) and `margins`, inspects top-level `subscriptions` acks and logs rejected channels, and triggers forced reconnects on stale feeds.
- `exchange/account.rs`: Polls `/v2/wallet/balances` & `/v2/positions/margined` every `BALANCE_REFRESH_SECONDS` (default 10s), computes the 6 required balance metrics (`total_wallet_balance`, `available_balance`, `used_margin`, `unrealized_pnl`, `realized_pnl`, `account_equity`), tracks freshness, and blocks new entries if stale or failing.
- `exchange/orders.rs` & `exchange/positions.rs`: Order request builders, `client_order_id` generation, verification helpers, bracket & reduce-only SL/TP order placement/modification, and `ManagedPosition` with per-position `contract_value` and `open_risk_usd()`.
- `risk/position_sizing.rs`: Dynamic sizing using realized capital, `RESERVE_BALANCE_PERCENT`, `MAX_CAPITAL_UTILIZATION`, `MAX_EXPOSURE_PER_SYMBOL_PERCENT`, `RISK_PER_TRADE`, stop-loss distance + fees + slippage + funding, contract multiplier (`contract_value`), tick/lot rounding, regime/AI scale-down (`<= 1.0x`), margin checks, and a post-rounding risk budget assertion (`final_risk_amount <= risk_amount`).
- `risk/risk_manager.rs`: Enforces daily loss limit, persisted peak-equity max drawdown, `max_open_positions`, `max_portfolio_risk_pct` (computed using each open position's own `contract_value`), `max_correlated_positions`, consecutive-loss lockout, `cooldown_after_loss_seconds`, stale balance/market-data guards, duplicate position prevention, and kill switch integration.
- `risk/kill_switch.rs`: Atomic + persisted kill switch triggered by manual flag, file trigger (`data/KILL_SWITCH`), or catastrophic risk thresholds; blocks entries and can close open positions safely.
- `engine/market_data.rs`: Seeds historical candles via REST `/v2/history/candles` across all required timeframes, maintains sliding closed-candle windows per `(symbol, timeframe)`, merges live WS candles, and emits closed-candle events.
- `engine/execution.rs`: Atomic per-symbol mutex (`acquire_symbol_lock`), serialized exchange exit sync (`live_sync_lock`), pre-order live balance/margin revalidation, order verification & timeout reconciliation, partial fill SL/TP sizing, emergency market close if SL fails, non-resurrecting `on_price_tick` break-even (`+0.7R`) and trailing stop management, and exact child SL/TP terminal status + net realized P&L reconciliation.
- `engine/scheduler.rs`: Main Tokio orchestrator coordinating dual Public/Private WS feeds, 10s balance loop, 5s watchdog, `5m` closed-candle gRPC signal pipeline, persistent `signal_idempotency` claims, and graceful shutdown.
- `storage/`: SQLite connection pool (WAL mode), transactional migrations (`001_initial.sql`, `002_portfolio_risk.sql`, `003_idempotency.sql`) covering trades, orders, balances, signals, positions, daily P&L, `portfolio_risk_state`, `signal_idempotency`, risk events, system events, API errors, and lifecycle events.
- `communication/`: Tonic gRPC client with connection pooling, configurable RPC timeouts, and reconnect/backoff logic.
- `monitoring/`: Structured `tracing` logger with `ChangeOnlyMakeWriter` for `logs/delta-bot.log.*` (skipping consecutive identical JSON lines when only `timestamp` changed) and automatic API secret redaction.

### 3.3 Python Engine (`python-engine/`)
- `indicators/technical.py`: Vectorized NumPy/Pandas implementations of EMA (`9`, `21`, `50`, `200`), multi-lookback Donchian Channels (`20`, `55`, shifted for non-lookahead), ADX (`14`, `+DI`/`-DI`), Bollinger Bands (`20`, `2.0`, bandwidth, `%B`), Wilder's RSI (`14`), MACD (`12/26/9`), Wilder's ATR (`14`), Supertrend, UTC-session VWAP, and Volume Ratio/SMA.
- `regime/detector.py`: Dedicated `MarketRegimeDetector` classifying markets into `TRENDING_UP`, `TRENDING_DOWN`, `RANGING`, `VOLATILITY_BREAKOUT`, `HIGH_VOLATILITY`, `LOW_LIQUIDITY`, or `UNCERTAIN`.
- `strategies/base.py` & `strategies/registry.py`: Abstract `BaseStrategy`, `AlgoMode` parameter profiles (`low`, `medium`, `high`, `max_high`), and plugin-style registry.
- `strategies/quant_engine.py`: `AdaptiveQuantStrategy` (`STRATEGY=adaptive_quant`) dispatching regime-appropriate sub-strategies (Donchian trend + momentum, conservative mean reversion, volume-confirmed breakout), coordinated MTF alignment (`1h` trend defaulting to `NEUTRAL` if missing/insufficient, `15m` regime confirmation, `5m` entry, optional `1m` spike filter), and Net Risk/Reward calculation after fees, slippage, and funding.
- `strategies/ema_rsi_macd_supertrend.py`: Legacy baseline multi-indicator strategy retained in the registry for backwards compatibility and comparison.
- `ai/selector.py`: Bounded, interpretable logistic `AIAssistedSelector` estimating confidence vs baseline (`position_scale_hint <= 1.0`, deterministic fallback on disabled/invalid output).
- `signal_engine/service.py`: Evaluates incoming `AnalyzeMarketRequest` payloads (`closed_only` filtering + MTF enrichment) and produces strict `SignalResponse` objects with cooldown & duplicate-signal suppression.
- `backtesting/engine.py` & `backtesting/validation.py`: Chronological train/test split backtester with Walk-Forward rolling windows, Monte Carlo drawdown & Risk-of-Ruin simulation, parameter sensitivity checks, Sortino ratio, average R-multiple, funding/fee/slippage modeling, and regime breakdown.
- `communication/grpc_server.py`: `grpc.aio` async gRPC server serving `StrategyService` with graceful `SIGTERM`/`SIGINT` shutdown.

---

## 4. Implementation Overview
1. Root project config (`Cargo.toml`, `pyproject.toml`, `.env.example`, `.gitignore`, `proto/trading_engine.proto`).
2. Rust `build.rs`, `config.rs`, `storage/` (SQLite migrations `001`–`003` + repository), `monitoring/` (`ChangeOnlyMakeWriter` + secret redaction).
3. Rust `exchange/` (`authentication.rs`, `rest.rs`, `websocket.rs`, `account.rs`, `orders.rs`, `positions.rs`).
4. Rust `risk/` (`position_sizing.rs`, `kill_switch.rs`, `risk_manager.rs`).
5. Rust `communication/` & `engine/` (`market_data.rs`, `execution.rs`, `scheduler.rs`, `main.rs`).
6. Python `python-engine/` (`config.py`, `indicators/`, `regime/`, `strategies/`, `ai/`, `signal_engine/`, `backtesting/`, `communication/`, `main.py`).
7. Deployment & operations (`run.sh`, `stop.sh`, `scripts/run.ps1`, `scripts/stop.ps1`, `Dockerfile`, `docker-compose.yml`, `README.md`, `docs/ARCHITECTURE.md`).
8. Comprehensive Rust unit/integration tests (`19` lib unit tests + `6` mocked exchange/lifecycle integration tests in `tests/`) and Python `pytest` unit/backtest/gRPC tests (`5` tests in `tests/python/`).
