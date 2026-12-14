"""Comprehensive unit, Regime, MTF, AI, Backtesting, and gRPC integration tests."""

from __future__ import annotations

import math
import sys
from pathlib import Path

import grpc
import pandas as pd
import pytest

PY_ENGINE_DIR = Path(__file__).resolve().parents[2] / "python-engine"
if str(PY_ENGINE_DIR) not in sys.path:
    sys.path.insert(0, str(PY_ENGINE_DIR))

from ai.selector import AIAssistedSelector  # noqa: E402
from backtesting.engine import (  # noqa: E402
    _compute_position_quantity,
    run_backtest,
    run_portfolio_backtest,
)
from communication.grpc_server import StrategyServicer  # noqa: E402
from communication.proto_gen import ensure_proto_compiled  # noqa: E402
from indicators.technical import add_all_indicators  # noqa: E402
from regime.detector import MarketRegimeDetector  # noqa: E402
from signal_engine.service import CandleInput, SignalEngineService  # noqa: E402
from strategies.base import StrategyParameters  # noqa: E402

ensure_proto_compiled()
from communication import trading_engine_pb2 as pb  # noqa: E402
from communication import trading_engine_pb2_grpc as pb_grpc  # noqa: E402


def generate_trending_candles(n: int = 240, bull: bool = True, vol_boost: bool = True) -> list[CandleInput]:
    candles: list[CandleInput] = []
    price = 50000.0
    start_ts = 1_710_000_000
    for i in range(n):
        if i < n - 30:
            step = (12.0 if bull else -12.0) + 40.0 * math.sin(i / 2.5)
        elif i < n - 12:
            step = (-18.0 if bull else 18.0) + 12.0 * math.cos(i / 2.0)
        else:
            step = 32.0 if bull else -32.0

        o = price
        c = max(1000.0, o + step)
        h = max(o, c) + 25.0
        l = min(o, c) - 25.0
        vol = 100.0 if i < n - 5 else (280.0 if vol_boost else 20.0)
        candles.append(
            CandleInput(
                timestamp=start_ts + i * 300,
                open=o,
                high=h,
                low=l,
                close=c,
                volume=vol,
                is_closed=True,
            )
        )
        price = c
    return candles


def generate_ranging_candles(n: int = 160) -> list[CandleInput]:
    candles: list[CandleInput] = []
    base = 50000.0
    start_ts = 1_710_000_000
    for i in range(n):
        o = base + 80.0 * math.sin(i / 2.0)
        c = base + 80.0 * math.sin((i + 1) / 2.0)
        h = max(o, c) + 15.0
        l = min(o, c) - 15.0
        candles.append(
            CandleInput(
                timestamp=start_ts + i * 300,
                open=o,
                high=h,
                low=l,
                close=c,
                volume=100.0,
                is_closed=True,
            )
        )
    return candles


def generate_oscillating_market(n: int = 350) -> list[CandleInput]:
    candles: list[CandleInput] = []
    price = 60000.0
    start_ts = 1_710_000_000
    for i in range(n):
        regime = 1.0 if (i // 70) % 2 == 0 else -1.0
        step = regime * 45.0 + 15.0 * math.sin(i / 3.0)
        o = price
        c = max(5000.0, o + step)
        h = max(o, c) + 55.0
        l = min(o, c) - 55.0
        vol = 120.0 + (90.0 if i % 5 == 0 else 0.0)
        candles.append(
            CandleInput(
                timestamp=start_ts + i * 300,
                open=o,
                high=h,
                low=l,
                close=c,
                volume=vol,
                is_closed=True,
            )
        )
        price = c
    return candles


def test_technical_indicators_including_ema200_donchian_adx_bollinger():
    candles = generate_trending_candles(220, bull=True)
    df = pd.DataFrame([c.__dict__ for c in candles])
    enriched = add_all_indicators(df)

    expected_cols = {
        "ema_9", "ema_21", "ema_50", "ema_200", "rsi_14", "macd_line", "macd_signal",
        "atr_14", "adx_14", "bb_upper", "bb_lower", "bb_pct_b",
        "dc_upper_20", "dc_lower_20", "dc_upper_55", "dc_lower_55",
        "supertrend", "vwap", "volume_ratio",
    }
    assert expected_cols.issubset(enriched.columns)
    last = enriched.iloc[-1]
    assert last["ema_9"] > last["ema_21"] > last["ema_50"]
    assert last["dc_upper_20"] > last["dc_lower_20"]
    assert last["bb_upper"] > last["bb_lower"]


def test_market_regime_detection_classifies_regimes():
    detector = MarketRegimeDetector()

    # 1. Ranging market
    df_range = add_all_indicators(pd.DataFrame([c.__dict__ for c in generate_ranging_candles(140)]))
    r_range = detector.classify(df_range)
    assert r_range.regime in ("RANGING", "UNCERTAIN")

    # 2. Low liquidity market
    low_liq = generate_ranging_candles(100)
    low_liq[-5:] = [
        CandleInput(c.timestamp, c.open, c.high, c.low, c.close, 0.0, True)
        for c in low_liq[-5:]
    ]
    df_liq = add_all_indicators(pd.DataFrame([c.__dict__ for c in low_liq]))
    r_liq = detector.classify(df_liq)
    assert r_liq.regime == "LOW_LIQUIDITY"


def test_adaptive_quant_mtf_alignment_and_ai_fallback():
    service = SignalEngineService()
    bull_5m = generate_trending_candles(180, bull=True, vol_boost=True)
    bull_1h = generate_trending_candles(120, bull=True, vol_boost=True)
    bear_1h = generate_trending_candles(120, bull=False, vol_boost=True)

    params = StrategyParameters.for_algo_mode(
        "high", strategy_name="adaptive_quant", rsi_buy_max=82.0
    )

    # Aligned 1H bull -> permits BUY (unless regime requires breakout/trend)
    sig_id, eval_aligned, _ = service.evaluate_candles(
        "BTCUSD",
        bull_5m,
        params,
        mtf_candles={"1h": bull_1h, "15m": bull_5m},
    )
    assert sig_id.startswith("sig-")
    assert eval_aligned.regime != "UNCERTAIN"
    if eval_aligned.action == "BUY":
        assert eval_aligned.net_risk_reward_ratio > 0.0
        assert eval_aligned.ai_confidence > 0.0

    # Opposing 1H bear -> primary trend guard strictly blocks BUY
    service2 = SignalEngineService()
    _, eval_counter, _ = service2.evaluate_candles(
        "BTCUSD",
        bull_5m,
        params,
        mtf_candles={"1h": bear_1h},
    )
    assert eval_counter.action != "BUY"

    # AI selector fallback safety
    ai = AIAssistedSelector()
    r = MarketRegimeDetector().classify(add_all_indicators(pd.DataFrame([c.__dict__ for c in bull_5m])))
    res_off = ai.assess(False, r, 22.0, 1.5, True, 0.75, "donchian_trend_momentum")
    assert res_off.used_fallback is True
    assert res_off.ai_confidence == 0.75

    # Dynamic net_rr cost adjustment: realistic 5m ATR passes while zero-edge tiny ATR blocks
    from strategies.quant_engine import AdaptiveQuantStrategy

    adj_tp = AdaptiveQuantStrategy._adjust_tp_for_costs(
        "BUY", entry=100.0, sl=99.69, tp=100.57, atr=0.26, params=params
    )
    raw_rr, net_rr, gross_rew, rt_cost = AdaptiveQuantStrategy._compute_net_rr(
        "BUY", 100.0, 99.69, adj_tp, fee_rate=0.0005, slippage_bps=5.0, funding_bps=1.0
    )
    assert raw_rr >= params.min_risk_reward
    assert gross_rew >= 1.5 * rt_cost
    assert net_rr >= AdaptiveQuantStrategy._dynamic_min_net_rr(params)


def test_backtest_validation_across_all_algo_modes():
    candles = generate_oscillating_market(320)
    for mode, risk_pct in (
        ("low", 0.25),
        ("medium", 0.50),
        ("high", 0.75),
        ("max_high", 1.0),
        ("ultra_high", 0.50),
        ("auto_select", 1.0),
    ):
        params = StrategyParameters.for_algo_mode(mode, strategy_name="adaptive_quant")
        out = run_backtest(
            symbol="BTCUSD",
            candles=candles,
            params=params,
            initial_capital=2000.0,
            risk_per_trade_pct=risk_pct,
            fee_rate=0.0005,
            slippage_bps=5.0,
            train_ratio=0.7,
            contract_value=0.001,
            funding_rate_bps=1.0,
        )
        assert f"Algo Mode: {mode.upper()}" in out.summary_report
        assert "Monte Carlo" in out.validation_report
        assert "Walk-Forward" in out.validation_report
        assert "Parameter Sensitivity" in out.validation_report
        assert out.full_metrics.total_trades == len(out.trades)


@pytest.mark.asyncio
async def test_grpc_server_end_to_end_with_mtf_and_regime():
    server = grpc.aio.server()
    pb_grpc.add_StrategyServiceServicer_to_server(StrategyServicer(), server)
    port = server.add_insecure_port("127.0.0.1:0")
    await server.start()

    try:
        async with grpc.aio.insecure_channel(f"127.0.0.1:{port}") as channel:
            stub = pb_grpc.StrategyServiceStub(channel)

            health = await stub.HealthCheck(pb.HealthRequest(requester="pytest"))
            assert health.healthy is True
            assert "adaptive_quant" in health.available_strategies

            candles = generate_trending_candles(140, bull=True)
            pb_candles = [
                pb.Candle(
                    timestamp=c.timestamp,
                    open=c.open,
                    high=c.high,
                    low=c.low,
                    close=c.close,
                    volume=c.volume,
                    is_closed=c.is_closed,
                )
                for c in candles
            ]
            sig = await stub.AnalyzeMarket(
                pb.AnalyzeMarketRequest(
                    symbol="BTCUSD",
                    product_id=27,
                    timeframe="5m",
                    candles=pb_candles,
                    mtf_series=[
                        pb.TimeframeSeries(timeframe="1h", candles=pb_candles),
                        pb.TimeframeSeries(timeframe="15m", candles=pb_candles),
                    ],
                    config=pb.StrategyConfig(
                        strategy_name="adaptive_quant",
                        timeframe="5m",
                        use_closed_candles_only=True,
                        algo_mode=pb.ALGO_MODE_HIGH,
                        require_primary_trend=True,
                        enable_ai_assist=True,
                    ),
                    tick_size=0.5,
                )
            )
            assert sig.algo_mode == pb.ALGO_MODE_HIGH
            assert sig.regime != pb.MARKET_REGIME_UNSPECIFIED

            bt = await stub.RunBacktest(
                pb.BacktestRequest(
                    symbol="BTCUSD",
                    timeframe="5m",
                    candles=pb_candles,
                    mtf_series=[pb.TimeframeSeries(timeframe="1h", candles=pb_candles)],
                    config=pb.StrategyConfig(
                        strategy_name="adaptive_quant",
                        timeframe="5m",
                        use_closed_candles_only=True,
                        algo_mode=pb.ALGO_MODE_HIGH,
                    ),
                    initial_capital=1000.0,
                    risk_per_trade_pct=0.75,
                    fee_rate=0.0005,
                    slippage_bps=5.0,
                    train_ratio=0.7,
                    contract_value=0.001,
                    max_capital_utilization_pct=35.0,
                    funding_rate_bps=1.0,
                )
            )
            assert bt.symbol == "BTCUSD"
            assert bt.algo_mode == pb.ALGO_MODE_HIGH
            assert "Monte Carlo" in bt.validation_report
    finally:
        await server.stop(grace=1)


def test_micro_tick_sl_tp_normalization_enforces_tick_clearance():
    from signal_engine.service import normalize_protective_prices_to_tick

    # Micro-tick pair like 1000SATSUSD where 2-tick SL was too close to mark/spread
    sl_buy, tp_buy = normalize_protective_prices_to_tick(
        action="BUY",
        entry_price=6.22e-6,
        stop_loss_price=6.20e-6,
        take_profit_price=6.26e-6,
        tick_size=1e-8,
    )
    assert sl_buy <= 6.22e-6 - 4 * 1e-8 + 1e-15
    assert tp_buy >= 6.22e-6 + 5 * 1e-8 - 1e-15

    sl_sell, tp_sell = normalize_protective_prices_to_tick(
        action="SELL",
        entry_price=6.22e-6,
        stop_loss_price=6.23e-6,
        take_profit_price=6.20e-6,
        tick_size=1e-8,
    )
    assert sl_sell >= 6.22e-6 + 4 * 1e-8 - 1e-15
    assert tp_sell <= 6.22e-6 - 5 * 1e-8 + 1e-15


def test_ultra_high_mode_and_auto_select_mode():
    from strategies.quant_engine import AdaptiveQuantStrategy

    candles = generate_trending_candles(140, bull=True)
    df = add_all_indicators(pd.DataFrame([c.__dict__ for c in candles]))
    params = StrategyParameters.for_algo_mode("ultra_high", require_primary_trend=False)
    assert params.min_confirmations == 4
    assert params.atr_sl_multiplier == 1.3
    assert params.atr_tp_multiplier == 2.1
    assert params.min_risk_reward == 1.4

    strat = AdaptiveQuantStrategy()
    eval_res = strat.evaluate(df, symbol="BTCUSD", params=params)
    assert eval_res.algo_mode == "ultra_high"
    if eval_res.action == "BUY":
        assert eval_res.indicators.supertrend_direction == 1 or eval_res.indicators.ema_9 > eval_res.indicators.ema_21

    auto_params = StrategyParameters.for_algo_mode("auto_select", timeframe="4h")
    auto_res = strat.evaluate(df, symbol="BTCUSD", params=auto_params)
    assert auto_res.algo_mode == "auto_select"
    assert auto_res.action in ("BUY", "SELL", "HOLD")
    assert "AUTO_SELECT" in auto_res.reason or auto_res.action == "HOLD"


def test_mtf_pullback_pro_strategy_registered_and_runs_backtest():
    from strategies.registry import get_strategy, list_strategies

    assert "mtf_pullback_pro" in list_strategies()
    candles = generate_oscillating_market(320)
    params = StrategyParameters.for_algo_mode("max_high", strategy_name="mtf_pullback_pro", timeframe="1h")
    strat = get_strategy("mtf_pullback_pro")
    df = add_all_indicators(pd.DataFrame([c.__dict__ for c in candles]))
    res = strat.evaluate(df, symbol="BTCUSD", params=params)
    assert res.action in ("BUY", "SELL", "HOLD")
    out = run_backtest(
        symbol="BTCUSD",
        candles=candles,
        params=params,
        initial_capital=1000.0,
        risk_per_trade_pct=1.0,
        contract_value=0.001,
    )
    assert out.strategy_name == "mtf_pullback_pro"
    assert out.full_metrics.total_trades == len(out.trades)


def test_compounding_scales_position_size_as_balance_grows():
    qty_50, _, _ = _compute_position_quantity(
        sizing_equity=50.0,
        risk_per_trade_pct=1.0,
        size_multiplier=1.0,
        sl_dist=0.03,
        entry_px=0.80,
        contract_value=1.0,
        fee_rate=0.0005,
        slippage_frac=0.0005,
        funding_frac=0.0001,
        util_pct=45.0,
        leverage=2.0,
        max_symbol_exposure_pct=25.0,
    )
    qty_100, _, _ = _compute_position_quantity(
        sizing_equity=100.0,
        risk_per_trade_pct=1.0,
        size_multiplier=1.0,
        sl_dist=0.03,
        entry_px=0.80,
        contract_value=1.0,
        fee_rate=0.0005,
        slippage_frac=0.0005,
        funding_frac=0.0001,
        util_pct=45.0,
        leverage=2.0,
        max_symbol_exposure_pct=25.0,
    )
    qty_1000, _, _ = _compute_position_quantity(
        sizing_equity=1000.0,
        risk_per_trade_pct=1.0,
        size_multiplier=1.0,
        sl_dist=0.03,
        entry_px=0.80,
        contract_value=1.0,
        fee_rate=0.0005,
        slippage_frac=0.0005,
        funding_frac=0.0001,
        util_pct=45.0,
        leverage=2.0,
        max_symbol_exposure_pct=25.0,
    )
    qty_1500, _, _ = _compute_position_quantity(
        sizing_equity=1500.0,
        risk_per_trade_pct=1.0,
        size_multiplier=1.0,
        sl_dist=0.03,
        entry_px=0.80,
        contract_value=1.0,
        fee_rate=0.0005,
        slippage_frac=0.0005,
        funding_frac=0.0001,
        util_pct=45.0,
        leverage=2.0,
        max_symbol_exposure_pct=25.0,
    )
    assert qty_50 >= 1
    assert qty_100 > qty_50
    assert qty_1500 > qty_1000


def test_portfolio_backtest_shared_wallet_compounding():
    base_candles = generate_oscillating_market(320)
    # Create a second symbol with shifted amplitude/timestamps aligned cleanly
    sym_b_candles = [
        CandleInput(
            timestamp=c.timestamp,
            open=c.open * 0.02,
            high=c.high * 0.02,
            low=c.low * 0.02,
            close=c.close * 0.02,
            volume=c.volume * 1.2,
            is_closed=True,
        )
        for c in base_candles
    ]
    params = StrategyParameters.for_algo_mode(
        "auto_select",
        strategy_name="adaptive_quant",
        timeframe="4h",
        require_primary_trend=False,
    )
    out_comp = run_portfolio_backtest(
        symbol_candles={"BTCUSD": base_candles, "XRPUSD": sym_b_candles},
        params=params,
        initial_capital=1000.0,
        risk_per_trade_pct=1.0,
        contract_values={"BTCUSD": 0.001, "XRPUSD": 1.0},
        leverage=2.0,
        auto_compound=True,
    )
    out_fixed = run_portfolio_backtest(
        symbol_candles={"BTCUSD": base_candles, "XRPUSD": sym_b_candles},
        params=params,
        initial_capital=1000.0,
        risk_per_trade_pct=1.0,
        contract_values={"BTCUSD": 0.001, "XRPUSD": 1.0},
        leverage=2.0,
        auto_compound=False,
    )
    assert out_comp.auto_compound is True
    assert out_fixed.auto_compound is False
    assert math.isclose(
        out_comp.final_equity,
        1000.0 + out_comp.full_metrics.net_pnl,
        rel_tol=1e-9,
        abs_tol=1e-9,
    )
    running_eq = 1000.0
    for tr in out_comp.trades:
        assert math.isclose(tr.equity_before, running_eq, rel_tol=1e-9, abs_tol=1e-9)
        running_eq += tr.net_pnl
        assert math.isclose(tr.equity_after, running_eq, rel_tol=1e-9, abs_tol=1e-9)
    assert sum(m.total_trades for m in out_comp.per_symbol_metrics.values()) == len(out_comp.trades)
