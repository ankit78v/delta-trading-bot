"""Chronological, zero-look-ahead Python backtesting & validation engine."""

from __future__ import annotations

import math
from dataclasses import dataclass

import numpy as np
import pandas as pd

from backtesting.validation import run_monte_carlo_simulation, summarize_regime_breakdown
from indicators.technical import add_all_indicators
from signal_engine.service import CandleInput, _candles_to_enriched_df
from strategies.base import AlgoMode, StrategyParameters
from strategies.registry import get_strategy

_UTILIZATION_BY_MODE: dict[AlgoMode, float] = {
    "low": 15.0,
    "medium": 25.0,
    "high": 35.0,
    "max_high": 45.0,
    "ultra_high": 40.0,
    "auto_select": 45.0,
}

_PROTECTIVE_TUNING_BY_MODE: dict[AlgoMode, tuple[float, float, float]] = {
    # (break_even_trigger_r, trailing_start_r, trailing_atr_mult)
    "low": (1.50, 1.95, 1.25),
    "medium": (1.50, 1.85, 1.20),
    "high": (1.50, 1.85, 1.20),
    "max_high": (1.50, 1.85, 1.20),
    "ultra_high": (1.30, 1.50, 1.00),
    "auto_select": (1.50, 1.85, 1.20),
}


@dataclass(frozen=True)
class SimulatedTrade:
    side: str
    entry_time: int
    exit_time: int
    entry_price: float
    exit_price: float
    quantity: float
    gross_pnl: float
    fees: float
    slippage: float
    net_pnl: float
    exit_reason: str
    split: str
    regime: str = "UNCERTAIN"
    r_multiple: float = 0.0


@dataclass(frozen=True)
class PerformanceMetrics:
    total_trades: int
    winning_trades: int
    losing_trades: int
    win_rate_pct: float
    net_pnl: float
    gross_profit: float
    gross_loss: float
    max_drawdown_abs: float
    max_drawdown_pct: float
    profit_factor: float
    average_profit: float
    average_loss: float
    sharpe_ratio: float
    total_fees: float
    total_slippage: float
    long_trades: int
    long_wins: int
    long_net_pnl: float
    short_trades: int
    short_wins: int
    short_net_pnl: float
    final_equity: float
    sortino_ratio: float = 0.0
    avg_r_multiple: float = 0.0
    risk_of_ruin_pct: float = 0.0


@dataclass(frozen=True)
class BacktestOutput:
    symbol: str
    timeframe: str
    strategy_name: str
    algo_mode: AlgoMode
    full_metrics: PerformanceMetrics
    train_metrics: PerformanceMetrics
    test_metrics: PerformanceMetrics
    trades: list[SimulatedTrade]
    summary_report: str
    validation_report: str = ""


@dataclass(frozen=True)
class PortfolioSimulatedTrade:
    symbol: str
    side: str
    entry_time: int
    exit_time: int
    entry_price: float
    exit_price: float
    quantity: float
    gross_pnl: float
    fees: float
    slippage: float
    net_pnl: float
    exit_reason: str
    split: str
    regime: str = "UNCERTAIN"
    r_multiple: float = 0.0
    equity_before: float = 0.0
    equity_after: float = 0.0
    algo_mode: str = "medium"


@dataclass(frozen=True)
class PortfolioBacktestOutput:
    symbols: list[str]
    timeframe: str
    strategy_name: str
    algo_mode: AlgoMode
    initial_capital: float
    final_equity: float
    auto_compound: bool
    full_metrics: PerformanceMetrics
    train_metrics: PerformanceMetrics
    test_metrics: PerformanceMetrics
    per_symbol_metrics: dict[str, PerformanceMetrics]
    trades: list[PortfolioSimulatedTrade]
    open_positions_at_end: int
    summary_report: str


def _compute_position_quantity(
    sizing_equity: float,
    risk_per_trade_pct: float,
    size_multiplier: float,
    sl_dist: float,
    entry_px: float,
    contract_value: float,
    fee_rate: float,
    slippage_frac: float,
    funding_frac: float,
    util_pct: float,
    leverage: float = 1.0,
    max_symbol_exposure_pct: float = 100.0,
    used_portfolio_margin: float = 0.0,
    open_portfolio_risk: float = 0.0,
    max_portfolio_risk_pct: float = 100.0,
) -> tuple[int, float, float]:
    """Computes integer contract quantity and margin respecting compounding & portfolio caps."""
    if sizing_equity <= 0.0:
        return 0, 0.0, 0.0

    risk_budget = sizing_equity * (risk_per_trade_pct / 100.0) * size_multiplier
    if max_portfolio_risk_pct < 100.0:
        max_risk_dollars = sizing_equity * (max_portfolio_risk_pct / 100.0)
        if open_portfolio_risk + risk_budget > max_risk_dollars + 1e-9:
            return 0, 0.0, 0.0

    risk_per_contract = (
        sl_dist + entry_px * (2 * fee_rate + 2 * slippage_frac + funding_frac)
    ) * contract_value
    if risk_per_contract <= 0:
        return 0, 0.0, 0.0

    notional_per_contract = entry_px * contract_value
    if leverage > 1.0:
        margin_per_contract = (notional_per_contract / leverage) + (
            notional_per_contract * fee_rate
        )
    else:
        margin_per_contract = notional_per_contract
    if margin_per_contract <= 0:
        return 0, 0.0, 0.0

    qty_by_risk = math.floor(risk_budget / risk_per_contract)
    max_total_margin = sizing_equity * (util_pct / 100.0)
    rem_total_margin = max(0.0, max_total_margin - used_portfolio_margin)
    max_sym_margin = sizing_equity * (max_symbol_exposure_pct / 100.0)
    allowed_margin = min(rem_total_margin, max_sym_margin)
    max_qty = math.floor(allowed_margin / margin_per_contract)
    qty = min(qty_by_risk, max_qty)
    if qty < 1:
        return 0, 0.0, 0.0

    return qty, qty * margin_per_contract, qty * risk_per_contract


def _evaluate_open_position_bar(
    pos: dict,
    next_open: float,
    next_high: float,
    next_low: float,
    next_ts: int,
    fee_rate: float,
    slippage_frac: float,
    funding_frac: float,
    contract_value: float,
    enable_break_even: bool,
    enable_trailing_stop: bool,
    be_trigger_r: float,
    trail_start_r: float,
    trail_atr_mult: float,
) -> tuple[SimulatedTrade | None, dict]:
    """Evaluates SL/TP/BE/trailing-stop on one OHLC bar for an open simulated position."""
    exit_price: float | None = None
    exit_reason: str | None = None

    if pos["side"] == "long":
        if next_low <= pos["sl"]:
            exit_price = min(next_open, pos["sl"]) * (1.0 - slippage_frac)
            exit_reason = "STOP_LOSS"
        elif next_high >= pos["tp"]:
            exit_price = max(next_open, pos["tp"]) * (1.0 - slippage_frac)
            exit_reason = "TAKE_PROFIT"
        else:
            pos["highest"] = max(pos["highest"], next_high)
            r_dist = pos["risk_dist"]
            if (
                enable_break_even
                and not pos["be_moved"]
                and (next_high - pos["entry"]) >= be_trigger_r * r_dist
            ):
                be = pos["entry"] * (1.0 + 2.0 * fee_rate + 2.0 * slippage_frac)
                if be > pos["sl"]:
                    pos["sl"] = be
                    pos["be_moved"] = True
            if enable_trailing_stop and (next_high - pos["entry"]) >= trail_start_r * r_dist:
                trail = pos["highest"] - trail_atr_mult * pos["atr"]
                if trail > pos["sl"]:
                    pos["sl"] = trail
    else:
        if next_high >= pos["sl"]:
            exit_price = max(next_open, pos["sl"]) * (1.0 + slippage_frac)
            exit_reason = "STOP_LOSS"
        elif next_low <= pos["tp"]:
            exit_price = min(next_open, pos["tp"]) * (1.0 + slippage_frac)
            exit_reason = "TAKE_PROFIT"
        else:
            pos["lowest"] = min(pos["lowest"], next_low)
            r_dist = pos["risk_dist"]
            if (
                enable_break_even
                and not pos["be_moved"]
                and (pos["entry"] - next_low) >= be_trigger_r * r_dist
            ):
                be = pos["entry"] * (1.0 - 2.0 * fee_rate - 2.0 * slippage_frac)
                if be < pos["sl"]:
                    pos["sl"] = be
                    pos["be_moved"] = True
            if enable_trailing_stop and (pos["entry"] - next_low) >= trail_start_r * r_dist:
                trail = pos["lowest"] + trail_atr_mult * pos["atr"]
                if trail < pos["sl"]:
                    pos["sl"] = trail

    if exit_price is None or exit_reason is None:
        return None, pos

    qty = pos["qty"]
    gross_pnl = (
        (exit_price - pos["entry"]) * qty * contract_value
        if pos["side"] == "long"
        else (pos["entry"] - exit_price) * qty * contract_value
    )
    exit_fee = abs(exit_price * qty * contract_value * fee_rate)
    exit_slip = abs(exit_price * qty * contract_value * slippage_frac)
    funding_cost = abs(pos["entry"] * qty * contract_value * funding_frac)
    total_fees = pos["entry_fee"] + exit_fee + funding_cost
    total_slip = pos["entry_slip"] + exit_slip
    net_pnl = gross_pnl - total_fees
    r_mult = net_pnl / max(pos["risk_dollars"], 1e-9)

    trade = SimulatedTrade(
        side=pos["side"],
        entry_time=pos["entry_time"],
        exit_time=next_ts,
        entry_price=pos["entry"],
        exit_price=exit_price,
        quantity=qty,
        gross_pnl=gross_pnl,
        fees=total_fees,
        slippage=total_slip,
        net_pnl=net_pnl,
        exit_reason=exit_reason,
        split=pos["split"],
        regime=pos["regime"],
        r_multiple=r_mult,
    )
    return trade, pos


def _simulate_slice(
    symbol: str,
    enriched: pd.DataFrame,
    mtf_enriched: dict[str, pd.DataFrame] | None,
    params: StrategyParameters,
    start_idx: int,
    end_idx: int,
    split_fn,
    initial_capital: float,
    risk_per_trade_pct: float,
    fee_rate: float,
    slippage_bps: float,
    funding_rate_bps: float,
    enable_trailing_stop: bool,
    enable_break_even: bool,
    contract_value: float,
    util_pct: float,
    auto_compound: bool = True,
    leverage: float = 1.0,
) -> list[SimulatedTrade]:
    strategy = get_strategy(params.strategy_name)
    be_trigger_r, trail_start_r, trail_atr_mult = _PROTECTIVE_TUNING_BY_MODE.get(
        params.algo_mode, (0.7, 1.4, 1.2)
    )
    slippage_frac = slippage_bps / 10_000.0
    funding_frac = funding_rate_bps / 10_000.0

    trades: list[SimulatedTrade] = []
    equity = float(initial_capital)
    pos: dict | None = None
    last_signal_bar_idx = -10_000

    for i in range(start_idx, end_idx):
        split_label = split_fn(i)
        next_bar = enriched.iloc[i + 1]
        next_open = float(next_bar["open"])
        next_high = float(next_bar["high"])
        next_low = float(next_bar["low"])
        next_ts = int(next_bar["timestamp"])

        if pos is not None:
            closed_trade, pos = _evaluate_open_position_bar(
                pos=pos,
                next_open=next_open,
                next_high=next_high,
                next_low=next_low,
                next_ts=next_ts,
                fee_rate=fee_rate,
                slippage_frac=slippage_frac,
                funding_frac=funding_frac,
                contract_value=contract_value,
                enable_break_even=enable_break_even,
                enable_trailing_stop=enable_trailing_stop,
                be_trigger_r=be_trigger_r,
                trail_start_r=trail_start_r,
                trail_atr_mult=trail_atr_mult,
            )
            if closed_trade is not None:
                equity += closed_trade.net_pnl
                trades.append(closed_trade)
                pos = None
                continue

        if pos is None and (i - last_signal_bar_idx) > params.cooldown_candles:
            window = enriched.iloc[: i + 1]
            sig = strategy.evaluate(
                window,
                symbol=symbol,
                params=params,
                mtf_data=mtf_enriched if mtf_enriched else None,
            )
            if sig.action in ("BUY", "SELL") and sig.indicators.atr_14 > 0:
                side = "long" if sig.action == "BUY" else "short"
                entry_px = (
                    next_open * (1.0 + slippage_frac)
                    if side == "long"
                    else next_open * (1.0 - slippage_frac)
                )
                sl_dist = abs(sig.entry_price - sig.stop_loss_price)
                tp_dist = abs(sig.take_profit_price - sig.entry_price)
                sl_px = entry_px - sl_dist if side == "long" else entry_px + sl_dist
                tp_px = entry_px + tp_dist if side == "long" else entry_px - tp_dist

                sizing_equity = max(
                    0.0, equity if auto_compound else min(equity, initial_capital)
                )
                qty, _, risk_dollars = _compute_position_quantity(
                    sizing_equity=sizing_equity,
                    risk_per_trade_pct=risk_per_trade_pct,
                    size_multiplier=sig.position_size_multiplier,
                    sl_dist=sl_dist,
                    entry_px=entry_px,
                    contract_value=contract_value,
                    fee_rate=fee_rate,
                    slippage_frac=slippage_frac,
                    funding_frac=funding_frac,
                    util_pct=util_pct,
                    leverage=leverage,
                )
                if qty < 1:
                    continue

                last_signal_bar_idx = i
                entry_fee = abs(entry_px * qty * contract_value * fee_rate)
                entry_slip = abs(entry_px * qty * contract_value * slippage_frac)
                pos = {
                    "side": side,
                    "entry_time": next_ts,
                    "entry": entry_px,
                    "sl": sl_px,
                    "tp": tp_px,
                    "qty": float(qty),
                    "atr": sig.indicators.atr_14,
                    "risk_dist": sl_dist,
                    "risk_dollars": risk_dollars,
                    "highest": entry_px,
                    "lowest": entry_px,
                    "be_moved": False,
                    "entry_fee": entry_fee,
                    "entry_slip": entry_slip,
                    "split": split_label,
                    "regime": sig.regime,
                }

    return trades


def run_backtest(
    symbol: str,
    candles: list[CandleInput],
    params: StrategyParameters,
    initial_capital: float = 1000.0,
    risk_per_trade_pct: float = 0.5,
    fee_rate: float = 0.0005,
    slippage_bps: float = 5.0,
    train_ratio: float = 0.7,
    enable_trailing_stop: bool = True,
    enable_break_even: bool = True,
    contract_value: float = 0.001,
    max_capital_utilization_pct: float | None = None,
    mtf_candles: dict[str, list[CandleInput]] | None = None,
    funding_rate_bps: float = 1.0,
    auto_compound: bool = True,
    leverage: float = 1.0,
) -> BacktestOutput:
    if len(candles) < 80:
        raise ValueError(f"Backtest requires at least 80 candles (got {len(candles)})")

    df = pd.DataFrame(
        [
            {
                "timestamp": c.timestamp,
                "open": float(c.open),
                "high": float(c.high),
                "low": float(c.low),
                "close": float(c.close),
                "volume": float(c.volume),
            }
            for c in candles
        ]
    )
    df = df.sort_values("timestamp").drop_duplicates(subset=["timestamp"]).reset_index(drop=True)
    enriched = add_all_indicators(df)

    mtf_enriched: dict[str, pd.DataFrame] = {}
    if mtf_candles:
        for tf, bars in mtf_candles.items():
            if bars:
                mtf_enriched[tf] = _candles_to_enriched_df(bars, True)

    strategy = get_strategy(params.strategy_name)
    n = len(enriched)
    split_idx = max(strategy.min_candles + 5, min(n - 10, int(n * train_ratio)))

    util_pct = (
        max_capital_utilization_pct
        if max_capital_utilization_pct and max_capital_utilization_pct > 0
        else _UTILIZATION_BY_MODE.get(params.algo_mode, 25.0)
    )

    trades = _simulate_slice(
        symbol=symbol,
        enriched=enriched,
        mtf_enriched=mtf_enriched if mtf_enriched else None,
        params=params,
        start_idx=strategy.min_candles,
        end_idx=n - 1,
        split_fn=lambda idx: "train" if idx < split_idx else "test",
        initial_capital=initial_capital,
        risk_per_trade_pct=risk_per_trade_pct,
        fee_rate=fee_rate,
        slippage_bps=slippage_bps,
        funding_rate_bps=funding_rate_bps,
        enable_trailing_stop=enable_trailing_stop,
        enable_break_even=enable_break_even,
        contract_value=contract_value,
        util_pct=util_pct,
        auto_compound=auto_compound,
        leverage=leverage,
    )

    train_trades = [t for t in trades if t.split == "train"]
    test_trades = [t for t in trades if t.split == "test"]

    mc = run_monte_carlo_simulation([t.net_pnl for t in trades], initial_capital)
    full_m = compute_metrics(trades, initial_capital, mc.risk_of_ruin_pct)
    train_m = compute_metrics(train_trades, initial_capital, mc.risk_of_ruin_pct)
    test_m = compute_metrics(
        test_trades, train_m.final_equity if train_trades else initial_capital, mc.risk_of_ruin_pct
    )

    # Walk-Forward Rolling Window validation (3 folds)
    wf_lines = ["Walk-Forward / Rolling-Window Summary:"]
    fold_span = max(30, (n - strategy.min_candles - 2) // 3)
    for fold_idx in range(3):
        f_start = strategy.min_candles + fold_idx * fold_span
        f_end = min(n - 1, f_start + fold_span)
        if f_end - f_start < 20:
            continue
        fold_trades = [
            t for t in trades
            if int(enriched.iloc[f_start]["timestamp"]) <= t.entry_time <= int(enriched.iloc[f_end]["timestamp"])
        ]
        fm = compute_metrics(fold_trades, initial_capital)
        wf_lines.append(
            f"  - Window {fold_idx + 1}: Trades={fm.total_trades}, WinRate={fm.win_rate_pct:.1f}%, PF={fm.profit_factor:.2f}, MaxDD={fm.max_drawdown_pct:.2f}%, Net={fm.net_pnl:+.4f}"
        )

    # Parameter sensitivity stability check (nearby SL/TP perturbations)
    sens_lines = ["Parameter Sensitivity Check (Out-of-Sample Stability):"]
    for sl_delta, tp_delta in ((-0.2, -0.3), (0.0, 0.0), (0.2, 0.3)):
        p_test = StrategyParameters(
            strategy_name=params.strategy_name,
            timeframe=params.timeframe,
            use_closed_candles_only=params.use_closed_candles_only,
            algo_mode=params.algo_mode,
            min_confirmations=params.min_confirmations,
            min_adx=params.min_adx,
            cooldown_candles=params.cooldown_candles,
            require_primary_trend=params.require_primary_trend,
            rsi_buy_min=params.rsi_buy_min,
            rsi_buy_max=params.rsi_buy_max,
            rsi_sell_min=params.rsi_sell_min,
            rsi_sell_max=params.rsi_sell_max,
            min_volume_ratio=params.min_volume_ratio,
            atr_sl_multiplier=max(0.8, params.atr_sl_multiplier + sl_delta),
            atr_tp_multiplier=max(1.2, params.atr_tp_multiplier + tp_delta),
            min_risk_reward=params.min_risk_reward,
            fee_rate=fee_rate,
            slippage_bps=slippage_bps,
            funding_rate_bps=funding_rate_bps,
            enable_ai_assist=params.enable_ai_assist,
        )
        s_trades = _simulate_slice(
            symbol, enriched, mtf_enriched if mtf_enriched else None, p_test,
            split_idx, n - 1, lambda _: "test", initial_capital, risk_per_trade_pct,
            fee_rate, slippage_bps, funding_rate_bps, enable_trailing_stop, enable_break_even,
            contract_value, util_pct, auto_compound, leverage,
        )
        sm = compute_metrics(s_trades, initial_capital)
        sens_lines.append(
            f"  - SL={p_test.atr_sl_multiplier:.1f}x / TP={p_test.atr_tp_multiplier:.1f}x -> OOS Trades={sm.total_trades}, PF={sm.profit_factor:.2f}, Net={sm.net_pnl:+.4f}"
        )

    validation_report = "\n".join(
        [
            f"Monte Carlo ({mc.iterations} runs): Median MaxDD={mc.median_max_drawdown_pct:.2f}%, P95 MaxDD={mc.p95_max_drawdown_pct:.2f}%, RiskOfRuin={mc.risk_of_ruin_pct:.2f}%, P5..P95 Equity=[{mc.p5_final_equity:.2f}, {mc.p95_final_equity:.2f}]",
            "\n".join(wf_lines),
            "\n".join(sens_lines),
            summarize_regime_breakdown(trades),
        ]
    )

    report = format_backtest_report(
        symbol=symbol,
        timeframe=params.timeframe,
        strategy_name=params.strategy_name,
        algo_mode=params.algo_mode,
        full=full_m,
        train=train_m,
        test=test_m,
        validation_report=validation_report,
    )

    return BacktestOutput(
        symbol=symbol,
        timeframe=params.timeframe,
        strategy_name=params.strategy_name,
        algo_mode=params.algo_mode,
        full_metrics=full_m,
        train_metrics=train_m,
        test_metrics=test_m,
        trades=trades,
        summary_report=report,
        validation_report=validation_report,
    )


def compute_metrics(
    trades: list[SimulatedTrade],
    starting_capital: float,
    risk_of_ruin_pct: float = 0.0,
) -> PerformanceMetrics:
    if not trades:
        return PerformanceMetrics(
            total_trades=0, winning_trades=0, losing_trades=0, win_rate_pct=0.0,
            net_pnl=0.0, gross_profit=0.0, gross_loss=0.0,
            max_drawdown_abs=0.0, max_drawdown_pct=0.0, profit_factor=0.0,
            average_profit=0.0, average_loss=0.0, sharpe_ratio=0.0,
            total_fees=0.0, total_slippage=0.0,
            long_trades=0, long_wins=0, long_net_pnl=0.0,
            short_trades=0, short_wins=0, short_net_pnl=0.0,
            final_equity=starting_capital, sortino_ratio=0.0,
            avg_r_multiple=0.0, risk_of_ruin_pct=risk_of_ruin_pct,
        )

    wins = [t for t in trades if t.net_pnl > 0]
    losses = [t for t in trades if t.net_pnl <= 0]
    gross_profit = sum(t.net_pnl for t in wins)
    gross_loss = abs(sum(t.net_pnl for t in losses))
    net_pnl = sum(t.net_pnl for t in trades)

    equity = starting_capital
    peak = starting_capital
    max_dd_abs = 0.0
    max_dd_pct = 0.0
    returns: list[float] = []

    for t in trades:
        prev_eq = max(equity, 1e-9)
        equity += t.net_pnl
        returns.append(t.net_pnl / prev_eq)
        if equity > peak:
            peak = equity
        dd_abs = peak - equity
        dd_pct = (dd_abs / peak) * 100.0 if peak > 0 else 0.0
        max_dd_abs = max(max_dd_abs, dd_abs)
        max_dd_pct = max(max_dd_pct, dd_pct)

    ret_arr = np.array(returns, dtype=float)
    mean_ret = float(np.mean(ret_arr))
    std = float(np.std(ret_arr, ddof=1)) if len(ret_arr) > 1 else 0.0
    sharpe = (mean_ret / std) * math.sqrt(len(ret_arr)) if std > 1e-12 else 0.0

    downside = ret_arr[ret_arr < 0.0]
    down_std = float(np.sqrt(np.mean(downside ** 2))) if len(downside) > 0 else 0.0
    sortino = (mean_ret / down_std) * math.sqrt(len(ret_arr)) if down_std > 1e-12 else 0.0

    profit_factor = (
        gross_profit / gross_loss
        if gross_loss > 0
        else (999.0 if gross_profit > 0 else 0.0)
    )

    long_t = [t for t in trades if t.side == "long"]
    short_t = [t for t in trades if t.side == "short"]
    avg_r = float(np.mean([t.r_multiple for t in trades]))

    return PerformanceMetrics(
        total_trades=len(trades),
        winning_trades=len(wins),
        losing_trades=len(losses),
        win_rate_pct=(len(wins) / len(trades)) * 100.0,
        net_pnl=net_pnl,
        gross_profit=gross_profit,
        gross_loss=gross_loss,
        max_drawdown_abs=max_dd_abs,
        max_drawdown_pct=max_dd_pct,
        profit_factor=profit_factor,
        average_profit=(gross_profit / len(wins)) if wins else 0.0,
        average_loss=(gross_loss / len(losses)) if losses else 0.0,
        sharpe_ratio=sharpe,
        total_fees=sum(t.fees for t in trades),
        total_slippage=sum(t.slippage for t in trades),
        long_trades=len(long_t),
        long_wins=sum(1 for t in long_t if t.net_pnl > 0),
        long_net_pnl=sum(t.net_pnl for t in long_t),
        short_trades=len(short_t),
        short_wins=sum(1 for t in short_t if t.net_pnl > 0),
        short_net_pnl=sum(t.net_pnl for t in short_t),
        final_equity=equity,
        sortino_ratio=sortino,
        avg_r_multiple=avg_r,
        risk_of_ruin_pct=risk_of_ruin_pct,
    )


def format_backtest_report(
    symbol: str,
    timeframe: str,
    strategy_name: str,
    algo_mode: AlgoMode,
    full: PerformanceMetrics,
    train: PerformanceMetrics,
    test: PerformanceMetrics,
    validation_report: str = "",
) -> str:
    def block(title: str, m: PerformanceMetrics) -> str:
        return (
            f"--- {title} ---\n"
            f"Total Trades      : {m.total_trades} (Wins: {m.winning_trades}, Losses: {m.losing_trades})\n"
            f"Win Rate          : {m.win_rate_pct:.2f}%\n"
            f"Net P&L           : {m.net_pnl:.4f} (Final Equity: {m.final_equity:.4f})\n"
            f"Gross Profit/Loss : +{m.gross_profit:.4f} / -{m.gross_loss:.4f}\n"
            f"Profit Factor     : {m.profit_factor:.3f}\n"
            f"Max Drawdown      : {m.max_drawdown_abs:.4f} ({m.max_drawdown_pct:.2f}%)\n"
            f"Avg Profit / Loss : +{m.average_profit:.4f} / -{m.average_loss:.4f}\n"
            f"Sharpe / Sortino  : {m.sharpe_ratio:.3f} / {m.sortino_ratio:.3f}\n"
            f"Avg R-Multiple    : {m.avg_r_multiple:+.3f}R | Risk of Ruin: {m.risk_of_ruin_pct:.2f}%\n"
            f"Fees / Slippage   : {m.total_fees:.4f} / {m.total_slippage:.4f}\n"
            f"Long Perf         : {m.long_trades} trades, {m.long_wins} wins, Net {m.long_net_pnl:.4f}\n"
            f"Short Perf        : {m.short_trades} trades, {m.short_wins} wins, Net {m.short_net_pnl:.4f}"
        )

    return (
        f"============================================================\n"
        f"BACKTEST REPORT: {symbol} ({timeframe}) | Strategy: {strategy_name} | Algo Mode: {algo_mode.upper()}\n"
        f"============================================================\n"
        f"{block('FULL SAMPLE', full)}\n\n"
        f"{block('IN-SAMPLE (TRAIN)', train)}\n\n"
        f"{block('OUT-OF-SAMPLE (TEST)', test)}\n\n"
        f"--- VALIDATION & ROBUSTNESS ---\n{validation_report}\n"
        f"============================================================"
    )


def run_portfolio_backtest(
    symbol_candles: dict[str, list[CandleInput]],
    params: StrategyParameters,
    initial_capital: float = 1000.0,
    risk_per_trade_pct: float = 1.0,
    fee_rate: float = 0.0005,
    slippage_bps: float = 5.0,
    train_ratio: float = 0.7,
    enable_trailing_stop: bool = True,
    enable_break_even: bool = True,
    contract_values: dict[str, float] | None = None,
    max_capital_utilization_pct: float | None = None,
    max_exposure_per_symbol_pct: float = 25.0,
    max_open_positions: int = 15,
    max_portfolio_risk_pct: float = 15.0,
    leverage: float = 2.0,
    mtf_candles_by_symbol: dict[str, dict[str, list[CandleInput]]] | None = None,
    funding_rate_bps: float = 1.0,
    auto_compound: bool = True,
    eval_start_timestamp: int | None = None,
) -> PortfolioBacktestOutput:
    """Runs a chronological multi-symbol shared-wallet compounding backtest across symbols."""
    if not symbol_candles:
        raise ValueError("Portfolio backtest requires at least one symbol")

    strategy = get_strategy(params.strategy_name)
    be_trigger_r, trail_start_r, trail_atr_mult = _PROTECTIVE_TUNING_BY_MODE.get(
        params.algo_mode, (0.7, 1.4, 1.2)
    )
    util_pct = (
        max_capital_utilization_pct
        if max_capital_utilization_pct and max_capital_utilization_pct > 0
        else _UTILIZATION_BY_MODE.get(params.algo_mode, 25.0)
    )
    slippage_frac = slippage_bps / 10_000.0
    funding_frac = funding_rate_bps / 10_000.0
    cval_map = contract_values or {}

    enriched_map: dict[str, pd.DataFrame] = {}
    ts_to_idx: dict[str, dict[int, int]] = {}
    mtf_enriched_map: dict[str, dict[str, pd.DataFrame]] = {}
    eval_ts_set: set[int] = set()

    for sym, candles in symbol_candles.items():
        if len(candles) < max(80, strategy.min_candles + 2):
            continue
        edf = _candles_to_enriched_df(candles, params.use_closed_candles_only)
        if len(edf) < strategy.min_candles + 2:
            continue
        enriched_map[sym] = edf
        timestamps = [int(t) for t in edf["timestamp"].tolist()]
        ts_to_idx[sym] = {ts: idx for idx, ts in enumerate(timestamps)}
        for idx in range(strategy.min_candles, len(timestamps) - 1):
            ts = timestamps[idx]
            if eval_start_timestamp is None or ts >= eval_start_timestamp:
                eval_ts_set.add(ts)

        if mtf_candles_by_symbol and sym in mtf_candles_by_symbol:
            mtf_enriched_map[sym] = {
                tf: _candles_to_enriched_df(bars, params.use_closed_candles_only)
                for tf, bars in mtf_candles_by_symbol[sym].items()
                if bars
            }

    if not eval_ts_set:
        raise ValueError("Insufficient candles across portfolio symbols after indicator warmup")

    timeline = sorted(eval_ts_set)
    split_pos = max(1, min(len(timeline) - 1, int(len(timeline) * train_ratio)))
    split_ts = timeline[split_pos]

    equity = float(initial_capital)
    open_positions: dict[str, dict] = {}
    last_signal_bar_idx: dict[str, int] = {sym: -10_000 for sym in enriched_map}
    portfolio_trades: list[PortfolioSimulatedTrade] = []

    for ts in timeline:
        # Phase 1: Exit checks across all currently open positions
        for sym in sorted(list(open_positions.keys())):
            pos = open_positions[sym]
            idx = ts_to_idx[sym].get(ts)
            if idx is None:
                continue
            next_idx = idx + 1
            edf = enriched_map[sym]
            if next_idx >= len(edf) or next_idx <= pos["entry_idx"]:
                continue
            next_bar = edf.iloc[next_idx]
            cval = float(cval_map.get(sym, 0.001))
            closed_trade, updated_pos = _evaluate_open_position_bar(
                pos=pos,
                next_open=float(next_bar["open"]),
                next_high=float(next_bar["high"]),
                next_low=float(next_bar["low"]),
                next_ts=int(next_bar["timestamp"]),
                fee_rate=fee_rate,
                slippage_frac=slippage_frac,
                funding_frac=funding_frac,
                contract_value=cval,
                enable_break_even=enable_break_even,
                enable_trailing_stop=enable_trailing_stop,
                be_trigger_r=be_trigger_r,
                trail_start_r=trail_start_r,
                trail_atr_mult=trail_atr_mult,
            )
            if closed_trade is not None:
                eq_before = equity
                equity += closed_trade.net_pnl
                portfolio_trades.append(
                    PortfolioSimulatedTrade(
                        symbol=sym,
                        side=closed_trade.side,
                        entry_time=closed_trade.entry_time,
                        exit_time=closed_trade.exit_time,
                        entry_price=closed_trade.entry_price,
                        exit_price=closed_trade.exit_price,
                        quantity=closed_trade.quantity,
                        gross_pnl=closed_trade.gross_pnl,
                        fees=closed_trade.fees,
                        slippage=closed_trade.slippage,
                        net_pnl=closed_trade.net_pnl,
                        exit_reason=closed_trade.exit_reason,
                        split=closed_trade.split,
                        regime=closed_trade.regime,
                        r_multiple=closed_trade.r_multiple,
                        equity_before=eq_before,
                        equity_after=equity,
                        algo_mode=pos["algo_mode"],
                    )
                )
                del open_positions[sym]
            else:
                open_positions[sym] = updated_pos

        # Phase 2: Candidate evaluation & shared-balance dynamic compounding entries
        if len(open_positions) >= max_open_positions:
            continue

        candidates = []
        split_label = "train" if ts < split_ts else "test"
        for sym in sorted(enriched_map.keys()):
            if sym in open_positions:
                continue
            idx = ts_to_idx[sym].get(ts)
            if idx is None or idx < strategy.min_candles or idx + 1 >= len(enriched_map[sym]):
                continue
            if (idx - last_signal_bar_idx[sym]) <= params.cooldown_candles:
                continue

            window = enriched_map[sym].iloc[: idx + 1]
            mtf_data = mtf_enriched_map.get(sym)
            sig = strategy.evaluate(
                window,
                symbol=sym,
                params=params,
                mtf_data=mtf_data if mtf_data else None,
            )
            if sig.action in ("BUY", "SELL") and sig.indicators.atr_14 > 0:
                candidates.append((sig, sym, idx))

        candidates.sort(key=lambda item: (-item[0].confidence, item[1]))
        for sig, sym, idx in candidates:
            if len(open_positions) >= max_open_positions:
                break
            edf = enriched_map[sym]
            next_bar = edf.iloc[idx + 1]
            next_open = float(next_bar["open"])
            next_ts = int(next_bar["timestamp"])
            cval = float(cval_map.get(sym, 0.001))

            side = "long" if sig.action == "BUY" else "short"
            entry_px = (
                next_open * (1.0 + slippage_frac)
                if side == "long"
                else next_open * (1.0 - slippage_frac)
            )
            sl_dist = abs(sig.entry_price - sig.stop_loss_price)
            tp_dist = abs(sig.take_profit_price - sig.entry_price)
            sl_px = entry_px - sl_dist if side == "long" else entry_px + sl_dist
            tp_px = entry_px + tp_dist if side == "long" else entry_px - tp_dist

            sizing_equity = max(
                0.0, equity if auto_compound else min(equity, initial_capital)
            )
            used_margin = sum(p["used_margin"] for p in open_positions.values())
            open_risk = sum(p["risk_dollars"] for p in open_positions.values())

            qty, trade_margin, risk_dollars = _compute_position_quantity(
                sizing_equity=sizing_equity,
                risk_per_trade_pct=risk_per_trade_pct,
                size_multiplier=sig.position_size_multiplier,
                sl_dist=sl_dist,
                entry_px=entry_px,
                contract_value=cval,
                fee_rate=fee_rate,
                slippage_frac=slippage_frac,
                funding_frac=funding_frac,
                util_pct=util_pct,
                leverage=leverage,
                max_symbol_exposure_pct=max_exposure_per_symbol_pct,
                used_portfolio_margin=used_margin,
                open_portfolio_risk=open_risk,
                max_portfolio_risk_pct=max_portfolio_risk_pct,
            )
            if qty < 1:
                continue

            last_signal_bar_idx[sym] = idx
            entry_fee = abs(entry_px * qty * cval * fee_rate)
            entry_slip = abs(entry_px * qty * cval * slippage_frac)
            open_positions[sym] = {
                "side": side,
                "entry_idx": idx + 1,
                "entry_time": next_ts,
                "entry": entry_px,
                "sl": sl_px,
                "tp": tp_px,
                "qty": float(qty),
                "used_margin": trade_margin,
                "atr": sig.indicators.atr_14,
                "risk_dist": sl_dist,
                "risk_dollars": risk_dollars,
                "highest": entry_px,
                "lowest": entry_px,
                "be_moved": False,
                "entry_fee": entry_fee,
                "entry_slip": entry_slip,
                "split": split_label,
                "regime": sig.regime,
                "algo_mode": sig.algo_mode,
            }

    sim_trades = [
        SimulatedTrade(
            side=t.side,
            entry_time=t.entry_time,
            exit_time=t.exit_time,
            entry_price=t.entry_price,
            exit_price=t.exit_price,
            quantity=t.quantity,
            gross_pnl=t.gross_pnl,
            fees=t.fees,
            slippage=t.slippage,
            net_pnl=t.net_pnl,
            exit_reason=t.exit_reason,
            split=t.split,
            regime=t.regime,
            r_multiple=t.r_multiple,
        )
        for t in portfolio_trades
    ]
    train_trades = [t for t in sim_trades if t.split == "train"]
    test_trades = [t for t in sim_trades if t.split == "test"]

    mc = run_monte_carlo_simulation([t.net_pnl for t in sim_trades], initial_capital)
    full_m = compute_metrics(sim_trades, initial_capital, mc.risk_of_ruin_pct)
    train_m = compute_metrics(train_trades, initial_capital, mc.risk_of_ruin_pct)
    test_m = compute_metrics(
        test_trades, train_m.final_equity if train_trades else initial_capital, mc.risk_of_ruin_pct
    )

    per_sym: dict[str, PerformanceMetrics] = {}
    for sym in enriched_map:
        st = [
            SimulatedTrade(
                side=t.side,
                entry_time=t.entry_time,
                exit_time=t.exit_time,
                entry_price=t.entry_price,
                exit_price=t.exit_price,
                quantity=t.quantity,
                gross_pnl=t.gross_pnl,
                fees=t.fees,
                slippage=t.slippage,
                net_pnl=t.net_pnl,
                exit_reason=t.exit_reason,
                split=t.split,
                regime=t.regime,
                r_multiple=t.r_multiple,
            )
            for t in portfolio_trades
            if t.symbol == sym
        ]
        per_sym[sym] = compute_metrics(st, initial_capital)

    summary = format_backtest_report(
        symbol=f"PORTFOLIO({len(enriched_map)} coins, {'COMPOUND' if auto_compound else 'FIXED'})",
        timeframe=params.timeframe,
        strategy_name=params.strategy_name,
        algo_mode=params.algo_mode,
        full=full_m,
        train=train_m,
        test=test_m,
        validation_report=(
            f"Shared Initial Capital: ${initial_capital:.2f} -> Final Equity: ${equity:.2f} "
            f"(ROI={((equity - initial_capital) / initial_capital * 100.0) if initial_capital > 0 else 0.0:+.2f}%)\n"
            f"{summarize_regime_breakdown(sim_trades)}"
        ),
    )

    return PortfolioBacktestOutput(
        symbols=list(enriched_map.keys()),
        timeframe=params.timeframe,
        strategy_name=params.strategy_name,
        algo_mode=params.algo_mode,
        initial_capital=initial_capital,
        final_equity=equity,
        auto_compound=auto_compound,
        full_metrics=full_m,
        train_metrics=train_m,
        test_metrics=test_m,
        per_symbol_metrics=per_sym,
        trades=portfolio_trades,
        open_positions_at_end=len(open_positions),
        summary_report=summary,
    )
