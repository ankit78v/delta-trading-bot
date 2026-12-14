"""Adaptive multi-indicator confluence strategy supporting LOW, MEDIUM, and HIGH algo modes."""

from __future__ import annotations

import math

import pandas as pd

from strategies.base import (
    BaseStrategy,
    IndicatorValues,
    SignalType,
    StrategyEvaluation,
    StrategyParameters,
)


class EmaRsiMacdSupertrendStrategy(BaseStrategy):
    name = "ema_rsi_macd_supertrend"
    min_candles = 60

    def evaluate(
        self,
        df: pd.DataFrame,
        symbol: str,
        params: StrategyParameters,
        has_open_position: bool = False,
        open_side: str = "",
        mtf_data: dict[str, pd.DataFrame] | None = None,
    ) -> StrategyEvaluation:
        if len(df) < self.min_candles:
            row = df.iloc[-1]
            return self._hold(
                symbol,
                params,
                int(row["timestamp"]),
                float(row["close"]),
                self._extract_indicators(row),
                f"insufficient candles ({len(df)} < {self.min_candles})",
            )

        row = df.iloc[-1]
        prev = df.iloc[-2]
        inds = self._extract_indicators(row)
        close = float(row["close"])
        ts = int(row["timestamp"])

        if any(
            math.isnan(x)
            for x in (
                inds.ema_9,
                inds.ema_21,
                inds.ema_50,
                inds.rsi_14,
                inds.macd_line,
                inds.macd_signal,
                inds.atr_14,
                inds.supertrend,
            )
        ):
            return self._hold(
                symbol, params, ts, close, inds, "indicators still warming up"
            )

        if inds.atr_14 <= 0.0:
            return self._hold(symbol, params, ts, close, inds, "non-positive ATR")

        if has_open_position:
            return self._hold(
                symbol,
                params,
                ts,
                close,
                inds,
                f"position already open ({open_side})",
            )

        # Regime filter: ADX must clear the mode's trend-strength threshold
        if inds.adx_14 < params.min_adx:
            return self._hold(
                symbol,
                params,
                ts,
                close,
                inds,
                f"[{params.algo_mode.upper()}] weak trend regime (ADX {inds.adx_14:.1f} < {params.min_adx:.1f})",
            )

        prev_hist = float(prev["macd_histogram"]) if not pd.isna(prev["macd_histogram"]) else 0.0
        body_ratio = float(row.get("body_ratio", 0.5)) if not pd.isna(row.get("body_ratio", 0.5)) else 0.5
        ema21_slope = float(row.get("ema_21_slope", 0.0)) if not pd.isna(row.get("ema_21_slope", 0.0)) else 0.0
        bb_bw = float(row.get("bb_bandwidth", 0.03)) if not pd.isna(row.get("bb_bandwidth", 0.03)) else 0.03
        prev_bb_bw = float(prev.get("bb_bandwidth", bb_bw)) if not pd.isna(prev.get("bb_bandwidth", bb_bw)) else bb_bw

        # Mode-specific trend & anti-exhaustion guards
        buy_allowed, buy_guard_reason = self._regime_guard("BUY", close, inds, body_ratio, ema21_slope, params)
        sell_allowed, sell_guard_reason = self._regime_guard("SELL", close, inds, body_ratio, ema21_slope, params)

        if params.algo_mode in ("high", "max_high", "ultra_high", "auto_select"):
            # HIGH / MAX_HIGH / ULTRA_HIGH modes: fast EMA9/EMA21 momentum + MACD acceleration + Supertrend or Squeeze breakout
            squeeze_thresh = 0.038 if params.algo_mode == "ultra_high" else (0.032 if params.algo_mode == "max_high" else 0.025)
            vol_brk = 0.75 if params.algo_mode == "ultra_high" else (0.90 if params.algo_mode == "max_high" else 1.05)
            squeeze_breakout_up = prev_bb_bw < squeeze_thresh and close > inds.bb_upper and inds.volume_ratio >= vol_brk
            squeeze_breakout_dn = prev_bb_bw < squeeze_thresh and close < inds.bb_lower and inds.volume_ratio >= vol_brk

            allow_no_vwap = params.algo_mode in ("max_high", "ultra_high")
            buy_checks = {
                "ema_momentum": (inds.ema_9 > inds.ema_21 and (close >= inds.vwap or allow_no_vwap)) or squeeze_breakout_up,
                "rsi_momentum": params.rsi_buy_min <= inds.rsi_14 <= params.rsi_buy_max,
                "macd_accel": inds.macd_line > inds.macd_signal or inds.macd_histogram > prev_hist,
                "supertrend_bull": inds.supertrend_direction == 1,
                "volume_confirm": inds.volume_ratio >= params.min_volume_ratio,
            }
            sell_checks = {
                "ema_momentum": (inds.ema_9 < inds.ema_21 and (close <= inds.vwap or allow_no_vwap)) or squeeze_breakout_dn,
                "rsi_momentum": params.rsi_sell_min <= inds.rsi_14 <= params.rsi_sell_max,
                "macd_accel": inds.macd_line < inds.macd_signal or inds.macd_histogram < prev_hist,
                "supertrend_bear": inds.supertrend_direction == -1,
                "volume_confirm": inds.volume_ratio >= params.min_volume_ratio,
            }
        else:
            # LOW & MEDIUM modes: structured multi-EMA trend alignment + VWAP + MACD histogram
            buy_checks = {
                "ema_trend": (
                    inds.ema_9 > inds.ema_21 > inds.ema_50
                    if params.algo_mode == "low"
                    else inds.ema_9 > inds.ema_21 and close > inds.ema_50
                )
                and close >= inds.vwap,
                "rsi_momentum": params.rsi_buy_min <= inds.rsi_14 <= params.rsi_buy_max,
                "macd_confirm": inds.macd_line > inds.macd_signal and inds.macd_histogram >= prev_hist,
                "supertrend_bull": inds.supertrend_direction == 1,
                "volume_confirm": inds.volume_ratio >= params.min_volume_ratio,
            }
            sell_checks = {
                "ema_trend": (
                    inds.ema_9 < inds.ema_21 < inds.ema_50
                    if params.algo_mode == "low"
                    else inds.ema_9 < inds.ema_21 and close < inds.ema_50
                )
                and close <= inds.vwap,
                "rsi_momentum": params.rsi_sell_min <= inds.rsi_14 <= params.rsi_sell_max,
                "macd_confirm": inds.macd_line < inds.macd_signal and inds.macd_histogram <= prev_hist,
                "supertrend_bear": inds.supertrend_direction == -1,
                "volume_confirm": inds.volume_ratio >= params.min_volume_ratio,
            }

        buy_score = sum(1 for v in buy_checks.values() if v)
        sell_score = sum(1 for v in sell_checks.values() if v)
        req_floor = 1 if params.algo_mode == "ultra_high" else 2
        req_confirms = max(req_floor, min(5, params.min_confirmations))

        if buy_score >= req_confirms and buy_score > sell_score:
            if not buy_allowed:
                return self._hold(symbol, params, ts, close, inds, buy_guard_reason)
            return self._build_entry_signal(
                "BUY", symbol, params, ts, close, inds, buy_checks, buy_score
            )

        if sell_score >= req_confirms and sell_score > buy_score:
            if not sell_allowed:
                return self._hold(symbol, params, ts, close, inds, sell_guard_reason)
            return self._build_entry_signal(
                "SELL", symbol, params, ts, close, inds, sell_checks, sell_score
            )

        return self._hold(
            symbol,
            params,
            ts,
            close,
            inds,
            f"[{params.algo_mode.upper()}] no confluence (buy={buy_score}/5, sell={sell_score}/5, required={req_confirms}, ADX={inds.adx_14:.1f})",
        )

    @staticmethod
    def _regime_guard(
        side: str,
        close: float,
        inds: IndicatorValues,
        body_ratio: float,
        ema21_slope: float,
        params: StrategyParameters,
    ) -> tuple[bool, str]:
        mode = params.algo_mode
        dist_from_ema21 = abs(close - inds.ema_21) / max(inds.atr_14, 1e-9)

        if mode == "low":
            if body_ratio < 0.30:
                return False, f"[LOW] weak candle body ({body_ratio:.2f} < 0.30)"
            if dist_from_ema21 > 2.2:
                return False, f"[LOW] overextended from EMA21 ({dist_from_ema21:.2f} ATR > 2.2)"
            if side == "BUY" and (ema21_slope <= 0.0 or inds.bb_pct_b > 0.95):
                return False, "[LOW] BUY blocked by flat EMA21 slope or upper BB exhaustion"
            if side == "SELL" and (ema21_slope >= 0.0 or inds.bb_pct_b < 0.05):
                return False, "[LOW] SELL blocked by rising EMA21 slope or lower BB exhaustion"
        elif mode == "medium":
            if dist_from_ema21 > 2.8:
                return False, f"[MEDIUM] overextended from EMA21 ({dist_from_ema21:.2f} ATR > 2.8)"
            if side == "BUY" and inds.bb_pct_b > 1.08:
                return False, "[MEDIUM] BUY blocked by extreme upper Bollinger exhaustion"
            if side == "SELL" and inds.bb_pct_b < -0.08:
                return False, "[MEDIUM] SELL blocked by extreme lower Bollinger exhaustion"
        # HIGH mode requires Supertrend alignment; MAX_HIGH requires at least EMA9/21 or Supertrend directional anchor
        elif mode == "high":
            if side == "BUY" and inds.supertrend_direction != 1:
                return False, "[HIGH] BUY requires bullish Supertrend anchor"
            if side == "SELL" and inds.supertrend_direction != -1:
                return False, "[HIGH] SELL requires bearish Supertrend anchor"
        elif mode in ("max_high", "ultra_high"):
            tag = mode.upper()
            if side == "BUY" and (inds.supertrend_direction != 1 and inds.ema_9 <= inds.ema_21):
                return False, f"[{tag}] BUY requires bullish Supertrend or EMA9>EMA21 anchor"
            if side == "SELL" and (inds.supertrend_direction != -1 and inds.ema_9 >= inds.ema_21):
                return False, f"[{tag}] SELL requires bearish Supertrend or EMA9<EMA21 anchor"

        return True, ""

    def _build_entry_signal(
        self,
        side: SignalType,
        symbol: str,
        params: StrategyParameters,
        ts: int,
        close: float,
        inds: IndicatorValues,
        checks: dict[str, bool],
        score: int,
    ) -> StrategyEvaluation:
        if side == "BUY":
            sl = close - params.atr_sl_multiplier * inds.atr_14
            tp = close + params.atr_tp_multiplier * inds.atr_14
            rr = (tp - close) / max(close - sl, 1e-9)
        else:
            sl = close + params.atr_sl_multiplier * inds.atr_14
            tp = close - params.atr_tp_multiplier * inds.atr_14
            rr = (close - tp) / max(sl - close, 1e-9)

        if rr < params.min_risk_reward:
            return self._hold(
                symbol,
                params,
                ts,
                close,
                inds,
                f"[{params.algo_mode.upper()}] {side} rejected by R:R ({rr:.2f} < {params.min_risk_reward:.2f})",
            )

        met_names = [k for k, v in checks.items() if v]
        return StrategyEvaluation(
            symbol=symbol,
            timeframe=params.timeframe,
            candle_timestamp=ts,
            action=side,
            confidence=min(1.0, (score / 5.0) * (1.0 if inds.adx_14 >= 20.0 else 0.9)),
            entry_price=close,
            stop_loss_price=sl,
            take_profit_price=tp,
            risk_reward_ratio=rr,
            confirmations_met=score,
            confirmations_total=5,
            reason=f"[{params.algo_mode.upper()}] {side} confluence {score}/5 (ADX={inds.adx_14:.1f}): {', '.join(met_names)}",
            indicators=inds,
            algo_mode=params.algo_mode,
        )

    @staticmethod
    def _extract_indicators(row: pd.Series) -> IndicatorValues:
        def fval(col: str, default: float = 0.0) -> float:
            val = row.get(col, default)
            return default if pd.isna(val) else float(val)

        return IndicatorValues(
            ema_9=fval("ema_9"),
            ema_21=fval("ema_21"),
            ema_50=fval("ema_50"),
            rsi_14=fval("rsi_14", 50.0),
            macd_line=fval("macd_line"),
            macd_signal=fval("macd_signal"),
            macd_histogram=fval("macd_histogram"),
            atr_14=fval("atr_14"),
            supertrend=fval("supertrend"),
            supertrend_direction=int(fval("supertrend_direction", 1)),
            vwap=fval("vwap", fval("close")),
            volume_sma_20=fval("volume_sma_20"),
            volume_ratio=fval("volume_ratio", 1.0),
            adx_14=fval("adx_14", 0.0),
            bb_upper=fval("bb_upper", 0.0),
            bb_lower=fval("bb_lower", 0.0),
            bb_pct_b=fval("bb_pct_b", 0.5),
        )

    @staticmethod
    def _hold(
        symbol: str,
        params: StrategyParameters,
        ts: int,
        close: float,
        inds: IndicatorValues,
        reason: str,
    ) -> StrategyEvaluation:
        return StrategyEvaluation(
            symbol=symbol,
            timeframe=params.timeframe,
            candle_timestamp=ts,
            action="HOLD",
            confidence=0.0,
            entry_price=close,
            stop_loss_price=0.0,
            take_profit_price=0.0,
            risk_reward_ratio=0.0,
            confirmations_met=0,
            confirmations_total=5,
            reason=reason,
            indicators=inds,
            algo_mode=params.algo_mode,
        )
