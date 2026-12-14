"""MTF Pullback & Wick-Reversion Pro strategy optimized on real Delta Exchange charts."""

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
from strategies.quant_engine import AdaptiveQuantStrategy


class MtfPullbackProStrategy(AdaptiveQuantStrategy):
    """Focuses on trend pullbacks to EMA21/EMA9 value and high-probability ranging BB/wick reversals."""

    name = "mtf_pullback_pro"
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
        row = df.iloc[-1]
        ts = int(row["timestamp"])
        close = float(row["close"])
        open_px = float(row["open"])
        high_px = float(row["high"])
        low_px = float(row["low"])
        inds = self._extract_indicators(row)

        if len(df) < self.min_candles:
            return self._hold(
                symbol, params, ts, close, inds, "UNCERTAIN", self.name,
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
                symbol, params, ts, close, inds, "UNCERTAIN", self.name,
                "indicators warming up or non-positive ATR",
            )

        if has_open_position:
            return self._hold(
                symbol, params, ts, close, inds, "UNCERTAIN", self.name,
                f"position already open ({open_side})",
            )

        exec_regime = self.regime_detector.classify(df)
        mtf_info = self._analyze_mtf(mtf_data, ts, exec_regime, df, exec_tf=params.timeframe)
        regime = mtf_info["effective_regime"]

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
                symbol, params, ts, close, inds, regime.regime, self.name,
                f"[{mode_tag}] blocked by regime {regime.regime}",
            )

        size_multiplier = mode_scale
        if regime.regime == "HIGH_VOLATILITY":
            if eff_params.algo_mode in ("low", "medium"):
                return self._hold(
                    symbol, params, ts, close, inds, regime.regime, self.name,
                    f"[{mode_tag}] blocked during HIGH_VOLATILITY",
                )
            size_multiplier *= 0.5

        prev = df.iloc[-2]
        prev_rsi = float(prev.get("rsi_14", inds.rsi_14))
        prev_hist = float(prev.get("macd_histogram", 0.0))
        ema21_slope = float(row.get("ema_21_slope", 0.0))
        ema_spread = abs(inds.ema_21 - inds.ema_50) / max(close, 1e-9)
        atr_ratio = float(row.get("atr_pct", 0.0)) / max(float(row.get("atr_pct_sma_50", 1e-9)), 1e-9)
        bb_mid = float(row.get("bb_mid", inds.vwap))
        recent_low = float(df["low"].iloc[-3:].min())
        recent_high = float(df["high"].iloc[-3:].max())

        macro_bull, macro_bear, primary_trend = self._macro_direction(eff_params.timeframe, row, mtf_info)

        candidate = None
        selected_sub = "pullback_momentum"
        rng = max(high_px - low_px, 1e-9)
        lower_wick = (min(open_px, close) - low_px) / rng
        upper_wick = (high_px - max(open_px, close)) / rng

        # 1. Confirmed ranging mean reversion / Bollinger wick reclaim
        if inds.adx_14 < 21.5 and ema_spread < 0.015 and atr_ratio < 1.5:
            selected_sub = "wick_mean_reversion"
            prev_close = float(prev["close"])
            buy_mr = (
                (prev_close <= float(prev.get("bb_lower", inds.bb_lower)) or inds.bb_pct_b <= 0.16 or (low_px <= inds.bb_lower and lower_wick >= 0.30))
                and inds.rsi_14 <= 37.0 and inds.rsi_14 > prev_rsi
                and close > open_px and close < bb_mid and inds.volume_ratio >= 0.65
            )
            sell_mr = (
                (prev_close >= float(prev.get("bb_upper", inds.bb_upper)) or inds.bb_pct_b >= 0.84 or (high_px >= inds.bb_upper and upper_wick >= 0.30))
                and inds.rsi_14 >= 63.0 and inds.rsi_14 < prev_rsi
                and close < open_px and close > bb_mid and inds.volume_ratio >= 0.65
            )
            if params.timeframe in ("5m", "15m"):
                if mtf_info.get("macro_trend_4h") == "BEARISH":
                    buy_mr = False
                if mtf_info.get("macro_trend_4h") == "BULLISH":
                    sell_mr = False
            if buy_mr:
                candidate = (
                    "BUY", 4, ["bb_wick_reclaim", "rsi_turn", "bullish_bar"],
                    close - eff_params.atr_sl_multiplier * inds.atr_14,
                    close + eff_params.atr_tp_multiplier * inds.atr_14,
                )
            elif sell_mr:
                candidate = (
                    "SELL", 4, ["bb_wick_reject", "rsi_turn", "bearish_bar"],
                    close + eff_params.atr_sl_multiplier * inds.atr_14,
                    close - eff_params.atr_tp_multiplier * inds.atr_14,
                )

        # 2. Trend Pullback-to-EMA21 resume (anti-chase)
        if candidate is None and inds.adx_14 >= eff_params.min_adx:
            dist_21 = abs(close - inds.ema_21) / max(inds.atr_14, 1e-9)
            if dist_21 <= 1.85:
                recent_dip = recent_low <= inds.ema_21 + 0.40 * inds.atr_14
                recent_pop = recent_high >= inds.ema_21 - 0.40 * inds.atr_14
                if (
                    inds.ema_21 > inds.ema_50 and ema21_slope > 0.0
                    and inds.supertrend_direction == 1 and macro_bull and recent_dip
                    and close > open_px and close > inds.ema_9 and (40.0 <= inds.rsi_14 <= 64.0)
                    and inds.macd_histogram > prev_hist
                    and inds.volume_ratio >= 0.70
                ):
                    candidate = (
                        "BUY", 4, ["ema_stack", "pullback_ema21", "supertrend_bull", "macd_turn"],
                        close - eff_params.atr_sl_multiplier * inds.atr_14,
                        close + eff_params.atr_tp_multiplier * inds.atr_14,
                    )
                elif (
                    inds.ema_21 < inds.ema_50 and ema21_slope < 0.0
                    and inds.supertrend_direction == -1 and macro_bear and recent_pop
                    and close < open_px and close < inds.ema_9 and (36.0 <= inds.rsi_14 <= 60.0)
                    and inds.macd_histogram < prev_hist
                    and inds.volume_ratio >= 0.70
                ):
                    candidate = (
                        "SELL", 4, ["ema_stack", "pullback_ema21", "supertrend_bear", "macd_turn"],
                        close + eff_params.atr_sl_multiplier * inds.atr_14,
                        close - eff_params.atr_tp_multiplier * inds.atr_14,
                    )

        if candidate is None:
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, selected_sub,
                f"[{mode_tag}] {selected_sub}: waiting for pullback or range extreme",
            )

        side, score, met_names, sl_price, tp_price = candidate
        if eff_params.require_primary_trend:
            if side == "BUY" and not macro_bull:
                return self._hold(
                    symbol, params, ts, close, inds, regime.regime, selected_sub,
                    f"[{mode_tag}] BUY blocked: macro trend is {primary_trend}",
                )
            if side == "SELL" and not macro_bear:
                return self._hold(
                    symbol, params, ts, close, inds, regime.regime, selected_sub,
                    f"[{mode_tag}] SELL blocked: macro trend is {primary_trend}",
                )

        if not mtf_info["m1_ok_buy"] and side == "BUY":
            return self._hold(symbol, params, ts, close, inds, regime.regime, selected_sub, "1M overextended BUY blocked")
        if not mtf_info["m1_ok_sell"] and side == "SELL":
            return self._hold(symbol, params, ts, close, inds, regime.regime, selected_sub, "1M overextended SELL blocked")

        tp_price = self._adjust_tp_for_costs(side, close, sl_price, tp_price, inds.atr_14, eff_params)
        raw_rr, net_rr, gross_reward, round_trip_cost = self._compute_net_rr(
            side, close, sl_price, tp_price, eff_params.fee_rate, eff_params.slippage_bps, eff_params.funding_rate_bps
        )
        min_net_rr = self._dynamic_min_net_rr(eff_params)
        if raw_rr < eff_params.min_risk_reward:
            return self._hold(symbol, params, ts, close, inds, regime.regime, selected_sub, f"raw R:R {raw_rr:.2f} < {eff_params.min_risk_reward:.2f}")

        min_cost_mult = self._min_cost_multiplier(eff_params)
        if gross_reward < min_cost_mult * round_trip_cost:
            return self._hold(
                symbol, params, ts, close, inds, regime.regime, selected_sub,
                f"[{mode_tag}] {side} TP reward {gross_reward:.6g} < {min_cost_mult:.2f}x cost {round_trip_cost:.6g}",
            )
        if net_rr < min_net_rr:
            return self._hold(symbol, params, ts, close, inds, regime.regime, selected_sub, f"net R:R {net_rr:.2f} < {min_net_rr:.2f}")

        baseline_conf = min(1.0, (score / 5.0) * max(0.7, regime.confidence))
        mtf_aligned = (side == "BUY" and macro_bull) or (side == "SELL" and macro_bear)
        ai = self.ai_selector.assess(
            enabled=eff_params.enable_ai_assist,
            regime=regime,
            adx=inds.adx_14,
            volume_ratio=inds.volume_ratio,
            mtf_aligned=mtf_aligned,
            baseline_confidence=baseline_conf,
            deterministic_strategy=selected_sub,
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
                f"[{mode_tag}][{regime.regime}][{selected_sub}] "
                f"{side} {score}/5 (macro={primary_trend}, ADX={inds.adx_14:.1f}, netRR={net_rr:.2f}): {', '.join(met_names)}"
            ),
            indicators=inds,
            algo_mode=params.algo_mode,
            regime=regime.regime,
            selected_strategy=selected_sub,
            position_size_multiplier=final_scale,
            ai_confidence=ai.ai_confidence,
            ai_baseline_note=ai.baseline_note,
            net_risk_reward_ratio=net_rr,
        )
