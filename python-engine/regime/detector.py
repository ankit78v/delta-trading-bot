"""Dedicated Market Regime Detection module."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Literal

import pandas as pd

RegimeType = Literal[
    "TRENDING_UP",
    "TRENDING_DOWN",
    "RANGING",
    "VOLATILITY_BREAKOUT",
    "HIGH_VOLATILITY",
    "LOW_LIQUIDITY",
    "UNCERTAIN",
]


@dataclass(frozen=True)
class RegimeAssessment:
    regime: RegimeType
    trend_bias: Literal["BULLISH", "BEARISH", "NEUTRAL"]
    confidence: float
    volatility_ratio: float
    liquidity_ok: bool
    reason: str


class MarketRegimeDetector:
    """Classifies current market conditions using ADX, ATR, Donchian, EMA structure, BB width, and volume."""

    def classify(self, df: pd.DataFrame) -> RegimeAssessment:
        if len(df) < 30:
            return RegimeAssessment(
                regime="UNCERTAIN",
                trend_bias="NEUTRAL",
                confidence=0.2,
                volatility_ratio=1.0,
                liquidity_ok=False,
                reason=f"insufficient bars for regime detection ({len(df)} < 30)",
            )

        row = df.iloc[-1]
        prev = df.iloc[-2]

        close = float(row["close"])
        ema_9 = float(row["ema_9"])
        ema_21 = float(row["ema_21"])
        ema_50 = float(row["ema_50"])
        ema_200 = float(row.get("ema_200", ema_50))
        adx = float(row.get("adx_14", 0.0))
        plus_di = float(row.get("plus_di", 0.0))
        minus_di = float(row.get("minus_di", 0.0))
        atr_pct = float(row.get("atr_pct", 0.0))
        atr_pct_avg = float(row.get("atr_pct_sma_50", atr_pct))
        bb_bw = float(row.get("bb_bandwidth", 0.02))
        bb_bw_avg = float(row.get("bb_bw_sma_20", bb_bw))
        prev_bb_bw = float(prev.get("bb_bandwidth", bb_bw))
        bb_upper = float(row.get("bb_upper", close))
        bb_lower = float(row.get("bb_lower", close))
        dc_prev_up = float(row.get("dc_prev_upper_20", row.get("dc_upper_20", close)))
        dc_prev_dn = float(row.get("dc_prev_lower_20", row.get("dc_lower_20", close)))
        vol_ratio = float(row.get("volume_ratio", 1.0))
        st_dir = int(row.get("supertrend_direction", 1))

        if any(pd.isna(x) for x in (close, ema_9, ema_21, ema_50, bb_upper, bb_lower)):
            return RegimeAssessment(
                regime="UNCERTAIN",
                trend_bias="NEUTRAL",
                confidence=0.2,
                volatility_ratio=1.0,
                liquidity_ok=True,
                reason="indicators still warming up",
            )

        vol_spike_ratio = atr_pct / max(atr_pct_avg, 1e-9)

        # 1. Low liquidity check: dead/zero volume or ultra-thin recent participation
        recent_zero_vol = (df["volume"].tail(5) <= 0.0).sum()
        if recent_zero_vol >= 3 or float(row["volume"]) <= 0.0 or vol_ratio < 0.20:
            return RegimeAssessment(
                regime="LOW_LIQUIDITY",
                trend_bias="NEUTRAL",
                confidence=0.85,
                volatility_ratio=vol_spike_ratio,
                liquidity_ok=False,
                reason=f"thin liquidity (volume_ratio={vol_ratio:.2f}, zero_bars={int(recent_zero_vol)})",
            )

        # 2. Extreme / chaotic volatility shock check
        if vol_spike_ratio >= 2.3 or atr_pct >= 0.045:
            bias = "BULLISH" if ema_9 > ema_21 else ("BEARISH" if ema_9 < ema_21 else "NEUTRAL")
            return RegimeAssessment(
                regime="HIGH_VOLATILITY",
                trend_bias=bias,
                confidence=min(0.95, 0.6 + 0.1 * (vol_spike_ratio - 2.0)),
                volatility_ratio=vol_spike_ratio,
                liquidity_ok=True,
                reason=f"extreme volatility spike (atr_ratio={vol_spike_ratio:.2f}x, atr_pct={atr_pct:.4f})",
            )

        # 3. Volatility compression -> expansion breakout check (Bollinger Squeeze or Donchian break)
        squeeze_prior = prev_bb_bw < max(0.022, bb_bw_avg * 0.85)
        expanding_now = bb_bw > prev_bb_bw * 1.05
        donchian_break_up = close > dc_prev_up
        donchian_break_dn = close < dc_prev_dn
        if (squeeze_prior and expanding_now and (close > bb_upper or close < bb_lower)) or (
            (donchian_break_up or donchian_break_dn) and vol_ratio >= 1.25 and adx >= 14.0
        ):
            bias = "BULLISH" if (close > bb_upper or donchian_break_up) else "BEARISH"
            return RegimeAssessment(
                regime="VOLATILITY_BREAKOUT",
                trend_bias=bias,
                confidence=min(0.95, 0.65 + 0.1 * min(vol_ratio, 3.0)),
                volatility_ratio=vol_spike_ratio,
                liquidity_ok=True,
                reason=f"{bias} breakout (bb_bw={bb_bw:.4f}, vol_ratio={vol_ratio:.2f}, adx={adx:.1f})",
            )

        # 4. Directional Trending regimes (EMA + ADX + DI + Supertrend)
        bull_structure = ema_9 > ema_21 > ema_50 and close >= ema_21
        bear_structure = ema_9 < ema_21 < ema_50 and close <= ema_21
        macro_up = close >= ema_200 or ema_50 >= ema_200
        macro_dn = close <= ema_200 or ema_50 <= ema_200

        if bull_structure and adx >= 18.0 and (plus_di >= minus_di or st_dir == 1):
            conf = min(0.95, 0.55 + (adx - 15.0) / 40.0 + (0.1 if macro_up else 0.0))
            return RegimeAssessment(
                regime="TRENDING_UP",
                trend_bias="BULLISH",
                confidence=conf,
                volatility_ratio=vol_spike_ratio,
                liquidity_ok=True,
                reason=f"uptrend structure EMA9>21>50 (ADX={adx:.1f}, +DI={plus_di:.1f})",
            )

        if bear_structure and adx >= 18.0 and (minus_di >= plus_di or st_dir == -1):
            conf = min(0.95, 0.55 + (adx - 15.0) / 40.0 + (0.1 if macro_dn else 0.0))
            return RegimeAssessment(
                regime="TRENDING_DOWN",
                trend_bias="BEARISH",
                confidence=conf,
                volatility_ratio=vol_spike_ratio,
                liquidity_ok=True,
                reason=f"downtrend structure EMA9<21<50 (ADX={adx:.1f}, -DI={minus_di:.1f})",
            )

        # 5. Confirmed Ranging regime: low ADX + bounded Bollinger width + flat EMA50 spread
        ema_spread = abs(ema_21 - ema_50) / max(close, 1e-9)
        if adx < 20.0 and ema_spread < 0.012 and vol_spike_ratio < 1.5:
            return RegimeAssessment(
                regime="RANGING",
                trend_bias="NEUTRAL",
                confidence=max(0.5, 0.85 - adx / 40.0),
                volatility_ratio=vol_spike_ratio,
                liquidity_ok=True,
                reason=f"ranging consolidation (ADX={adx:.1f} < 20, ema_spread={ema_spread:.4f})",
            )

        # 6. Conflicting signals / transition
        bias = "BULLISH" if ema_9 > ema_21 else ("BEARISH" if ema_9 < ema_21 else "NEUTRAL")
        return RegimeAssessment(
            regime="UNCERTAIN",
            trend_bias=bias,
            confidence=0.4,
            volatility_ratio=vol_spike_ratio,
            liquidity_ok=True,
            reason=f"mixed/transitional regime (ADX={adx:.1f}, EMA9/21/50 unaligned)",
        )
