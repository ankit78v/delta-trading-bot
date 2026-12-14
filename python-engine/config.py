"""Configuration loader for the Python Strategy & Backtesting Engine."""

from __future__ import annotations

import os
from dataclasses import dataclass


@dataclass(frozen=True)
class PythonEngineConfig:
    grpc_host: str
    grpc_port: int
    log_level: str
    default_strategy: str
    use_closed_candles_only: bool

    @classmethod
    def from_env(cls) -> "PythonEngineConfig":
        return cls(
            grpc_host=os.getenv("PYTHON_GRPC_HOST", "127.0.0.1"),
            grpc_port=int(os.getenv("PYTHON_GRPC_PORT", "50051")),
            log_level=os.getenv("LOG_LEVEL", "info").upper(),
            default_strategy=os.getenv("STRATEGY", "ema_rsi_macd_supertrend"),
            use_closed_candles_only=os.getenv("USE_CLOSED_CANDLES_ONLY", "true").lower()
            in ("true", "1", "yes"),
        )
