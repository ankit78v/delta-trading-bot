"""Strategy registry for modular strategy lookup."""

from __future__ import annotations

from strategies.base import BaseStrategy
from strategies.ema_rsi_macd_supertrend import EmaRsiMacdSupertrendStrategy
from strategies.mtf_pullback_pro import MtfPullbackProStrategy
from strategies.quant_engine import AdaptiveQuantStrategy

_STRATEGIES: dict[str, BaseStrategy] = {
    AdaptiveQuantStrategy.name: AdaptiveQuantStrategy(),
    MtfPullbackProStrategy.name: MtfPullbackProStrategy(),
    EmaRsiMacdSupertrendStrategy.name: EmaRsiMacdSupertrendStrategy(),
}


def get_strategy(name: str) -> BaseStrategy:
    key = name.strip().lower()
    if key not in _STRATEGIES:
        available = ", ".join(sorted(_STRATEGIES.keys()))
        raise ValueError(f"Unknown strategy '{name}'. Available: {available}")
    return _STRATEGIES[key]


def list_strategies() -> list[str]:
    return sorted(_STRATEGIES.keys())
