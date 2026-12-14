<div align="center">

![Delta Trading Bot Banner](docs/images/hero-banner.jpg)

# Delta Exchange Automated Crypto Trading Bot

**Hybrid Rust Execution & Risk Core + Python Adaptive Quantitative, MTF & Portfolio Compounding Engine over gRPC**

[![Rust](https://img.shields.io/badge/Rust-Execution%20%26%20Risk%20Core-orange?logo=rust)](Cargo.toml)
[![Python](https://img.shields.io/badge/Python-3.12%2B%20Quant%20Engine-blue?logo=python)](pyproject.toml)
[![gRPC](https://img.shields.io/badge/Transport-gRPC%20%2B%20Protobuf-00E5FF)](proto/trading_engine.proto)
[![License: MIT](https://img.shields.io/badge/License-MIT-emerald.svg)](LICENSE)
[![Exchange](https://img.shields.io/badge/Exchange-Delta%20Exchange%20India%20v2-10B981)](https://api.india.delta.exchange)
[![Setup Tutorial](https://img.shields.io/badge/YouTube-Setup%20Tutorial-red?logo=youtube)](https://youtu.be/jkChTKqliwQ?si=z7ru80HJrEW9VLER)

</div>

---

## Overview

**Delta Trading Bot** is a production-oriented, backend-only algorithmic cryptocurrency trading system built specifically for **Delta Exchange India** (`REST v2`, `public-socket`, and authenticated `socket` WebSockets).

It separates latency-sensitive **order execution, portfolio risk management, persistence, and capital protection** in **Rust**, while running **vectorized indicators, 7-state market regime classification, causal `auto_select` mode optimization, multi-timeframe (MTF) quantitative strategies, and walk-forward / Monte Carlo backtesting** in **Python** over strongly typed **gRPC / Protobuf** contracts.

> [!CAUTION]
> **Disclaimer & Financial Risk Notice:** Cryptocurrency perpetual futures trading involves substantial risk of loss. Always start with `TRADING_MODE=backtest` or `TRADING_MODE=paper` and `ENABLE_LIVE_TRADING=false` before risking real capital. Never commit `.env` or share exchange API credentials.

---

## Key Features

- **Dual-Engine Architecture (`Rust + Python over gRPC`)**
  - **Rust Core (`rust-engine/`)**: Tokio async runtime, `reqwest` (`rustls`) REST v2 client, split public/private `tokio-tungstenite` WebSockets with auto-reconnect, HMAC-SHA256 authentication with secret redaction, `tonic` gRPC client, and `sqlx` SQLite persistence (WAL mode + transactional migrations `001`–`003`).
  - **Python Quant Engine (`python-engine/`)**: Vectorized NumPy/Pandas indicators (`EMA 9/21/50/200`, Donchian `20/55`, `ADX 14`, `ATR 14`, `RSI 14`, `MACD`, Bollinger Bands, Supertrend, VWAP, volume ratio) with strict `timestamp <= decision_ts` closed-candle slicing to prevent look-ahead bias.
- **Multi-Strategy + Causal `auto_select` Intelligence**
  - Strategies (`STRATEGY`): `adaptive_quant`, `mtf_pullback_pro`, and `ema_rsi_macd_supertrend`.
  - **Market Regime Detector (`regime/detector.py`)**: Classifies `TRENDING_UP`, `TRENDING_DOWN`, `RANGING`, `VOLATILITY_BREAKOUT`, `HIGH_VOLATILITY`, `LOW_LIQUIDITY`, and `UNCERTAIN`.
  - **`ALGO_MODE=auto_select`**: Runs causal rolling walk-forward mode scoring strictly on closed historical candles (`< current bar`) combined with live regime priors to dynamically choose among `low`, `medium`, `high`, `max_high`, and `ultra_high`.
- **Dynamic Balance Compounding (`AUTO_COMPOUND_PROFITS=true`)**
  - In **live & paper modes**, post-trade balance sync (`sync_once()` / `apply_paper_adjustment()`) feeds updated wallet equity directly into `calculate_position_size_with_baseline()`, so each subsequent trade scales dynamically as equity grows (or caps profits cleanly to baseline when `AUTO_COMPOUND_PROFITS=false`).
  - In **backtesting (`backtesting/engine.py`)**, both single-coin (`run_backtest`) and **multi-symbol shared-wallet chronological compounding (`run_portfolio_backtest`)** size every new trade off live realized shared equity while enforcing portfolio utilization, per-symbol margin exposure, open-position count, and portfolio risk caps.
- **Execution Safety & Protective Controls**
  - Dual live-trading lock: requires **both** `TRADING_MODE=live` and `ENABLE_LIVE_TRADING=true`.
  - Mandatory exchange-side Stop-Loss and Take-Profit orders in `LIVE` mode, atomic per-symbol entry locks, persistent `(symbol, timeframe, candle_timestamp, side)` idempotency (`signal_idempotency`), partial-fill protection sizing, emergency market flatten on protective order failure, fee+slippage-adjusted break-even shifts, monotonic tick-guarded ATR trailing stops, daily loss / peak-drawdown lockouts, and instant file-based Kill Switch (`data/KILL_SWITCH`).
- **Cross-Platform Automation**
  - One-command install, start, live P&L status inspection, and graceful stop scripts for **Linux / macOS**, **Windows PowerShell**, **Android Termux**, and **Docker Compose**.

---

## System Architecture

<div align="center">

![System Architecture](docs/images/architecture-diagram.jpg)

</div>

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the complete component-by-component technical specification.

| Layer | Responsibility | Key Modules |
| :--- | :--- | :--- |
| **Protobuf Contract** | Strongly typed IPC schema (`AnalyzeMarket`, `RunBacktest`, `HealthCheck`) | [`proto/trading_engine.proto`](proto/trading_engine.proto) |
| **Rust Exchange & Balance** | HMAC-SHA256 REST v2, Dual Public/Private WebSockets, live wallet/margin sync | [`rust-engine/src/exchange/`](rust-engine/src/exchange/) |
| **Rust Risk & Sizing** | Dynamic compounding position sizing, portfolio risk %, daily loss & HWM drawdown caps, kill switch | [`rust-engine/src/risk/`](rust-engine/src/risk/) |
| **Rust Execution & Storage** | Order state machine, BE & ATR trailing protection, SQLite WAL migrations `001`–`003` | [`rust-engine/src/engine/`](rust-engine/src/engine/), [`rust-engine/src/storage/`](rust-engine/src/storage/) |
| **Python Quant & Backtest** | MTF indicator pipeline, 7-regime detector, `adaptive_quant` / `mtf_pullback_pro`, shared-wallet portfolio backtester | [`python-engine/strategies/`](python-engine/strategies/), [`python-engine/backtesting/`](python-engine/backtesting/) |

---

## Adaptive Quant & `ALGO_MODE` Profiles

<div align="center">

![Adaptive Quant Pipeline](docs/images/adaptive-quant-pipeline.jpg)

</div>

Set `ALGO_MODE` in `.env` (leave optional parameter overrides blank to let the selected profile manage risk, leverage, confirmation gates, SL/TP multipliers, break-even, and trailing parameters automatically):

| Profile | Risk / Trade | Max Utilization | Max Pos / Lev | Min Conf / ADX | ATR SL / TP (Min R:R) | BE Trigger / Trail / Cooldown |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **`low`** | `0.25%` | `15%` | `6` / `1x` | `4/5` / `>= 16` | `1.5x` / `3.0x` (`>=1.8`) | `+1.50R` / `+1.95R` / `2` |
| **`medium`** | `0.50%` | `25%` | `8` / `1x` | `4/5` / `>= 16` | `1.4x` / `2.8x` (`>=1.6`) | `+1.50R` / `+1.85R` / `1` |
| **`high`** | `0.75%` | `35%` | `11` / `2x` | `4/5` / `>= 16` | `1.4x` / `2.8x` (`>=1.6`) | `+1.50R` / `+1.85R` / `1` |
| **`max_high`** | `1.00%` | `45%` | `15` / `2x` | `4/5` / `>= 14` | `1.4x` / `2.8x` (`>=1.6`) | `+1.50R` / `+1.85R` / `1` |
| **`ultra_high`** | `0.50%` | `40%` | `15` / `2x` | `4/5` / `>= 12` | `1.3x` / `2.1x` (`>=1.4`) | `+1.30R` / `+1.50R` / `0` |
| **`auto_select`** | `1.00%` (base) | `45%` | `15` / `2x` | Causal Rolling | Auto-matched per regime | `+1.50R` / `+1.85R` |

### Multi-Timeframe (`TRADING_TIMEFRAME`) Roles

- **Primary Trigger (`signal_execution_timeframes`)**: Prefers `5m` if present in `TRADING_TIMEFRAME`, otherwise uses the lowest configured timeframe `>= 5m` (e.g., `4h` when `TRADING_TIMEFRAME=4h`).
- **Supporting MTF Feeds (`all_required_timeframes`)**: Automatically seeds and streams `15m` and `1h` (plus `4h` when `1h` or `4h` is configured) for strict higher-timeframe trend filtering (`REQUIRE_PRIMARY_TREND=true`) and regime confirmation.

---

## Security & API Key Setup

1. Create an API key inside **Delta Exchange India**:
   - Grant **Read Data** and **Trading** permissions only.
   - **NEVER enable Withdrawal permissions.**
   - Whitelist your server's static IP address.
2. Create your private `.env` from the template (`.env` is gitignored and must **never** be committed):
   ```bash
   cp .env.example .env
   ```
3. Fill in `DELTA_API_KEY` and `DELTA_API_SECRET` inside `.env`.
4. Validate first with `TRADING_MODE=paper` and `ENABLE_LIVE_TRADING=false` (or `TRADING_MODE=backtest`) before switching both `TRADING_MODE=live` and `ENABLE_LIVE_TRADING=true`.

---

## Quick Start

> [!TIP]
> **Setup Tutorial Video:** Watch the step-by-step installation and configuration walkthrough on YouTube:
> [Watch Setup Tutorial Video](https://youtu.be/jkChTKqliwQ?si=z7ru80HJrEW9VLER)

### 1. Clone the Repository
```bash
git clone https://github.com/ankit78v/delta-trading-bot.git
cd delta-trading-bot
cp .env.example .env
# Edit .env with your DELTA_API_KEY and DELTA_API_SECRET
```

### 2. Prerequisites
- **Python 3.12+** (with `venv` & `pip`)
- **Rust toolchain (`rustc` + `cargo`)** via [rustup.rs](https://rustup.rs)
  - Windows: Visual Studio Build Tools ("Desktop development with C++")
  - Linux (Ubuntu/Debian): `sudo apt-get install -y build-essential python3.12-venv pkg-config libssl-dev`
  - Android Termux: Installed automatically by `./termux/install.sh`

### 3. One-Command Setup, Run, Status & Stop

<details>
<summary><b>Linux / macOS / Git Bash / WSL</b></summary>

```bash
chmod +x install.sh run.sh status.sh stop.sh
./install.sh     # Sets up .venv, compiles proto stubs, builds release binary, runs Rust & Python tests
./run.sh         # Starts Python gRPC strategy engine + Rust trading core
./status.sh      # Displays live wallet balance, open positions, orders & P/L
./stop.sh        # Gracefully stops processes while preserving exchange protective orders
```

</details>

<details>
<summary><b>Windows PowerShell</b></summary>

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\run.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\status.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\stop.ps1
```

</details>

<details>
<summary><b>Android (Termux)</b></summary>

```bash
chmod +x termux/*.sh
./termux/install.sh   # Installs rust, clang, openssl, protobuf, python, builds release & verifies tests
./termux/run.sh       # Background start with termux-wake-lock (--fg for foreground, --rebuild to recompile)
./termux/status.sh    # Live status, balance, orders & P/L scan
./termux/stop.sh      # Graceful shutdown & wake-unlock
```

</details>

<details>
<summary><b>Docker Compose</b></summary>

```bash
docker compose up --build -d
docker compose logs -f
```

</details>

---

## Testing & Validation

```bash
# Rust unit & mocked exchange lifecycle integration tests
cargo check --all-targets
cargo test

# Python quantitative indicator, regime, MTF, compounding backtest & gRPC tests
# (Activate .venv first)
pip install -e ".[dev]"
pytest -v
```

### Built-In Backtesting Engines (`python-engine/backtesting/engine.py`)
- **`run_backtest(...)`**: Single-symbol chronological simulation with train/test OOS split, 3-fold walk-forward summary, Monte Carlo Risk-of-Ruin & drawdown percentiles, sensitivity checks, Sortino ratio, avg R-multiple, funding/fee/slippage modeling, and break-even / trailing stop behavior.
- **`run_portfolio_backtest(...)`**: Multi-symbol chronological simulation across all configured pairs using a **single shared compounding wallet (`equity`)**, dynamically scaling each subsequent trade size as profits accumulate while enforcing concurrent `max_open_positions`, `max_capital_utilization_pct`, `max_exposure_per_symbol_pct`, `max_portfolio_risk_pct`, and `leverage`.

---

## Emergency Kill Switch

Immediately halt new entries and flatten open managed positions by creating the kill-switch sentinel file:

```bash
# Linux / macOS / Termux
touch data/KILL_SWITCH
```

```powershell
# Windows PowerShell
New-Item -ItemType File -Path data\KILL_SWITCH -Force
```

Remove `data/KILL_SWITCH` and reset `kill_switch_state` in `data/trading.db` only after manually verifying your exchange account state.

---

## Project Structure

```text
delta-trading-bot/
├── Cargo.toml / Cargo.lock           # Rust dependencies & build manifest
├── pyproject.toml                    # Python package & pytest configuration
├── .env.example                      # Safe environment template (never commit .env!)
├── .gitignore                        # Excludes .env, target/, .venv/, data/, logs/, *_pb2*.py, caches
├── LICENSE                           # MIT Open Source License
├── install.sh / run.sh / status.sh / stop.sh
├── Dockerfile / docker-compose.yml
├── proto/
│   └── trading_engine.proto          # Shared Rust <-> Python gRPC contract
├── rust-engine/
│   ├── build.rs                      # Protobuf compilation for Rust
│   ├── migrations/                   # SQLite WAL migrations (001–003)
│   └── src/                          # Config, Exchange REST/WS, Risk, Execution, Storage
├── python-engine/
│   ├── ai/                           # Bounded interpretable AI confidence selector
│   ├── backtesting/                  # Single-asset & shared-wallet compounding backtester + Monte Carlo
│   ├── communication/                # gRPC server & automatic protobuf codegen (pb2 stubs auto-generated)
│   ├── indicators/                   # Vectorized technical indicators
│   ├── regime/                       # 7-state market regime classifier
│   ├── signal_engine/                # Closed-candle evaluation & cooldown/dedup service
│   └── strategies/                   # adaptive_quant, mtf_pullback_pro, ema_rsi_macd_supertrend
├── scripts/                          # Windows PowerShell installers/launchers + status_report.py
├── termux/                           # Android Termux scripts
├── docs/
│   ├── ARCHITECTURE.md               # Deep technical architecture doc
│   └── images/                       # Visual diagrams & banners
└── tests/                            # Rust integration tests & Python pytest suite
```

*Generated/runtime artifacts (`target/`, `.venv/`, `data/`, `logs/`, `**/__pycache__/`, `.pytest_cache/`, `*.egg-info/`, `*_pb2.py`, `*_pb2_grpc.py`, `.env`) are intentionally excluded from version control and recreated automatically by the setup scripts.*

---

## Contributing & License

Contributions, bug reports, and strategy/risk improvements are welcome via Pull Requests. Please run `cargo test` and `pytest -v` before opening a PR and never include API keys or exchange credentials.

Licensed under the [MIT License](LICENSE).
