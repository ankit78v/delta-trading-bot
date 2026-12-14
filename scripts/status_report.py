"""Read-only status scanner for Delta Exchange Trading Bot (processes, balance, P/L, open trades, risk, logs)."""

from __future__ import annotations

import ctypes
import hashlib
import hmac
import json
import os
import sqlite3
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

BOT_ORDER_PREFIXES = ("ent-", "sl-", "tp-", "emg-", "kill-", "ext-", "rec-sl-")


def _enable_windows_ansi() -> bool:
    """Enables ANSI Virtual Terminal processing on Windows consoles and detects color support."""
    if os.environ.get("NO_COLOR") is not None:
        return False
    if os.name == "nt":
        try:
            kernel32 = ctypes.windll.kernel32
            handle = kernel32.GetStdHandle(-11)  # STD_OUTPUT_HANDLE
            mode = ctypes.c_uint32()
            if kernel32.GetConsoleMode(handle, ctypes.byref(mode)):
                kernel32.SetConsoleMode(handle, mode.value | 0x0004)  # ENABLE_VIRTUAL_TERMINAL_PROCESSING
        except Exception:
            pass
    return (
        sys.stdout.isatty()
        or os.environ.get("FORCE_COLOR") == "1"
        or "MSYSTEM" in os.environ
        or "WT_SESSION" in os.environ
        or os.environ.get("TERM_PROGRAM") == "vscode"
    )


USE_COLOR = _enable_windows_ansi()
RESET = "\033[0m"
BOLD = "\033[1m"
DIM = "\033[90m"
RED = "\033[31m"
B_RED = "\033[1;31m"
GREEN = "\033[32m"
B_GREEN = "\033[1;32m"
YELLOW = "\033[33m"
B_YELLOW = "\033[1;33m"
BLUE = "\033[34m"
MAGENTA = "\033[35m"
CYAN = "\033[36m"
B_CYAN = "\033[1;36m"
B_WHITE = "\033[1;37m"


def clr(text: Any, code: str) -> str:
    """Wraps text in ANSI escape codes when color output is active."""
    s = str(text)
    return f"{code}{s}{RESET}" if USE_COLOR else s


def fmt_pnl(val: float, decimals: int = 8, suffix: str = " USD") -> str:
    """Colors positive values green, negative red, zero neutral."""
    txt = f"{val:+.{decimals}f}{suffix}"
    if val > 0:
        return clr(txt, B_GREEN)
    if val < 0:
        return clr(txt, B_RED)
    return clr(txt, DIM)


def load_env(env_path: Path) -> dict[str, str]:
    """Loads non-comment key=value pairs from .env without printing secrets."""
    env: dict[str, str] = {}
    if not env_path.exists():
        return env
    for raw in env_path.read_text(encoding="utf-8", errors="ignore").splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        env[k.strip()] = v.strip()
    return env


def resolve_db_path(root: Path, db_url: str) -> Path:
    """Extracts filesystem path from sqlite:// URL."""
    raw = db_url.removeprefix("sqlite://").lstrip("/") if db_url.startswith("sqlite:///") else db_url.removeprefix("sqlite://")
    if not raw:
        raw = "data/trading.db"
    p = Path(raw)
    return p if p.is_absolute() else (root / p)


def delta_get(base_url: str, api_key: str, api_secret: str, path: str, query: str = "") -> dict[str, Any]:
    """Executes an authenticated read-only GET request against Delta Exchange v2 REST API."""
    ts = str(int(time.time()))
    q_part = f"?{query}" if query else ""
    payload = f"GET{ts}{path}{q_part}"
    sig = hmac.new(api_secret.encode(), payload.encode(), hashlib.sha256).hexdigest()
    req = urllib.request.Request(
        f"{base_url.rstrip('/')}{path}{q_part}",
        headers={
            "api-key": api_key,
            "timestamp": ts,
            "signature": sig,
            "User-Agent": "delta-bot-status/1.0",
            "Content-Type": "application/json",
        },
    )
    with urllib.request.urlopen(req, timeout=12) as resp:
        return json.loads(resp.read().decode("utf-8"))


def fmt_ts(iso_or_epoch: Any) -> str:
    """Formats ISO UTC timestamps cleanly into local timezone string."""
    if iso_or_epoch is None:
        return "-"
    try:
        if isinstance(iso_or_epoch, (int, float)):
            dt = datetime.fromtimestamp(float(iso_or_epoch), tz=timezone.utc).astimezone()
        else:
            s = str(iso_or_epoch).replace("Z", "+00:00")
            dt = datetime.fromisoformat(s).astimezone()
        return dt.strftime("%Y-%m-%d %H:%M:%S")
    except Exception:
        return str(iso_or_epoch)[:19]


def fetch_db_summary(db_path: Path) -> dict[str, Any]:
    """Reads open trades, closed trades, signals, balance snapshots, and risk state from SQLite."""
    out: dict[str, Any] = {"exists": db_path.exists()}
    if not db_path.exists():
        return out

    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    try:
        cur = conn.cursor()
        tables = {r[0] for r in cur.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}
        out["tables"] = tables

        if "trades" in tables:
            out["open_trades"] = [
                dict(r)
                for r in cur.execute(
                    "SELECT trade_id,symbol,side,quantity,entry_price,stop_loss,take_profit,used_margin,opened_at "
                    "FROM trades WHERE status='OPEN' ORDER BY opened_at DESC"
                ).fetchall()
            ]
            out["closed_trades"] = [
                dict(r)
                for r in cur.execute(
                    "SELECT trade_id,symbol,side,quantity,entry_price,exit_price,entry_fee,exit_fee,realized_pnl,"
                    "exit_reason,opened_at,closed_at FROM trades WHERE status='CLOSED' ORDER BY closed_at DESC LIMIT 10"
                ).fetchall()
            ]
            row = cur.execute(
                "SELECT COUNT(*) AS cnt, COALESCE(SUM(realized_pnl),0) AS pnl FROM trades WHERE status='CLOSED'"
            ).fetchone()
            out["db_closed_count"] = row["cnt"]
            out["db_closed_pnl"] = float(row["pnl"])

        if "orders" in tables:
            out["db_order_cids"] = {
                r[0] for r in cur.execute("SELECT client_order_id FROM orders WHERE client_order_id IS NOT NULL").fetchall()
            }

        if "balance_snapshots" in tables:
            first = cur.execute("SELECT * FROM balance_snapshots ORDER BY rowid ASC LIMIT 1").fetchone()
            last = cur.execute("SELECT * FROM balance_snapshots ORDER BY rowid DESC LIMIT 1").fetchone()
            out["first_balance"] = dict(first) if first else None
            out["last_balance"] = dict(last) if last else None

        if "daily_pnl" in tables:
            today_utc = datetime.now(timezone.utc).strftime("%Y-%m-%d")
            dp = cur.execute("SELECT * FROM daily_pnl WHERE trading_date=? ORDER BY rowid DESC LIMIT 1", (today_utc,)).fetchone()
            out["daily_pnl"] = dict(dp) if dp else None

        if "portfolio_risk_state" in tables:
            pr = cur.execute("SELECT * FROM portfolio_risk_state ORDER BY rowid DESC LIMIT 1").fetchone()
            out["risk_state"] = dict(pr) if pr else None

        if "kill_switch_state" in tables:
            ks = cur.execute("SELECT * FROM kill_switch_state ORDER BY rowid DESC LIMIT 1").fetchone()
            out["kill_switch"] = dict(ks) if ks else None

        if "strategy_signals" in tables:
            out["recent_signals"] = [
                dict(r)
                for r in cur.execute(
                    "SELECT symbol,timeframe,action,confidence,approved_by_risk,rejection_reason,created_at "
                    "FROM strategy_signals ORDER BY rowid DESC LIMIT 5"
                ).fetchall()
            ]

        if "api_errors" in tables:
            out["api_error_count"] = cur.execute("SELECT COUNT(*) FROM api_errors").fetchone()[0]
            last_err = cur.execute("SELECT endpoint,status_code,error_message,created_at FROM api_errors ORDER BY rowid DESC LIMIT 1").fetchone()
            out["last_api_error"] = dict(last_err) if last_err else None
    finally:
        conn.close()
    return out


def scan_logs(log_dir: Path) -> dict[str, Any]:
    """Scans recent delta-bot and python-engine logs for WebSocket state and errors."""
    res: dict[str, Any] = {"log_files": []}
    if not log_dir.exists():
        return res

    bot_logs = sorted(log_dir.glob("delta-bot.log*"), key=lambda p: p.stat().st_mtime, reverse=True)
    for f in bot_logs[:2]:
        res["log_files"].append((f.name, f.stat().st_size, fmt_ts(f.stat().st_mtime)))

    if bot_logs:
        lines = bot_logs[0].read_text(encoding="utf-8", errors="ignore").splitlines()
        res["latest_bot_log"] = bot_logs[0].name
        res["latest_bot_lines"] = len(lines)
        ws_status: dict[str, Any] = {"public": "unknown", "private": "unknown", "channels": []}
        warns_errs: list[str] = []
        last_line_ts = None
        tail_start = max(0, len(lines) - 200)
        for idx, raw in enumerate(lines):
            # Fast-path older lines outside the WARN/ERROR tail unless they contain lifecycle/WS events
            if idx < tail_start and not any(
                tok in raw
                for tok in (
                    "Delta Trading Bot Starting",
                    "Market Data Connected",
                    "WebSocket disconnected",
                    "WebSocket read error",
                    "Subscription acknowledgement received",
                )
            ):
                continue
            try:
                obj = json.loads(raw)
            except Exception:
                continue
            last_line_ts = obj.get("timestamp", last_line_ts)
            lvl = str(obj.get("level", "")).upper()
            fields = obj.get("fields", {})
            msg = str(fields.get("message", ""))
            if "Delta Trading Bot Starting" in msg:
                ws_status = {"public": "unknown", "private": "unknown", "channels": []}
                warns_errs.clear()
            elif "Market Data Connected" in msg:
                role = fields.get("role", "unknown")
                ws_status[role] = "connected"
            elif "WebSocket disconnected" in msg or "WebSocket read error" in msg:
                role = fields.get("role", "private")
                ws_status[role] = "disconnected/reconnecting"
            elif "Subscription acknowledgement received" in msg:
                ws_status["channels"].append(fields.get("channels_count", 0))
                ws_status["channels"] = ws_status["channels"][-4:]
            if idx >= tail_start and lvl in ("WARN", "ERROR"):
                warns_errs.append(f"[{lvl}] {fmt_ts(obj.get('timestamp'))} {msg} {fields.get('error', '')}".strip())
        res["ws_status"] = ws_status
        res["last_bot_event"] = last_line_ts
        res["recent_warns"] = warns_errs[-5:]

    py_err = log_dir / "python-engine-err.log"
    if py_err.exists():
        err_lines = [l for l in py_err.read_text(encoding="utf-8", errors="ignore").splitlines() if l.strip()]
        res["py_err_tail"] = err_lines[-3:]
    return res


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    env = load_env(root / ".env")

    mode = env.get("TRADING_MODE", "paper").upper()
    live_flag = env.get("ENABLE_LIVE_TRADING", "false").lower() == "true"
    algo = env.get("ALGO_MODE", "medium").upper()
    strategy = env.get("STRATEGY", "adaptive_quant")
    req_trend = env.get("REQUIRE_PRIMARY_TREND", "(profile default)")
    symbols = env.get("TRADING_SYMBOLS", "-")
    tfs = env.get("TRADING_TIMEFRAME", "-")

    print(clr("=" * 72, B_CYAN))
    print(clr("  DELTA EXCHANGE TRADING BOT - LIVE STATUS & P/L SCAN", B_CYAN))
    print(clr("=" * 72, B_CYAN))
    print(f"{clr('Scan Time      :', B_WHITE)} {clr(datetime.now().strftime('%Y-%m-%d %H:%M:%S %Z').strip(), CYAN)}")
    mode_tag = clr(mode, B_GREEN if mode == "LIVE" else B_YELLOW)
    algo_tag = clr(algo, B_YELLOW if algo in ("HIGH", "MAX_HIGH", "ULTRA_HIGH") else CYAN)
    print(f"{clr('Mode / Algo    :', B_WHITE)} {mode_tag} {clr(f'(ENABLE_LIVE_TRADING={live_flag})', DIM)} | ALGO_MODE={algo_tag}")
    print(f"{clr('Strategy / MTF :', B_WHITE)} {clr(strategy, CYAN)} | REQUIRE_PRIMARY_TREND={clr(req_trend, YELLOW)}")
    print(f"{clr('Timeframes     :', B_WHITE)} {tfs}")
    print(f"{clr('Symbols        :', B_WHITE)} {clr(symbols, MAGENTA)}")

    # Optional process metadata injected by status.sh / status.ps1
    proc_info = os.environ.get("BOT_PROCESS_STATUS", "").strip()
    if proc_info:
        colored_proc = proc_info.replace("RUNNING", clr("RUNNING", B_GREEN)).replace("STOPPED", clr("STOPPED", B_RED))
        print(f"{clr('Processes      :', B_WHITE)} {colored_proc}")

    # Database scan
    db_path = resolve_db_path(root, env.get("DATABASE_URL", "sqlite://data/trading.db"))
    db = fetch_db_summary(db_path)

    ks_file = root / env.get("KILL_SWITCH_FILE", "data/KILL_SWITCH")
    ks_db = (db.get("kill_switch") or {}).get("active", 0)
    ks_active = bool(ks_db or ks_file.exists())
    ks_badge = clr("ACTIVE", B_RED) if ks_active else clr("OFF", B_GREEN)
    print(f"{clr('Kill Switch    :', B_WHITE)} {ks_badge} {clr(f'(DB={ks_db}, File={ks_file.exists()})', DIM)}")

    # Live Exchange REST scan (read-only)
    base_url = env.get("DELTA_BASE_URL", "https://api.india.delta.exchange")
    api_key = env.get("DELTA_API_KEY", "")
    api_secret = env.get("DELTA_API_SECRET", "")

    ex_balances: list[dict[str, Any]] = []
    ex_positions: list[dict[str, Any]] = []
    ex_open_orders: list[dict[str, Any]] = []
    ex_history: list[dict[str, Any]] = []
    ex_txs: list[dict[str, Any]] = []
    ex_err: str | None = None

    if api_key and api_secret:
        try:
            ex_balances = delta_get(base_url, api_key, api_secret, "/v2/wallet/balances").get("result", [])
            ex_positions = [
                p for p in delta_get(base_url, api_key, api_secret, "/v2/positions/margined").get("result", [])
                if abs(float(p.get("size") or 0)) > 0
            ]
            ex_open_orders = delta_get(base_url, api_key, api_secret, "/v2/orders", "states=open,pending").get("result", [])
            ex_history = delta_get(base_url, api_key, api_secret, "/v2/orders/history", "page_size=100").get("result", [])
            ex_txs = delta_get(base_url, api_key, api_secret, "/v2/wallet/transactions", "page_size=50").get("result", [])
        except urllib.error.URLError as exc:
            ex_err = f"Network/API unreachable: {exc.reason}"
        except Exception as exc:
            ex_err = f"REST error: {exc}"
    else:
        ex_err = "API credentials not configured in .env"

    print(f"\n{clr('--- BALANCE & EQUITY ---', B_CYAN)}")
    if ex_err:
        print(f"Exchange Sync  : {clr(f'OFFLINE/FALLBACK ({ex_err})', B_YELLOW)}")
    else:
        for b in ex_balances:
            bal = float(b.get("balance") or 0)
            avail = float(b.get("available_balance") or 0)
            om = float(b.get("order_margin") or 0)
            pm = float(b.get("position_margin") or 0)
            if bal != 0 or b.get("asset_symbol") in ("USD", "USDT"):
                sym_lbl = b.get("asset_symbol")
                print(
                    f"Live Wallet ({clr(sym_lbl, CYAN)}): Balance={clr(f'{bal:.8f}', B_GREEN)} | "
                    f"Available={clr(f'{avail:.8f}', GREEN)} | PosMargin={pm:.6f} | OrderMargin={om:.6f}"
                )

    last_bal = db.get("last_balance")
    first_bal = db.get("first_balance")
    risk_st = db.get("risk_state")
    if last_bal:
        upnl = float(last_bal["unrealized_pnl"] or 0)
        eq_str = f"{last_bal['account_equity']:.8f} {last_bal['asset_symbol']}"
        print(
            f"DB Snapshot    : Equity={clr(eq_str, B_WHITE)} "
            f"| UnrealizedPnL={fmt_pnl(upnl, 6, '')} | At={clr(fmt_ts(last_bal['recorded_at']), DIM)}"
        )
    if risk_st and last_bal:
        peak = float(risk_st.get("peak_equity") or 0)
        eq = float(last_bal.get("account_equity") or 0)
        dd = max(0.0, ((peak - eq) / peak * 100.0) if peak > 0 else 0.0)
        dd_col = B_GREEN if dd < 2.0 else (B_YELLOW if dd < 6.0 else B_RED)
        print(f"Peak / Drawdown: Peak={peak:.8f} | Current Drawdown={clr(f'{dd:.2f}%', dd_col)}")

    print(f"\n{clr('--- OPEN POSITIONS & PROTECTIVE ORDERS ---', B_CYAN)}")
    if not ex_err:
        pos_cnt = clr(len(ex_positions), B_GREEN if ex_positions else DIM)
        ord_cnt = clr(len(ex_open_orders), B_CYAN if ex_open_orders else DIM)
        print(f"Exchange Open Positions: {pos_cnt}")
        for p in ex_positions:
            sz = float(p.get("size") or 0)
            side = clr("LONG", B_GREEN) if sz > 0 else clr("SHORT", B_RED)
            up = float(p.get("unrealized_pnl") or 0)
            print(
                f"  - {clr(p.get('product_symbol'), MAGENTA)} | {side} x{abs(int(sz))} | Entry={p.get('entry_price')} "
                f"| Mark={p.get('mark_price')} | UPnL={fmt_pnl(up, 6, '')} | Margin={p.get('margin')}"
            )
        print(f"Exchange Open Orders   : {ord_cnt}")
        for o in ex_open_orders:
            sd = clr(o.get("side"), GREEN if o.get("side") == "buy" else RED)
            print(
                f"  - {clr(o.get('product_symbol'), MAGENTA)} | {sd} x{o.get('size')} "
                f"| Type={o.get('stop_order_type') or o.get('order_type')} | Stop={o.get('stop_price')} | State={clr(o.get('state'), YELLOW)}"
            )
    else:
        db_open = db.get("open_trades") or []
        print(f"Local DB Open Trades   : {clr(len(db_open), B_YELLOW if db_open else DIM)}")
        for t in db_open:
            sd = clr(t["side"].upper(), B_GREEN if t["side"] == "long" else B_RED)
            print(
                f"  - {clr(t['symbol'], MAGENTA)} | {sd} x{t['quantity']} | Entry={t['entry_price']} "
                f"| SL={clr(t['stop_loss'], RED)} | TP={clr(t['take_profit'], GREEN)} | Opened={fmt_ts(t['opened_at'])}"
            )

    print(f"\n{clr('--- PROFIT & LOSS (BOT TRADES) ---', B_CYAN)}")
    db_cids = db.get("db_order_cids") or set()
    bot_orders = [
        o for o in ex_history
        if ((o.get("meta_data") or {}).get("source") == "api")
        or str(o.get("client_order_id") or "").startswith(BOT_ORDER_PREFIXES)
        or (o.get("client_order_id") in db_cids)
    ]
    if bot_orders:
        gross_pnl = sum(float((o.get("meta_data") or {}).get("pnl") or 0) for o in bot_orders)
        total_fees = sum(float(o.get("paid_commission") or 0) for o in bot_orders)
        net_trade_pnl = sum(float((o.get("meta_data") or {}).get("net_pnl") or 0) for o in bot_orders)
        start_iso = (first_bal or {}).get("recorded_at", "")
        funding = sum(
            float(t.get("amount") or 0)
            for t in ex_txs
            if t.get("transaction_type") == "funding" and (not start_iso or str(t.get("created_at", "")) >= start_iso[:19])
        )
        exits = [
            o for o in sorted(bot_orders, key=lambda x: x.get("created_at", ""), reverse=True)
            if o.get("state") == "closed" and float((o.get("meta_data") or {}).get("pnl") or 0) != 0
        ]
        wins = sum(1 for o in exits if float((o.get("meta_data") or {}).get("pnl") or 0) > 0)
        losses = len(exits) - wins
        wl_str = f"{clr(f'{wins}W', B_GREEN)} / {clr(f'{losses}L', B_RED)}"
        print(f"Exchange Bot Orders    : {len(bot_orders)} orders ({len(exits)} exits: {wl_str})")
        print(f"Gross P&L              : {fmt_pnl(gross_pnl)}")
        print(f"Total Fees (Comm+GST)  : {clr(f'{-total_fees:+.8f} USD', YELLOW)}")
        print(f"Net Trade P&L          : {fmt_pnl(net_trade_pnl)}")
        print(f"Funding (Since Start)  : {fmt_pnl(funding)}")
        print(f"Net Account P&L        : {fmt_pnl(net_trade_pnl + funding)}")
        if exits:
            print(clr("Recent Exchange Exits  :", B_WHITE))
            for o in exits[:5]:
                md = o.get("meta_data") or {}
                gp = float(md.get("pnl") or 0)
                np_val = float(md.get("net_pnl") or 0)
                sym_pad = f"{o.get('product_symbol'):11s}"
                print(
                    f"  - {clr(fmt_ts(o.get('created_at')), DIM)} | {clr(sym_pad, MAGENTA)} | "
                    f"{o.get('side'):4s} x{str(o.get('size')):3s} @ {str(o.get('average_fill_price')):10s} | "
                    f"Gross={fmt_pnl(gp, 6, '')} | Net(exit)={fmt_pnl(np_val, 6, '')}"
                )
    elif db.get("exists"):
        db_pnl = db.get("db_closed_pnl", 0.0)
        print(f"DB Closed Trades       : {db.get('db_closed_count', 0)} | Net PnL={fmt_pnl(db_pnl)}")

    if db.get("daily_pnl"):
        dp = db["daily_pnl"]
        w_str = clr(f"W={dp['wins_count']}", GREEN)
        l_str = clr(f"L={dp['losses_count']}", RED)
        print(
            f"Today Daily Stats (UTC): Date={dp['trading_date']} | Realized={fmt_pnl(float(dp['realized_pnl']), 6, '')} "
            f"| Trades={dp['trades_count']} ({w_str}, {l_str}, Halted={bool(dp['daily_loss_halted'])})"
        )

    print(f"\n{clr('--- SIGNALS, LOGS & HEALTH ---', B_CYAN)}")
    err_cnt = db.get("api_error_count", 0)
    print(f"DB API Errors          : {clr(err_cnt, B_GREEN if err_cnt == 0 else B_RED)}")
    if db.get("last_api_error"):
        e = db["last_api_error"]
        err_msg = f"{fmt_ts(e['created_at'])} {e['endpoint']} ({e['status_code']}): {e['error_message']}"
        print(f"Last API Error         : {clr(err_msg, RED)}")

    sigs = db.get("recent_signals") or []
    if sigs:
        print(clr("Latest Signals (DB)    :", B_WHITE))
        for s in sigs[:3]:
            st = clr("APPROVED", B_GREEN) if s["approved_by_risk"] else clr(f"REJECTED ({s['rejection_reason']})", YELLOW)
            act = clr(s["action"], B_GREEN if s["action"] == "BUY" else B_RED)
            print(f"  - {clr(fmt_ts(s['created_at']), DIM)} | {clr(s['symbol'], MAGENTA)} {s['timeframe']} {act} -> {st}")

    logs = scan_logs(root / env.get("LOG_DIR", "logs"))
    if logs.get("latest_bot_log"):
        ws = logs.get("ws_status", {})
        pub_st = clr(ws.get("public"), B_GREEN if ws.get("public") == "connected" else B_YELLOW)
        priv_st = clr(ws.get("private"), B_GREEN if ws.get("private") == "connected" else B_YELLOW)
        print(
            f"Log File               : {clr(logs['latest_bot_log'], CYAN)} ({logs['latest_bot_lines']} lines) "
            f"| Last Event={clr(fmt_ts(logs.get('last_bot_event')), DIM)}"
        )
        print(
            f"WebSockets (from log)  : Public={pub_st} | Private={priv_st} "
            f"| ChannelsAck={ws.get('channels')}"
        )
        for w in logs.get("recent_warns") or []:
            print(f"  {clr(w, YELLOW)}")
    for err in logs.get("py_err_tail") or []:
        print(f"  {clr(f'[PY_ERR] {err}', B_RED)}")

    print(clr("=" * 72, B_CYAN))
    return 0


if __name__ == "__main__":
    sys.exit(main())
