"""Risk-Managed Adaptive Multi-Strategy Quant Engine with Regime Detection & MTF Alignment."""

from __future__ import annotations

import math

import numpy as np
import pandas as pd

from ai.selector import AIAssistedSelector
from regime.detector import MarketRegimeDetector, RegimeAssessment
from strategies.base import (
    BaseStrategy,
    IndicatorValues,
    SignalType,
    StrategyEvaluation,
    StrategyParameters,
)


_AUTO_RISK_SCALE: dict[str, float] = {
    "low": 0.45,
    "medium": 0.65,
    "ultra_high": 0.70,
    "high": 0.85,
    "max_high": 1.00,
}

_AUTO_CANDIDATE_MODES: tuple[str, ...] = ("low", "medium", "high", "max_high", "ultra_high")


class AdaptiveQuantStrategy(BaseStrategy):
    name = "adaptive_quant"
    min_candles = 60

    def __init__(self) -> None:
        self.regime_detector = MarketRegimeDetector()
        self.ai_selector = AIAssistedSelector()
        self._auto_cache: dict[tuple[str, str], dict] = {}

    def evaluate(
        self,
        df: pd.DataFrame,
        symbol: str,
        params: StrategyParameters,
        has_open_position: bool = False,
        open_side: str = "",
        mtf_data: dict[str, pd.DataFrame] | None = None,
    ) -> StrategyEvaluation:
        row = df.iloc[-1]
        ts = int(row["timestamp"])
        close = float(row["close"])
        inds = self._extract_indicators(row)

        if len(df) < self.min_candles:
            return self._hold(
                symbol, params, ts, close, inds, "UNCERTAIN", "none",
                f"insufficient candles ({len(df)} < {self.min_candles})",
            )

        if any(
            math.isnan(x)
            for x in (
                inds.ema_9, inds.ema_21, inds.ema_50, inds.rsi_14,
                inds.macd_line, inds.macd_signal, inds.atr_14, inds.supertrend,
            )
        ) or inds.atr_14 <= 0.0:
            return self._hold(
                symbol, params, ts, close, inds, "UNCERTAIN", "none",
                "indicators warming up or non-positive ATR",
            )

        if has_open_position:
            return self._hold(
                symbol, params, ts, close, inds, "UNCERTAIN", "none",
                f"position already open ({open_side})",
            )

        # 1. Detect market regime on execution TF and 15M confirmation TF (strictly <= ts, zero look-ahead)
        exec_regime = self.regime_detector.classify(df)
        mtf_info = self._analyze_mtf(mtf_data, ts, exec_regime, df, exec_tf=params.timeframe)
        regime = mtf_info["effective_regime"]

        # Optional Auto-Select Mode: causally pick highest-expectancy mode from recent closed history & regime
        eff_params, picked_mode, mode_scale = self._resolve_auto_select(
            df, symbol, params, mtf_data, regime
        )
        mode_tag = (
            f"AUTO_SELECT->{picked_mode.upper()}"
            if params.algo_mode == "auto_select"
            else eff_params.algo_mode.upper()
        )

        if regime.regime in ("LOW_LIQUIDITY", "UNCERTAIN"):
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, "none",
                f"[{mode_tag}] blocked by regime {regime.regime}: {regime.reason}",
            )

        # High volatility: block in LOW/MEDIUM, scale down 0.5x in HIGH/MAX_HIGH/ULTRA_HIGH
        size_multiplier = mode_scale
        if regime.regime == "HIGH_VOLATILITY":
            if eff_params.algo_mode in ("low", "medium"):
                return self._hold(
                    symbol, params, ts, close, inds, regime.regime, "none",
                    f"[{mode_tag}] blocked during HIGH_VOLATILITY: {regime.reason}",
                )
            size_multiplier *= 0.5

        # 2. Dispatch strategy based on detected market regime
        if regime.regime in ("TRENDING_UP", "TRENDING_DOWN", "HIGH_VOLATILITY"):
            if inds.adx_14 < eff_params.min_adx:
                return self._hold(
                    symbol, params, ts, close, inds, regime.regime, "donchian_momentum",
                    f"[{mode_tag}] ADX {inds.adx_14:.1f} < {eff_params.min_adx:.1f}",
                )
            selected_strategy = "donchian_trend_momentum"
            candidate = self._evaluate_trend_momentum(df, row, inds, eff_params, regime)
        elif regime.regime == "VOLATILITY_BREAKOUT":
            if inds.adx_14 < eff_params.min_adx:
                return self._hold(
                    symbol, params, ts, close, inds, regime.regime, "donchian_trend_momentum",
                    f"[{mode_tag}] VOLATILITY_BREAKOUT filtered (ADX {inds.adx_14:.1f} < {eff_params.min_adx:.1f})",
                )
            selected_strategy = "donchian_trend_momentum"
            candidate = self._evaluate_trend_momentum(df, row, inds, eff_params, regime)
        elif regime.regime == "RANGING":
            selected_strategy = "mean_reversion"
            candidate = self._evaluate_mean_reversion(df, row, inds, eff_params)
        else:
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, "none",
                f"unhandled regime {regime.regime}",
            )

        if candidate is None:
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, selected_strategy,
                f"[{mode_tag}] {selected_strategy}: no multi-indicator confluence in {regime.regime}",
            )

        side, score, met_names, sl_price, tp_price = candidate

        # 3. Multi-timeframe macro trend guard (1H/4H primary trend + optional 1M refinement)
        macro_bull, macro_bear, primary_trend = self._macro_direction(eff_params.timeframe, row, mtf_info)
        if eff_params.require_primary_trend:
            if side == "BUY" and not macro_bull:
                return self._hold(
                    symbol, params, ts, close, inds, regime.regime, selected_strategy,
                    f"[{mode_tag}] BUY blocked: macro trend is {primary_trend} (BULLISH required)",
                )
            if side == "SELL" and not macro_bear:
                return self._hold(
                    symbol, params, ts, close, inds, regime.regime, selected_strategy,
                    f"[{mode_tag}] SELL blocked: macro trend is {primary_trend} (BEARISH required)",
                )
        elif (side == "BUY" and not macro_bull) or (
            side == "SELL" and not macro_bear
        ):
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, selected_strategy,
                f"[{mode_tag}] {side} blocked against macro trend ({primary_trend})",
            )

        # Optional 1M execution refinement: avoid entering directly into an extreme 1m exhaust spike
        if not mtf_info["m1_ok_buy"] and side == "BUY":
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, selected_strategy,
                "1M execution refinement blocked overextended BUY spike",
            )
        if not mtf_info["m1_ok_sell"] and side == "SELL":
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, selected_strategy,
                "1M execution refinement blocked overextended SELL drop",
            )

        # 4. Dynamic Fee-Aware TP Adjustment & Net Risk/Reward Check
        tp_price = self._adjust_tp_for_costs(
            side,
            close,
            sl_price,
            tp_price,
            inds.atr_14,
            eff_params,
        )
        raw_rr, net_rr, gross_reward, round_trip_cost = self._compute_net_rr(
            side, close, sl_price, tp_price, eff_params.fee_rate, eff_params.slippage_bps, eff_params.funding_rate_bps
        )
        min_net_rr = self._dynamic_min_net_rr(eff_params)
        if raw_rr < eff_params.min_risk_reward:
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, selected_strategy,
                f"[{mode_tag}] {side} raw R:R {raw_rr:.2f} < {eff_params.min_risk_reward:.2f}",
            )
        min_cost_mult = self._min_cost_multiplier(eff_params)
        if gross_reward < min_cost_mult * round_trip_cost:
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, selected_strategy,
                f"[{mode_tag}] {side} TP reward {gross_reward:.6g} < {min_cost_mult:.2f}x cost {round_trip_cost:.6g}",
            )
        if net_rr < min_net_rr:
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, selected_strategy,
                f"[{mode_tag}] {side} net R:R {net_rr:.2f} (raw={raw_rr:.2f}) < {min_net_rr:.2f}",
            )

        # 5. Interpretable AI-assisted confidence & scale hint (never overrides risk limits)
        baseline_conf = min(1.0, (score / 5.0) * regime.confidence)
        mtf_aligned = (
            (side == "BUY" and macro_bull)
            or (side == "SELL" and macro_bear)
        )
        ai = self.ai_selector.assess(
            enabled=eff_params.enable_ai_assist,
            regime=regime,
            adx=inds.adx_14,
            volume_ratio=inds.volume_ratio,
            mtf_aligned=mtf_aligned,
            baseline_confidence=baseline_conf,
            deterministic_strategy=selected_strategy,
        )
        final_scale = size_multiplier * min(1.0, ai.position_scale_hint)

        return StrategyEvaluation(
            symbol=symbol,
            timeframe=params.timeframe,
            candle_timestamp=ts,
            action=side,
            confidence=baseline_conf,
            entry_price=close,
            stop_loss_price=sl_price,
            take_profit_price=tp_price,
            risk_reward_ratio=raw_rr,
            confirmations_met=score,
            confirmations_total=5,
            reason=(
                f"[{mode_tag}][{regime.regime}][{selected_strategy}] "
                f"{side} {score}/5 ({primary_trend}, ADX={inds.adx_14:.1f}, netRR={net_rr:.2f}): {', '.join(met_names)}"
            ),
            indicators=inds,
            algo_mode=params.algo_mode,
            regime=regime.regime,
            selected_strategy=selected_strategy,
            position_size_multiplier=final_scale,
            ai_confidence=ai.ai_confidence,
            ai_baseline_note=ai.baseline_note,
            net_risk_reward_ratio=net_rr,
        )

    def _analyze_mtf(
        self,
        mtf_data: dict[str, pd.DataFrame] | None,
        decision_ts: int,
        exec_regime: RegimeAssessment,
        exec_df: pd.DataFrame | None = None,
        exec_tf: str = "5m",
    ) -> dict:
        result = {
            "primary_trend_1h": "NEUTRAL",
            "macro_trend_4h": "NEUTRAL",
            "effective_regime": exec_regime,
            "m1_ok_buy": True,
            "m1_ok_sell": True,
        }
        if not mtf_data:
            if exec_df is not None and len(exec_df) >= 60:
                last = exec_df.iloc[-1]
                c = float(last["close"])
                e200 = float(last.get("ema_200", c))
                e50 = float(last.get("ema_50", c))
                if c > e200 and e50 >= e200:
                    result["primary_trend_1h"] = "BULLISH"
                    result["macro_trend_4h"] = "BULLISH"
                elif c < e200 and e50 <= e200:
                    result["primary_trend_1h"] = "BEARISH"
                    result["macro_trend_4h"] = "BEARISH"
            return result

        def _classify_htf_trend(df_htf: pd.DataFrame | None) -> str:
            if df_htf is None or len(df_htf) < 25:
                return "NEUTRAL"
            idx = int(df_htf["timestamp"].searchsorted(decision_ts, side="right"))
            if idx < 25:
                return "NEUTRAL"
            r = df_htf.iloc[idx - 1]
            ch = float(r["close"])
            e21 = float(r["ema_21"])
            e50 = float(r["ema_50"])
            e200 = float(r.get("ema_200", e50))
            st = int(r.get("supertrend_direction", 1))
            if ch > e21 >= e50 and (ch >= e200 or st == 1):
                return "BULLISH"
            if ch < e21 <= e50 and (ch <= e200 or st == -1):
                return "BEARISH"
            return "NEUTRAL"

        if exec_tf != "1h":
            result["primary_trend_1h"] = _classify_htf_trend(mtf_data.get("1h"))
        if exec_tf != "4h":
            result["macro_trend_4h"] = _classify_htf_trend(mtf_data.get("4h"))

        # 15M confirmation regime
        df_15m = mtf_data.get("15m")
        if df_15m is not None and len(df_15m) >= 35:
            idx_15m = int(df_15m["timestamp"].searchsorted(decision_ts, side="right"))
            if idx_15m >= 35:
                slice_15m = df_15m.iloc[max(0, idx_15m - 60):idx_15m]
                r15 = self.regime_detector.classify(slice_15m)
                if r15.regime in ("LOW_LIQUIDITY", "HIGH_VOLATILITY"):
                    result["effective_regime"] = r15

        # 1M optional execution timing refinement
        df_1m = mtf_data.get("1m")
        if df_1m is not None and len(df_1m) >= 20:
            idx_1m = int(df_1m["timestamp"].searchsorted(decision_ts, side="right"))
            if idx_1m >= 20:
                r1m = df_1m.iloc[idx_1m - 1]
                rsi1m = float(r1m.get("rsi_14", 50.0))
                if rsi1m > 84.0:
                    result["m1_ok_buy"] = False
                if rsi1m < 16.0:
                    result["m1_ok_sell"] = False

        return result

    def _evaluate_trend_momentum(
        self,
        df: pd.DataFrame,
        row: pd.Series,
        inds: IndicatorValues,
        params: StrategyParameters,
        regime: RegimeAssessment,
    ):
        prev = df.iloc[-2]
        close = float(row["close"])
        open_px = float(row["open"])
        prev_hist = float(prev.get("macd_histogram", 0.0))
        ema21_slope = float(row.get("ema_21_slope", 0.0))
        dc_mid_20 = float(row.get("dc_mid_20", close))
        dc_prev_up = float(row.get("dc_prev_upper_20", close))
        dc_prev_dn = float(row.get("dc_prev_lower_20", close))
        req = self._min_req_confirmations(params, 2)

        # Anti-chase guard: avoid entering already-overextended spikes
        dist_from_ema21 = abs(close - inds.ema_21) / max(inds.atr_14, 1e-9)
        if dist_from_ema21 > 1.85:
            return None

        recent_dip = float(df["low"].iloc[-3:].min()) <= inds.ema_21 + 0.45 * inds.atr_14
        recent_pop = float(df["high"].iloc[-3:].max()) >= inds.ema_21 - 0.45 * inds.atr_14

        buy_checks = {
            "ema_structure": (
                inds.ema_9 > inds.ema_21 > inds.ema_50
                if params.algo_mode == "low"
                else inds.ema_9 > inds.ema_21 and close >= inds.ema_50
            ),
            "donchian_or_pullback": (
                close > dc_mid_20
                or close >= dc_prev_up
                or (recent_dip and close > open_px and inds.ema_21 > inds.ema_50 and ema21_slope > 0.0)
            ),
            "vwap_supertrend": (close >= inds.vwap and inds.supertrend_direction == 1)
            or (params.algo_mode in ("high", "max_high", "ultra_high") and inds.supertrend_direction == 1 and ema21_slope > 0.0 and close > open_px),
            "rsi_macd": (params.rsi_buy_min <= inds.rsi_14 <= params.rsi_buy_max)
            and ((inds.macd_line > inds.macd_signal and inds.macd_histogram >= prev_hist) or (recent_dip and inds.macd_histogram > prev_hist)),
            "volume_confirm": inds.volume_ratio >= params.min_volume_ratio,
        }
        sell_checks = {
            "ema_structure": (
                inds.ema_9 < inds.ema_21 < inds.ema_50
                if params.algo_mode == "low"
                else inds.ema_9 < inds.ema_21 and close <= inds.ema_50
            ),
            "donchian_or_pullback": (
                close < dc_mid_20
                or close <= dc_prev_dn
                or (recent_pop and close < open_px and inds.ema_21 < inds.ema_50 and ema21_slope < 0.0)
            ),
            "vwap_supertrend": (close <= inds.vwap and inds.supertrend_direction == -1)
            or (params.algo_mode in ("high", "max_high", "ultra_high") and inds.supertrend_direction == -1 and ema21_slope < 0.0 and close < open_px),
            "rsi_macd": (params.rsi_sell_min <= inds.rsi_14 <= params.rsi_sell_max)
            and ((inds.macd_line < inds.macd_signal and inds.macd_histogram <= prev_hist) or (recent_pop and inds.macd_histogram < prev_hist)),
            "volume_confirm": inds.volume_ratio >= params.min_volume_ratio,
        }

        b_score = sum(1 for v in buy_checks.values() if v)
        s_score = sum(1 for v in sell_checks.values() if v)
        slope_ok_buy = ema21_slope > 0.0
        slope_ok_sell = ema21_slope < 0.0

        cont_req = max(req, 4)
        buy_pb = (
            recent_dip
            and close > open_px
            and close > inds.ema_9
            and inds.ema_21 > inds.ema_50
            and ema21_slope > 0.0
            and inds.supertrend_direction == 1
            and (40.0 <= inds.rsi_14 <= 65.0)
            and (inds.macd_line > inds.macd_signal or inds.macd_histogram > prev_hist)
            and inds.volume_ratio >= min(0.7, params.min_volume_ratio)
        )
        sell_pb = (
            recent_pop
            and close < open_px
            and close < inds.ema_9
            and inds.ema_21 < inds.ema_50
            and ema21_slope < 0.0
            and inds.supertrend_direction == -1
            and (35.0 <= inds.rsi_14 <= 60.0)
            and (inds.macd_line < inds.macd_signal or inds.macd_histogram < prev_hist)
            and inds.volume_ratio >= min(0.7, params.min_volume_ratio)
        )

        if (buy_pb or (b_score >= cont_req and b_score > s_score)) and regime.trend_bias != "BEARISH" and slope_ok_buy and self._anchor_ok("BUY", inds, params):
            sl = close - params.atr_sl_multiplier * inds.atr_14
            tp = close + params.atr_tp_multiplier * inds.atr_14
            score_out = max(b_score, 4 if buy_pb else b_score)
            tags = ["pullback_ema21"] + [k for k, v in buy_checks.items() if v] if buy_pb else [k for k, v in buy_checks.items() if v]
            return ("BUY", score_out, tags, sl, tp)

        if (sell_pb or (s_score >= cont_req and s_score > b_score)) and regime.trend_bias != "BULLISH" and slope_ok_sell and self._anchor_ok("SELL", inds, params):
            sl = close + params.atr_sl_multiplier * inds.atr_14
            tp = close - params.atr_tp_multiplier * inds.atr_14
            score_out = max(s_score, 4 if sell_pb else s_score)
            tags = ["pullback_ema21"] + [k for k, v in sell_checks.items() if v] if sell_pb else [k for k, v in sell_checks.items() if v]
            return ("SELL", score_out, tags, sl, tp)

        return None

    def _evaluate_breakout(
        self,
        df: pd.DataFrame,
        row: pd.Series,
        inds: IndicatorValues,
        params: StrategyParameters,
        regime: RegimeAssessment,
    ):
        close = float(row["close"])
        dc_prev_up = float(row.get("dc_prev_upper_20", inds.donchian_upper))
        dc_prev_dn = float(row.get("dc_prev_lower_20", inds.donchian_lower))
        req = self._min_req_confirmations(params, 3)

        buy_checks = {
            "breakout_level": close > dc_prev_up or close > inds.bb_upper,
            "ema_align": inds.ema_9 > inds.ema_21,
            "supertrend_vwap": inds.supertrend_direction == 1 and close >= inds.vwap,
            "momentum_ok": inds.macd_line > inds.macd_signal and inds.rsi_14 >= 50.0,
            "volume_surge": inds.volume_ratio >= max(1.1, params.min_volume_ratio),
        }
        sell_checks = {
            "breakout_level": close < dc_prev_dn or close < inds.bb_lower,
            "ema_align": inds.ema_9 < inds.ema_21,
            "supertrend_vwap": inds.supertrend_direction == -1 and close <= inds.vwap,
            "momentum_ok": inds.macd_line < inds.macd_signal and inds.rsi_14 <= 50.0,
            "volume_surge": inds.volume_ratio >= max(1.1, params.min_volume_ratio),
        }

        b_score = sum(1 for v in buy_checks.values() if v)
        s_score = sum(1 for v in sell_checks.values() if v)

        if b_score >= req and regime.trend_bias == "BULLISH" and self._anchor_ok("BUY", inds, params):
            sl = close - params.atr_sl_multiplier * inds.atr_14
            tp = close + params.atr_tp_multiplier * inds.atr_14
            return ("BUY", b_score, [k for k, v in buy_checks.items() if v], sl, tp)
        if s_score >= req and regime.trend_bias == "BEARISH" and self._anchor_ok("SELL", inds, params):
            sl = close + params.atr_sl_multiplier * inds.atr_14
            tp = close - params.atr_tp_multiplier * inds.atr_14
            return ("SELL", s_score, [k for k, v in sell_checks.items() if v], sl, tp)
        return None

    def _evaluate_mean_reversion(
        self,
        df: pd.DataFrame,
        row: pd.Series,
        inds: IndicatorValues,
        params: StrategyParameters,
    ):
        # Conservative mean reversion & Bollinger wick reclaim in confirmed RANGING regime
        prev = df.iloc[-2]
        close = float(row["close"])
        open_px = float(row["open"])
        high_px = float(row["high"])
        low_px = float(row["low"])
        prev_close = float(prev["close"])
        bb_mid = float(row.get("bb_mid", inds.vwap))
        req = self._min_req_confirmations(params, 3)

        rng = max(high_px - low_px, 1e-9)
        lower_wick = (min(open_px, close) - low_px) / rng
        upper_wick = (high_px - max(open_px, close)) / rng

        buy_checks = {
            "bb_lower_reclaim": prev_close <= float(prev.get("bb_lower", inds.bb_lower))
            or inds.bb_pct_b <= 0.18
            or (low_px <= inds.bb_lower and lower_wick >= 0.30),
            "rsi_oversold_turn": inds.rsi_14 <= 38.0 and inds.rsi_14 > float(prev.get("rsi_14", inds.rsi_14)),
            "bullish_bar": close > open_px,
            "below_mean": close < bb_mid,
            "volume_ok": inds.volume_ratio >= 0.70,
        }
        sell_checks = {
            "bb_upper_reclaim": prev_close >= float(prev.get("bb_upper", inds.bb_upper))
            or inds.bb_pct_b >= 0.82
            or (high_px >= inds.bb_upper and upper_wick >= 0.30),
            "rsi_overbought_turn": inds.rsi_14 >= 62.0 and inds.rsi_14 < float(prev.get("rsi_14", inds.rsi_14)),
            "bearish_bar": close < open_px,
            "above_mean": close > bb_mid,
            "volume_ok": inds.volume_ratio >= 0.70,
        }

        b_score = sum(1 for v in buy_checks.values() if v)
        s_score = sum(1 for v in sell_checks.values() if v)

        buy_anchor = True if params.algo_mode != "ultra_high" else (buy_checks["bullish_bar"] and buy_checks["below_mean"])
        sell_anchor = True if params.algo_mode != "ultra_high" else (sell_checks["bearish_bar"] and sell_checks["above_mean"])

        if b_score >= req and b_score > s_score and buy_anchor:
            sl = close - params.atr_sl_multiplier * inds.atr_14
            tp = close + params.atr_tp_multiplier * inds.atr_14
            return ("BUY", b_score, [k for k, v in buy_checks.items() if v], sl, tp)
        if s_score >= req and s_score > b_score and sell_anchor:
            sl = close + params.atr_sl_multiplier * inds.atr_14
            tp = close - params.atr_tp_multiplier * inds.atr_14
            return ("SELL", s_score, [k for k, v in sell_checks.items() if v], sl, tp)
        return None

    @staticmethod
    def _macro_direction(exec_tf: str, row: pd.Series, mtf_info: dict) -> tuple[bool, bool, str]:
        """Returns (macro_allows_buy, macro_allows_sell, label) avoiding counter-HTF traps."""
        close = float(row["close"])
        ema50 = float(row.get("ema_50", close))
        ema200 = float(row.get("ema_200", ema50))
        t1 = mtf_info.get("primary_trend_1h", "NEUTRAL")
        t4 = mtf_info.get("macro_trend_4h", "NEUTRAL")

        if exec_tf in ("1m", "5m", "15m"):
            bull_ok = (t1 == "BULLISH") and (t4 != "BEARISH")
            bear_ok = (t1 == "BEARISH") and (t4 != "BULLISH")
            label = f"1H={t1},4H={t4}"
            return bull_ok, bear_ok, label
        if exec_tf == "1h":
            bull_ok = t4 == "BULLISH" or (t4 == "NEUTRAL" and close > ema200 and ema50 >= ema200)
            bear_ok = t4 == "BEARISH" or (t4 == "NEUTRAL" and close < ema200 and ema50 <= ema200)
            macro = "BULLISH" if bull_ok and not bear_ok else ("BEARISH" if bear_ok and not bull_ok else t4)
            return bull_ok, bear_ok, f"4H={macro}"
        bull_ok = close >= ema200 or ema50 >= ema200
        bear_ok = close <= ema200 or ema50 <= ema200
        macro = "BULLISH" if bull_ok and not bear_ok else ("BEARISH" if bear_ok and not bull_ok else "NEUTRAL")
        return bull_ok, bear_ok, f"MACRO={macro}"

    @staticmethod
    def _min_cost_multiplier(params: StrategyParameters) -> float:
        if params.timeframe in ("1m", "5m", "15m"):
            return 4.50
        if params.algo_mode == "ultra_high":
            return 2.20
        return 2.80

    @staticmethod
    def _min_req_confirmations(params: StrategyParameters, default_floor: int) -> int:
        return max(max(default_floor, 3), min(5, params.min_confirmations))

    @staticmethod
    def _anchor_ok(side: SignalType, inds: IndicatorValues, params: StrategyParameters) -> bool:
        """Enforces a directional trend/momentum anchor for ultra_high entries."""
        if params.algo_mode != "ultra_high":
            return True
        if side == "BUY":
            return inds.supertrend_direction == 1 or inds.ema_9 > inds.ema_21
        return inds.supertrend_direction == -1 or inds.ema_9 < inds.ema_21

    @staticmethod
    def _dynamic_min_net_rr(params: StrategyParameters) -> float:
        """Dynamic minimum net R:R after fees/slippage/funding, scaled to ALGO_MODE."""
        mode_net_floor = {
            "low": 1.00,
            "medium": 0.90,
            "high": 0.85,
            "max_high": 0.80,
            "ultra_high": 0.65,
            "auto_select": 0.65,
        }.get(params.algo_mode, 0.90)
        mode_raw_default = {
            "low": 1.8,
            "medium": 1.6,
            "high": 1.6,
            "max_high": 1.6,
            "ultra_high": 1.4,
            "auto_select": 1.35,
        }.get(params.algo_mode, 1.6)
        scale = params.min_risk_reward / max(mode_raw_default, 1e-9)
        return max(0.50, mode_net_floor * scale)

    def _resolve_auto_select(
        self,
        df: pd.DataFrame,
        symbol: str,
        params: StrategyParameters,
        mtf_data: dict[str, pd.DataFrame] | None,
        regime: RegimeAssessment,
    ) -> tuple[StrategyParameters, str, float]:
        """Causally chooses the highest-expectancy ALGO_MODE from closed rolling history + current regime."""
        if params.algo_mode != "auto_select":
            return params, params.algo_mode, 1.0

        row = df.iloc[-1]
        ts = int(row["timestamp"])
        close = float(row["close"])
        adx = float(row.get("adx_14", 0.0))
        ema21 = float(row.get("ema_21", close))
        ema50 = float(row.get("ema_50", close))
        atr_pct = float(row.get("atr_pct", 0.0))
        atr_pct_avg = max(float(row.get("atr_pct_sma_50", atr_pct)), 1e-9)
        atr_ratio = atr_pct / atr_pct_avg
        ema_spread = abs(ema21 - ema50) / max(close, 1e-9)

        # Regime-based initial prior
        if adx < 21.0 and ema_spread < 0.015 and atr_ratio < 1.5:
            base_m = "ultra_high"
        elif adx >= 18.0 and atr_ratio < 1.85:
            base_m = "max_high"
        elif adx >= 14.0:
            base_m = "high"
        else:
            base_m = "medium"

        # Rolling causal walk-forward mode scoring over closed bars strictly < current bar
        lookback = 220 if params.timeframe == "4h" else (360 if params.timeframe == "1h" else 420)
        key = (symbol, params.timeframe)
        cache_entry = self._auto_cache.get(key)
        n_bars = len(df)
        need_refresh = (
            cache_entry is None
            or ts <= cache_entry["ts"]
            or abs(n_bars - cache_entry["n"]) >= 40
        )
        if need_refresh and n_bars >= 120:
            hist = df.iloc[max(0, n_bars - 1 - lookback) : n_bars - 1]
            scores = self._score_modes_on_history(hist, mtf_data, params)
            cache_entry = {"ts": ts, "n": n_bars, "scores": scores}
            self._auto_cache[key] = cache_entry
        scores = cache_entry["scores"] if cache_entry else {}

        picked = base_m
        if scores:
            best_roll = max(scores, key=scores.get)
            if scores.get(best_roll, 0.0) < -0.5:
                picked = "low"
            elif scores.get(best_roll, 0.0) > scores.get(base_m, 0.0) + 1.0 and best_roll != "low":
                picked = best_roll

        if regime.regime == "HIGH_VOLATILITY" and picked in ("low", "medium"):
            picked = "high"

        eff_params = StrategyParameters.for_algo_mode(
            picked,  # type: ignore[arg-type]
            strategy_name=params.strategy_name,
            timeframe=params.timeframe,
            use_closed_candles_only=params.use_closed_candles_only,
            fee_rate=params.fee_rate,
            slippage_bps=params.slippage_bps,
            funding_rate_bps=params.funding_rate_bps,
            enable_ai_assist=params.enable_ai_assist,
        )
        return eff_params, picked, _AUTO_RISK_SCALE.get(picked, 0.85)

    def _score_modes_on_history(
        self,
        hist: pd.DataFrame,
        mtf_data: dict[str, pd.DataFrame] | None,
        base_params: StrategyParameters,
    ) -> dict[str, float]:
        """Fast causal vector simulation over recent closed bars to rank candidate modes."""
        n = len(hist)
        if n < 80:
            return {}

        opens = hist["open"].to_numpy(dtype=float)
        highs = hist["high"].to_numpy(dtype=float)
        lows = hist["low"].to_numpy(dtype=float)
        closes = hist["close"].to_numpy(dtype=float)
        ts_arr = hist["timestamp"].to_numpy(dtype=int)
        atrs = hist["atr_14"].to_numpy(dtype=float)
        e9 = hist["ema_9"].to_numpy(dtype=float)
        e21 = hist["ema_21"].to_numpy(dtype=float)
        e50 = hist["ema_50"].to_numpy(dtype=float)
        e200 = hist["ema_200"].to_numpy(dtype=float) if "ema_200" in hist else e50
        slope21 = hist["ema_21_slope"].to_numpy(dtype=float) if "ema_21_slope" in hist else np.zeros(n)
        adx = hist["adx_14"].to_numpy(dtype=float)
        rsi = hist["rsi_14"].to_numpy(dtype=float)
        macd = hist["macd_line"].to_numpy(dtype=float)
        msig = hist["macd_signal"].to_numpy(dtype=float)
        hist_m = hist["macd_histogram"].to_numpy(dtype=float)
        st = hist["supertrend_direction"].to_numpy(dtype=float)
        vwap = hist["vwap"].to_numpy(dtype=float)
        vr = hist["volume_ratio"].to_numpy(dtype=float)
        bb_up = hist["bb_upper"].to_numpy(dtype=float)
        bb_mid = hist["bb_mid"].to_numpy(dtype=float)
        bb_lo = hist["bb_lower"].to_numpy(dtype=float)
        pct_b = hist["bb_pct_b"].to_numpy(dtype=float)
        atr_pct = hist["atr_pct"].to_numpy(dtype=float)
        atr_avg = hist["atr_pct_sma_50"].to_numpy(dtype=float) if "atr_pct_sma_50" in hist else atr_pct
        dc_mid = hist["dc_mid_20"].to_numpy(dtype=float) if "dc_mid_20" in hist else closes

        def _htf_labels(key: str) -> list[str]:
            if not mtf_data or key not in mtf_data or len(mtf_data[key]) < 25:
                return ["NEUTRAL"] * n
            hd = mtf_data[key]
            hts = hd["timestamp"].to_numpy(dtype=int)
            hc = hd["close"].to_numpy(dtype=float)
            h21 = hd["ema_21"].to_numpy(dtype=float)
            h50 = hd["ema_50"].to_numpy(dtype=float)
            h200 = hd["ema_200"].to_numpy(dtype=float) if "ema_200" in hd else h50
            hst = hd["supertrend_direction"].to_numpy(dtype=float)
            idxs = np.searchsorted(hts, ts_arr, side="right") - 1
            lbls = []
            for idx in idxs:
                if idx < 25:
                    lbls.append("NEUTRAL")
                elif hc[idx] > h21[idx] >= h50[idx] and (hc[idx] >= h200[idx] or hst[idx] == 1):
                    lbls.append("BULLISH")
                elif hc[idx] < h21[idx] <= h50[idx] and (hc[idx] <= h200[idx] or hst[idx] == -1):
                    lbls.append("BEARISH")
                else:
                    lbls.append("NEUTRAL")
            return lbls

        t1 = _htf_labels("1h") if base_params.timeframe != "1h" else ["NEUTRAL"] * n
        t4 = _htf_labels("4h") if base_params.timeframe != "4h" else ["NEUTRAL"] * n

        rt_cost = 2.0 * base_params.fee_rate + 2.0 * (base_params.slippage_bps / 10_000.0) + (base_params.funding_rate_bps / 10_000.0)
        mode_cfg = {
            "low": (1.5, 3.0, 1.50, 1.95, 16.0, 0.90, 2, 0.25),
            "medium": (1.4, 2.8, 1.50, 1.85, 16.0, 0.85, 1, 0.50),
            "high": (1.4, 2.8, 1.50, 1.85, 16.0, 0.75, 1, 0.75),
            "max_high": (1.4, 2.8, 1.50, 1.85, 14.0, 0.75, 1, 1.00),
            "ultra_high": (1.3, 2.1, 1.30, 1.50, 12.0, 0.65, 0, 0.50),
        }

        scores: dict[str, float] = {}
        tf = base_params.timeframe
        cost_mult = 4.5 if tf in ("1m", "5m", "15m") else 2.8

        for mname, (sl_m, tp_m, be_r, tr_r, min_adx_m, min_vr_m, cd_m, risk_pct) in mode_cfg.items():
            r_sum = 0.0
            gp = 0.0
            gl = 0.0
            wins = 0
            losses = 0
            pos = None
            last_s = -1000
            for k in range(60, n - 1):
                no, nh, nl = opens[k + 1], highs[k + 1], lows[k + 1]
                if pos is not None:
                    side_p, en, sl_v, tp_v, rd, av, hi, lo, be_m = pos
                    ex = None
                    if side_p == 1:
                        if nl <= sl_v:
                            ex = min(no, sl_v) * 0.9995
                        elif nh >= tp_v:
                            ex = max(no, tp_v) * 0.9995
                        else:
                            hi = max(hi, nh)
                            if not be_m and (nh - en) >= be_r * rd:
                                sl_v = max(sl_v, en * (1.0 + rt_cost))
                                be_m = True
                            if (nh - en) >= tr_r * rd:
                                sl_v = max(sl_v, hi - 1.1 * av)
                            pos = (side_p, en, sl_v, tp_v, rd, av, hi, lo, be_m)
                    else:
                        if nh >= sl_v:
                            ex = max(no, sl_v) * 1.0005
                        elif nl <= tp_v:
                            ex = min(no, tp_v) * 1.0005
                        else:
                            lo = min(lo, nl)
                            if not be_m and (en - nl) >= be_r * rd:
                                sl_v = min(sl_v, en * (1.0 - rt_cost))
                                be_m = True
                            if (en - nl) >= tr_r * rd:
                                sl_v = min(sl_v, lo + 1.1 * av)
                            pos = (side_p, en, sl_v, tp_v, rd, av, hi, lo, be_m)
                    if ex is not None:
                        r_net = (((ex - en) if side_p == 1 else (en - ex)) / rd) - (rt_cost * en / rd)
                        r_sum += r_net
                        if r_net > 0:
                            wins += 1
                            gp += r_net
                        else:
                            losses += 1
                            gl += abs(r_net)
                        pos = None
                    continue

                if (k - last_s) <= cd_m:
                    continue
                atr_k = atrs[k]
                c_k = closes[k]
                if math.isnan(atr_k) or atr_k <= 0 or math.isnan(e50[k]) or vr[k] < 0.25:
                    continue
                ar = atr_pct[k] / max(atr_avg[k], 1e-9)
                if ar >= 2.2:
                    continue
                if tp_m * atr_k < cost_mult * c_k * rt_cost:
                    continue

                if tf in ("1m", "5m", "15m"):
                    mb = t1[k] == "BULLISH" and t4[k] != "BEARISH"
                    ms = t1[k] == "BEARISH" and t4[k] != "BULLISH"
                elif tf == "1h":
                    mb = t4[k] == "BULLISH" or (t4[k] == "NEUTRAL" and c_k > e200[k] and e50[k] >= e200[k])
                    ms = t4[k] == "BEARISH" or (t4[k] == "NEUTRAL" and c_k < e200[k] and e50[k] <= e200[k])
                else:
                    mb = c_k >= e200[k] or e50[k] >= e200[k]
                    ms = c_k <= e200[k] or e50[k] <= e200[k]

                act = 0
                spread = abs(e21[k] - e50[k]) / max(c_k, 1e-9)
                rng = max(highs[k] - lows[k], 1e-9)
                lw = (min(opens[k], c_k) - lows[k]) / rng
                uw = (highs[k] - max(opens[k], c_k)) / rng
                if adx[k] < 21.5 and spread < 0.015 and ar < 1.5:
                    bs_mr = (
                        (closes[k - 1] <= bb_lo[k - 1] or pct_b[k] <= 0.18 or (lows[k] <= bb_lo[k] and lw >= 0.30))
                        + (rsi[k] <= 38.0 and rsi[k] > rsi[k - 1])
                        + (c_k > opens[k])
                        + (c_k < bb_mid[k])
                        + (vr[k] >= 0.65)
                    )
                    ss_mr = (
                        (closes[k - 1] >= bb_up[k - 1] or pct_b[k] >= 0.82 or (highs[k] >= bb_up[k] and uw >= 0.30))
                        + (rsi[k] >= 62.0 and rsi[k] < rsi[k - 1])
                        + (c_k < opens[k])
                        + (c_k > bb_mid[k])
                        + (vr[k] >= 0.65)
                    )
                    if bs_mr >= 4 and bs_mr > ss_mr and c_k > opens[k] and c_k < bb_mid[k] and mb:
                        act = 1
                    elif ss_mr >= 4 and ss_mr > bs_mr and c_k < opens[k] and c_k > bb_mid[k] and ms:
                        act = -1
                elif adx[k] >= min_adx_m and abs(c_k - e21[k]) / max(atr_k, 1e-9) <= 1.85:
                    rdip = min(lows[k - 2 : k + 1]) <= e21[k] + 0.45 * atr_k
                    rpop = max(highs[k - 2 : k + 1]) >= e21[k] - 0.45 * atr_k
                    if (rdip and c_k > opens[k] and c_k > e9[k] and e21[k] > e50[k] and slope21[k] > 0 and st[k] == 1 and 40.0 <= rsi[k] <= 65.0 and (macd[k] > msig[k] or hist_m[k] > hist_m[k - 1]) and vr[k] >= min_vr_m and mb):
                        act = 1
                    elif (rpop and c_k < opens[k] and c_k < e9[k] and e21[k] < e50[k] and slope21[k] < 0 and st[k] == -1 and 35.0 <= rsi[k] <= 60.0 and (macd[k] < msig[k] or hist_m[k] < hist_m[k - 1]) and vr[k] >= min_vr_m and ms):
                        act = -1
                    else:
                        bc = (e9[k] > e21[k] and c_k >= e50[k]) + (c_k > dc_mid[k]) + (c_k >= vwap[k] and st[k] == 1) + (40.0 <= rsi[k] <= 76.0 and macd[k] > msig[k] and hist_m[k] >= hist_m[k - 1]) + (vr[k] >= min_vr_m)
                        sc = (e9[k] < e21[k] and c_k <= e50[k]) + (c_k < dc_mid[k]) + (c_k <= vwap[k] and st[k] == -1) + (24.0 <= rsi[k] <= 60.0 and macd[k] < msig[k] and hist_m[k] <= hist_m[k - 1]) + (vr[k] >= min_vr_m)
                        if bc >= 4 and bc > sc and slope21[k] > 0 and (st[k] == 1 or e9[k] > e21[k]) and mb:
                            act = 1
                        elif sc >= 4 and sc > bc and slope21[k] < 0 and (st[k] == -1 or e9[k] < e21[k]) and ms:
                            act = -1

                if act != 0:
                    en = no * (1.0005 if act == 1 else 0.9995)
                    rd = sl_m * atr_k
                    sl_v = en - rd if act == 1 else en + rd
                    tp_v = en + tp_m * atr_k if act == 1 else en - tp_m * atr_k
                    pos = (act, en, sl_v, tp_v, rd, atr_k, en, en, False)
                    last_s = k

            tot = wins + losses
            if tot == 0:
                scores[mname] = 0.0
            else:
                pf = gp / max(gl, 0.35)
                wr = wins / tot
                scores[mname] = (r_sum * (risk_pct / 0.50)) * min(pf, 2.2) + (wr - 0.48) * 1.5
        return scores

    @classmethod
    def _adjust_tp_for_costs(
        cls,
        side: SignalType,
        entry: float,
        sl: float,
        tp: float,
        atr: float,
        params: StrategyParameters,
    ) -> float:
        """Expands TP conservatively (up to 1.45x ATR target, max 3.3 ATR) when fee/slippage drag compresses 5m net R:R."""
        round_trip_cost = entry * (
            2.0 * params.fee_rate
            + 2.0 * (params.slippage_bps / 10_000.0)
            + (params.funding_rate_bps / 10_000.0)
        )
        gross_risk = abs(entry - sl)
        gross_reward = abs(tp - entry)
        min_net_rr = cls._dynamic_min_net_rr(params)
        needed_reward = max(
            gross_reward,
            (gross_risk + round_trip_cost) * min_net_rr + round_trip_cost + (1e-11 * entry),
        )
        if params.algo_mode == "ultra_high":
            max_reward = max(gross_reward, min(1.5 * atr, 1.30 * params.atr_tp_multiplier * atr))
        else:
            max_reward = max(gross_reward, min(3.3 * atr, 1.45 * params.atr_tp_multiplier * atr))
        target_reward = min(needed_reward, max_reward)
        if target_reward <= gross_reward:
            return tp
        return entry + target_reward if side == "BUY" else entry - target_reward

    @staticmethod
    def _compute_net_rr(
        side: SignalType,
        entry: float,
        sl: float,
        tp: float,
        fee_rate: float,
        slippage_bps: float,
        funding_bps: float,
    ) -> tuple[float, float, float, float]:
        gross_risk = abs(entry - sl)
        gross_reward = abs(tp - entry)
        if gross_risk <= 0.0:
            return 0.0, 0.0, 0.0, 0.0
        raw_rr = gross_reward / gross_risk
        round_trip_cost = entry * (2.0 * fee_rate + 2.0 * (slippage_bps / 10_000.0) + (funding_bps / 10_000.0))
        net_reward = max(0.0, gross_reward - round_trip_cost)
        net_risk = gross_risk + round_trip_cost
        return raw_rr, net_reward / max(net_risk, 1e-9), gross_reward, round_trip_cost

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
            ema_200=fval("ema_200", fval("ema_50")),
            donchian_upper=fval("dc_upper_20", fval("close")),
            donchian_lower=fval("dc_lower_20", fval("close")),
        )

    @staticmethod
    def _hold(
        symbol: str,
        params: StrategyParameters,
        ts: int,
        close: float,
        inds: IndicatorValues,
        regime: str,
        selected_strategy: str,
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
            regime=regime,
            selected_strategy=selected_strategy,
            position_size_multiplier=1.0,
            ai_confidence=0.0,
            ai_baseline_note="",
            net_risk_reward_ratio=0.0,
        )
