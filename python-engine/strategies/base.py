"""Modular strategy interface and typed evaluation results."""

from __future__ import annotations

from abc import ABC, abstractmethod
from dataclasses import dataclass, field
from typing import Literal

import pandas as pd

SignalType = Literal["HOLD", "BUY", "SELL"]
AlgoMode = Literal["low", "medium", "high", "max_high", "ultra_high", "auto_select"]

ALGO_MODE_PRESETS: dict[AlgoMode, dict[str, float | int | bool]] = {
    "low": {
        "min_confirmations": 4,
        "min_adx": 16.0,
        "cooldown_candles": 2,
        "require_primary_trend": True,
        "rsi_buy_min": 44.0,
        "rsi_buy_max": 72.0,
        "rsi_sell_min": 28.0,
        "rsi_sell_max": 56.0,
        "min_volume_ratio": 0.90,
        "atr_sl_multiplier": 1.5,
        "atr_tp_multiplier": 3.0,
        "min_risk_reward": 1.8,
    },
    "medium": {
        "min_confirmations": 4,
        "min_adx": 16.0,
        "cooldown_candles": 1,
        "require_primary_trend": True,
        "rsi_buy_min": 42.0,
        "rsi_buy_max": 76.0,
        "rsi_sell_min": 24.0,
        "rsi_sell_max": 58.0,
        "min_volume_ratio": 0.85,
        "atr_sl_multiplier": 1.4,
        "atr_tp_multiplier": 2.8,
        "min_risk_reward": 1.6,
    },
    "high": {
        "min_confirmations": 4,
        "min_adx": 16.0,
        "cooldown_candles": 1,
        "require_primary_trend": True,
        "rsi_buy_min": 42.0,
        "rsi_buy_max": 76.0,
        "rsi_sell_min": 24.0,
        "rsi_sell_max": 58.0,
        "min_volume_ratio": 0.75,
        "atr_sl_multiplier": 1.4,
        "atr_tp_multiplier": 2.8,
        "min_risk_reward": 1.6,
    },
    "max_high": {
        "min_confirmations": 4,
        "min_adx": 14.0,
        "cooldown_candles": 1,
        "require_primary_trend": True,
        "rsi_buy_min": 40.0,
        "rsi_buy_max": 78.0,
        "rsi_sell_min": 22.0,
        "rsi_sell_max": 60.0,
        "min_volume_ratio": 0.75,
        "atr_sl_multiplier": 1.4,
        "atr_tp_multiplier": 2.8,
        "min_risk_reward": 1.6,
    },
    "ultra_high": {
        "min_confirmations": 4,
        "min_adx": 12.0,
        "cooldown_candles": 0,
        "require_primary_trend": True,
        "rsi_buy_min": 38.0,
        "rsi_buy_max": 80.0,
        "rsi_sell_min": 20.0,
        "rsi_sell_max": 62.0,
        "min_volume_ratio": 0.65,
        "atr_sl_multiplier": 1.3,
        "atr_tp_multiplier": 2.1,
        "min_risk_reward": 1.4,
    },
    "auto_select": {
        "min_confirmations": 4,
        "min_adx": 12.0,
        "cooldown_candles": 0,
        "require_primary_trend": True,
        "rsi_buy_min": 38.0,
        "rsi_buy_max": 80.0,
        "rsi_sell_min": 20.0,
        "rsi_sell_max": 62.0,
        "min_volume_ratio": 0.65,
        "atr_sl_multiplier": 1.4,
        "atr_tp_multiplier": 2.8,
        "min_risk_reward": 1.35,
    },
}


@dataclass(frozen=True)
class StrategyParameters:
    strategy_name: str = "adaptive_quant"
    timeframe: str = "5m"
    use_closed_candles_only: bool = True
    algo_mode: AlgoMode = "medium"
    min_confirmations: int = 4
    min_adx: float = 18.0
    cooldown_candles: int = 2
    require_primary_trend: bool = True
    rsi_buy_min: float = 45.0
    rsi_buy_max: float = 72.0
    rsi_sell_min: float = 28.0
    rsi_sell_max: float = 55.0
    min_volume_ratio: float = 1.0
    atr_sl_multiplier: float = 1.5
    atr_tp_multiplier: float = 3.0
    min_risk_reward: float = 1.8
    fee_rate: float = 0.0005
    slippage_bps: float = 5.0
    funding_rate_bps: float = 1.0
    enable_ai_assist: bool = True

    @classmethod
    def for_algo_mode(cls, mode: AlgoMode, **overrides) -> "StrategyParameters":
        if mode not in ALGO_MODE_PRESETS:
            raise ValueError(
                f"Unsupported algo_mode '{mode}'; expected low, medium, high, max_high, ultra_high, or auto_select"
            )
        preset = dict(ALGO_MODE_PRESETS[mode])
        preset.update({k: v for k, v in overrides.items() if v is not None})
        return cls(algo_mode=mode, **preset)


@dataclass(frozen=True)
class IndicatorValues:
    ema_9: float
    ema_21: float
    ema_50: float
    rsi_14: float
    macd_line: float
    macd_signal: float
    macd_histogram: float
    atr_14: float
    supertrend: float
    supertrend_direction: int
    vwap: float
    volume_sma_20: float
    volume_ratio: float
    adx_14: float = 0.0
    bb_upper: float = 0.0
    bb_lower: float = 0.0
    bb_pct_b: float = 0.5
    ema_200: float = 0.0
    donchian_upper: float = 0.0
    donchian_lower: float = 0.0


@dataclass(frozen=True)
class StrategyEvaluation:
    symbol: str
    timeframe: str
    candle_timestamp: int
    action: SignalType
    confidence: float
    entry_price: float
    stop_loss_price: float
    take_profit_price: float
    risk_reward_ratio: float
    confirmations_met: int
    confirmations_total: int
    reason: str
    indicators: IndicatorValues
    algo_mode: AlgoMode = "medium"
    regime: str = "UNCERTAIN"
    selected_strategy: str = "ema_rsi_macd_supertrend"
    position_size_multiplier: float = 1.0
    ai_confidence: float = 0.0
    ai_baseline_note: str = ""
    net_risk_reward_ratio: float = 0.0
    extra: dict[str, str] = field(default_factory=dict)


class BaseStrategy(ABC):
    """Base contract for pluggable trading strategies."""

    name: str
    min_candles: int = 60

    @abstractmethod
    def evaluate(
        self,
        df: pd.DataFrame,
        symbol: str,
        params: StrategyParameters,
        has_open_position: bool = False,
        open_side: str = "",
        mtf_data: dict[str, pd.DataFrame] | None = None,
    ) -> StrategyEvaluation:
        """Evaluates the most recent closed candle in `df` (already enriched with indicators)."""
        raise NotImplementedError
