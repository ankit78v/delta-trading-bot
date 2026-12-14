"""Signal evaluation service with closed-candle enforcement, MTF alignment, cooldown, and dedup."""

from __future__ import annotations

import math
import uuid
from dataclasses import dataclass

import pandas as pd

from indicators.technical import add_all_indicators
from strategies.base import StrategyEvaluation, StrategyParameters
from strategies.registry import get_strategy

_TIMEFRAME_SECS = {
    "1m": 60,
    "5m": 300,
    "15m": 900,
    "1h": 3600,
    "4h": 14400,
}


@dataclass(frozen=True)
class CandleInput:
    timestamp: int
    open: float
    high: float
    low: float
    close: float
    volume: float
    is_closed: bool = True


def _candles_to_enriched_df(candles: list[CandleInput], closed_only: bool) -> pd.DataFrame:
    filtered = [c for c in candles if c.is_closed] if closed_only else list(candles)
    if not filtered:
        filtered = list(candles[:-1]) if len(candles) > 1 else list(candles)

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
            for c in filtered
        ]
    )
    df = df.sort_values("timestamp").drop_duplicates(subset=["timestamp"]).reset_index(drop=True)
    return add_all_indicators(df)


def normalize_protective_prices_to_tick(
    action: str,
    entry_price: float,
    stop_loss_price: float,
    take_profit_price: float,
    tick_size: float,
    min_sl_ticks: int = 4,
) -> tuple[float, float]:
    """Rounds SL/TP onto exchange ticks away from entry and enforces a minimum tick buffer."""
    if tick_size <= 0 or action not in ("BUY", "SELL"):
        return (stop_loss_price, take_profit_price)

    min_sl_gap = min_sl_ticks * tick_size
    min_tp_gap = (min_sl_ticks + 1) * tick_size

    if action == "BUY":
        sl_ticks = math.floor(min(stop_loss_price, entry_price - min_sl_gap) / tick_size + 1e-9)
        tp_ticks = math.ceil(max(take_profit_price, entry_price + min_tp_gap) / tick_size - 1e-9)
    else:
        sl_ticks = math.ceil(max(stop_loss_price, entry_price + min_sl_gap) / tick_size - 1e-9)
        tp_ticks = math.floor(min(take_profit_price, entry_price - min_tp_gap) / tick_size + 1e-9)

    sl = round(sl_ticks * tick_size, 12)
    tp = round(tp_ticks * tick_size, 12)
    return (max(sl, tick_size), max(tp, tick_size))


class SignalEngineService:
    """Evaluates closed OHLCV bars, enforces mode cooldowns, and suppresses duplicate signals."""

    def __init__(self) -> None:
        self._seen_signals: dict[tuple[str, str], tuple[int, str]] = {}

    def evaluate_candles(
        self,
        symbol: str,
        candles: list[CandleInput],
        params: StrategyParameters,
        has_open_position: bool = False,
        open_side: str = "",
        tick_size: float = 0.01,
        mtf_candles: dict[str, list[CandleInput]] | None = None,
    ) -> tuple[str, StrategyEvaluation, bool]:
        if not candles:
            raise ValueError("candles list cannot be empty")

        enriched = _candles_to_enriched_df(candles, params.use_closed_candles_only)

        mtf_enriched: dict[str, pd.DataFrame] = {}
        if mtf_candles:
            for tf, tf_bars in mtf_candles.items():
                if tf_bars:
                    mtf_enriched[tf] = _candles_to_enriched_df(
                        tf_bars, params.use_closed_candles_only
                    )

        strategy = get_strategy(params.strategy_name)
        eval_res = strategy.evaluate(
            enriched,
            symbol=symbol,
            params=params,
            has_open_position=has_open_position,
            open_side=open_side,
            mtf_data=mtf_enriched if mtf_enriched else None,
        )

        # Round SL/TP to instrument tick size away from entry with a minimum tick buffer
        if tick_size > 0 and eval_res.action != "HOLD":
            sl, tp = normalize_protective_prices_to_tick(
                eval_res.action,
                eval_res.entry_price,
                eval_res.stop_loss_price,
                eval_res.take_profit_price,
                tick_size,
            )
            eval_res = StrategyEvaluation(
                symbol=eval_res.symbol,
                timeframe=eval_res.timeframe,
                candle_timestamp=eval_res.candle_timestamp,
                action=eval_res.action,
                confidence=eval_res.confidence,
                entry_price=eval_res.entry_price,
                stop_loss_price=sl,
                take_profit_price=tp,
                risk_reward_ratio=eval_res.risk_reward_ratio,
                confirmations_met=eval_res.confirmations_met,
                confirmations_total=eval_res.confirmations_total,
                reason=eval_res.reason,
                indicators=eval_res.indicators,
                algo_mode=eval_res.algo_mode,
                regime=eval_res.regime,
                selected_strategy=eval_res.selected_strategy,
                position_size_multiplier=eval_res.position_size_multiplier,
                ai_confidence=eval_res.ai_confidence,
                ai_baseline_note=eval_res.ai_baseline_note,
                net_risk_reward_ratio=eval_res.net_risk_reward_ratio,
                extra=eval_res.extra,
            )

        duplicate_suppressed = False
        if eval_res.action in ("BUY", "SELL"):
            key = (symbol, params.timeframe)
            prev = self._seen_signals.get(key)
            tf_secs = _TIMEFRAME_SECS.get(params.timeframe, 300)
            if prev is not None:
                prev_ts, prev_action = prev
                if (prev_ts, prev_action) == (eval_res.candle_timestamp, eval_res.action):
                    duplicate_suppressed = True
                elif params.cooldown_candles > 0:
                    bars_elapsed = (eval_res.candle_timestamp - prev_ts) / max(tf_secs, 1)
                    if 0 <= bars_elapsed <= params.cooldown_candles:
                        duplicate_suppressed = True
            if not duplicate_suppressed:
                self._seen_signals[key] = (eval_res.candle_timestamp, eval_res.action)

        signal_id = f"sig-{uuid.uuid4().hex[:12]}"
        return signal_id, eval_res, duplicate_suppressed
