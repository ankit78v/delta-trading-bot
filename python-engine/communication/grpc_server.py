"""Async gRPC server implementing StrategyService."""

from __future__ import annotations

import logging
import time

import grpc

from backtesting.engine import PerformanceMetrics, run_backtest
from communication.proto_gen import ensure_proto_compiled

ensure_proto_compiled()

from communication import trading_engine_pb2 as pb  # noqa: E402
from communication import trading_engine_pb2_grpc as pb_grpc  # noqa: E402
from signal_engine.service import CandleInput, SignalEngineService  # noqa: E402
from strategies.base import AlgoMode, StrategyParameters  # noqa: E402
from strategies.registry import list_strategies  # noqa: E402

logger = logging.getLogger("python_engine.grpc")


def _proto_to_algo_mode(mode_enum: int) -> AlgoMode:
    return {
        pb.ALGO_MODE_LOW: "low",
        pb.ALGO_MODE_MEDIUM: "medium",
        pb.ALGO_MODE_HIGH: "high",
        pb.ALGO_MODE_MAX_HIGH: "max_high",
        pb.ALGO_MODE_ULTRA_HIGH: "ultra_high",
        pb.ALGO_MODE_AUTO_SELECT: "auto_select",
    }.get(mode_enum, "medium")


def _algo_mode_to_proto(mode: AlgoMode) -> int:
    return {
        "low": pb.ALGO_MODE_LOW,
        "medium": pb.ALGO_MODE_MEDIUM,
        "high": pb.ALGO_MODE_HIGH,
        "max_high": pb.ALGO_MODE_MAX_HIGH,
        "ultra_high": pb.ALGO_MODE_ULTRA_HIGH,
        "auto_select": pb.ALGO_MODE_AUTO_SELECT,
    }.get(mode, pb.ALGO_MODE_MEDIUM)


def _regime_to_proto(regime: str) -> int:
    return {
        "TRENDING_UP": pb.MARKET_REGIME_TRENDING_UP,
        "TRENDING_DOWN": pb.MARKET_REGIME_TRENDING_DOWN,
        "RANGING": pb.MARKET_REGIME_RANGING,
        "VOLATILITY_BREAKOUT": pb.MARKET_REGIME_VOLATILITY_BREAKOUT,
        "HIGH_VOLATILITY": pb.MARKET_REGIME_HIGH_VOLATILITY,
        "LOW_LIQUIDITY": pb.MARKET_REGIME_LOW_LIQUIDITY,
        "UNCERTAIN": pb.MARKET_REGIME_UNCERTAIN,
    }.get(regime, pb.MARKET_REGIME_UNCERTAIN)


def _parse_strategy_params(cfg: pb.StrategyConfig | None) -> StrategyParameters:
    if cfg is None:
        return StrategyParameters.for_algo_mode("medium")

    algo_mode = _proto_to_algo_mode(cfg.algo_mode)
    return StrategyParameters.for_algo_mode(
        algo_mode,
        strategy_name=cfg.strategy_name or "adaptive_quant",
        timeframe=cfg.timeframe or None,
        use_closed_candles_only=cfg.use_closed_candles_only,
        min_confirmations=cfg.min_confirmations if cfg.min_confirmations > 0 else None,
        min_adx=cfg.min_adx if cfg.min_adx > 0 else None,
        cooldown_candles=cfg.cooldown_candles if cfg.algo_mode != pb.ALGO_MODE_UNSPECIFIED else None,
        require_primary_trend=cfg.require_primary_trend if cfg.algo_mode != pb.ALGO_MODE_UNSPECIFIED else None,
        rsi_buy_min=cfg.rsi_buy_min if cfg.rsi_buy_min > 0 else None,
        rsi_buy_max=cfg.rsi_buy_max if cfg.rsi_buy_max > 0 else None,
        rsi_sell_min=cfg.rsi_sell_min if cfg.rsi_sell_min > 0 else None,
        rsi_sell_max=cfg.rsi_sell_max if cfg.rsi_sell_max > 0 else None,
        min_volume_ratio=cfg.min_volume_ratio if cfg.min_volume_ratio > 0 else None,
        atr_sl_multiplier=cfg.atr_sl_multiplier if cfg.atr_sl_multiplier > 0 else None,
        atr_tp_multiplier=cfg.atr_tp_multiplier if cfg.atr_tp_multiplier > 0 else None,
        min_risk_reward=cfg.min_risk_reward if cfg.min_risk_reward > 0 else None,
        fee_rate=cfg.fee_rate if cfg.fee_rate > 0 else 0.0005,
        slippage_bps=cfg.slippage_bps if cfg.slippage_bps >= 0 else 5.0,
        funding_rate_bps=cfg.funding_rate_bps if cfg.funding_rate_bps >= 0 else 1.0,
        enable_ai_assist=cfg.enable_ai_assist,
    )


def _extract_mtf_map(series_list) -> dict[str, list[CandleInput]]:
    out: dict[str, list[CandleInput]] = {}
    for s in series_list:
        if s.timeframe and s.candles:
            out[s.timeframe] = [
                CandleInput(
                    timestamp=c.timestamp,
                    open=c.open,
                    high=c.high,
                    low=c.low,
                    close=c.close,
                    volume=c.volume,
                    is_closed=c.is_closed,
                )
                for c in s.candles
            ]
    return out


def _to_proto_metrics(m: PerformanceMetrics) -> pb.BacktestMetrics:
    return pb.BacktestMetrics(
        total_trades=m.total_trades,
        winning_trades=m.winning_trades,
        losing_trades=m.losing_trades,
        win_rate_pct=m.win_rate_pct,
        net_pnl=m.net_pnl,
        gross_profit=m.gross_profit,
        gross_loss=m.gross_loss,
        max_drawdown_abs=m.max_drawdown_abs,
        max_drawdown_pct=m.max_drawdown_pct,
        profit_factor=m.profit_factor,
        average_profit=m.average_profit,
        average_loss=m.average_loss,
        sharpe_ratio=m.sharpe_ratio,
        total_fees=m.total_fees,
        total_slippage=m.total_slippage,
        long_trades=m.long_trades,
        long_wins=m.long_wins,
        long_net_pnl=m.long_net_pnl,
        short_trades=m.short_trades,
        short_wins=m.short_wins,
        short_net_pnl=m.short_net_pnl,
        final_equity=m.final_equity,
        sortino_ratio=m.sortino_ratio,
        avg_r_multiple=m.avg_r_multiple,
        risk_of_ruin_pct=m.risk_of_ruin_pct,
    )


class StrategyServicer(pb_grpc.StrategyServiceServicer):
    def __init__(self) -> None:
        self.signal_service = SignalEngineService()

    async def HealthCheck(
        self, request: pb.HealthRequest, context: grpc.aio.ServicerContext
    ) -> pb.HealthResponse:
        return pb.HealthResponse(
            healthy=True,
            service_name="delta-python-strategy-engine",
            version="0.3.0",
            available_strategies=list_strategies(),
            server_timestamp=int(time.time()),
        )

    async def AnalyzeMarket(
        self, request: pb.AnalyzeMarketRequest, context: grpc.aio.ServicerContext
    ) -> pb.SignalResponse:
        try:
            candles = [
                CandleInput(
                    timestamp=c.timestamp,
                    open=c.open,
                    high=c.high,
                    low=c.low,
                    close=c.close,
                    volume=c.volume,
                    is_closed=c.is_closed,
                )
                for c in request.candles
            ]
            mtf_map = _extract_mtf_map(request.mtf_series)
            params = _parse_strategy_params(request.config)
            pos = request.position
            has_pos = pos.has_open_position if pos else False
            open_side = pos.side if pos else ""

            sig_id, eval_res, dup = self.signal_service.evaluate_candles(
                symbol=request.symbol,
                candles=candles,
                params=params,
                has_open_position=has_pos,
                open_side=open_side,
                tick_size=request.tick_size if request.tick_size > 0 else 0.01,
                mtf_candles=mtf_map if mtf_map else None,
            )

            action_enum = {
                "HOLD": pb.SIGNAL_ACTION_HOLD,
                "BUY": pb.SIGNAL_ACTION_BUY,
                "SELL": pb.SIGNAL_ACTION_SELL,
            }.get(eval_res.action, pb.SIGNAL_ACTION_HOLD)

            ind = eval_res.indicators
            return pb.SignalResponse(
                signal_id=sig_id,
                symbol=eval_res.symbol,
                timeframe=eval_res.timeframe,
                candle_timestamp=eval_res.candle_timestamp,
                action=action_enum,
                confidence=eval_res.confidence,
                entry_price=eval_res.entry_price,
                stop_loss_price=eval_res.stop_loss_price,
                take_profit_price=eval_res.take_profit_price,
                risk_reward_ratio=eval_res.risk_reward_ratio,
                confirmations_met=eval_res.confirmations_met,
                confirmations_total=eval_res.confirmations_total,
                reason=eval_res.reason,
                indicators=pb.IndicatorSnapshot(
                    ema_9=ind.ema_9,
                    ema_21=ind.ema_21,
                    ema_50=ind.ema_50,
                    rsi_14=ind.rsi_14,
                    macd_line=ind.macd_line,
                    macd_signal=ind.macd_signal,
                    macd_histogram=ind.macd_histogram,
                    atr_14=ind.atr_14,
                    supertrend=ind.supertrend,
                    supertrend_direction=ind.supertrend_direction,
                    vwap=ind.vwap,
                    volume_sma_20=ind.volume_sma_20,
                    volume_ratio=ind.volume_ratio,
                    adx_14=ind.adx_14,
                    bb_upper=ind.bb_upper,
                    bb_lower=ind.bb_lower,
                    bb_pct_b=ind.bb_pct_b,
                    ema_200=ind.ema_200,
                    donchian_upper=ind.donchian_upper,
                    donchian_lower=ind.donchian_lower,
                ),
                duplicate_suppressed=dup,
                algo_mode=_algo_mode_to_proto(eval_res.algo_mode),
                regime=_regime_to_proto(eval_res.regime),
                selected_strategy=eval_res.selected_strategy,
                position_size_multiplier=eval_res.position_size_multiplier,
                ai_confidence=eval_res.ai_confidence,
                ai_baseline_note=eval_res.ai_baseline_note,
                net_risk_reward_ratio=eval_res.net_risk_reward_ratio,
            )
        except ValueError as exc:
            await context.abort(grpc.StatusCode.INVALID_ARGUMENT, str(exc))
            raise
        except Exception as exc:
            logger.exception("AnalyzeMarket failed")
            await context.abort(grpc.StatusCode.INTERNAL, str(exc))
            raise

    async def RunBacktest(
        self, request: pb.BacktestRequest, context: grpc.aio.ServicerContext
    ) -> pb.BacktestResponse:
        try:
            candles = [
                CandleInput(
                    timestamp=c.timestamp,
                    open=c.open,
                    high=c.high,
                    low=c.low,
                    close=c.close,
                    volume=c.volume,
                    is_closed=True,
                )
                for c in request.candles
            ]
            mtf_map = _extract_mtf_map(request.mtf_series)
            params = _parse_strategy_params(request.config)
            output = run_backtest(
                symbol=request.symbol,
                candles=candles,
                params=params,
                initial_capital=request.initial_capital or 1000.0,
                risk_per_trade_pct=request.risk_per_trade_pct or 0.5,
                fee_rate=request.fee_rate or 0.0005,
                slippage_bps=request.slippage_bps or 5.0,
                train_ratio=request.train_ratio or 0.7,
                enable_trailing_stop=request.enable_trailing_stop,
                enable_break_even=request.enable_break_even,
                contract_value=request.contract_value or 0.001,
                max_capital_utilization_pct=(
                    request.max_capital_utilization_pct
                    if request.max_capital_utilization_pct > 0
                    else None
                ),
                mtf_candles=mtf_map if mtf_map else None,
                funding_rate_bps=request.funding_rate_bps if request.funding_rate_bps >= 0 else 1.0,
            )

            return pb.BacktestResponse(
                symbol=output.symbol,
                timeframe=output.timeframe,
                strategy_name=output.strategy_name,
                full_metrics=_to_proto_metrics(output.full_metrics),
                train_metrics=_to_proto_metrics(output.train_metrics),
                test_metrics=_to_proto_metrics(output.test_metrics),
                trades=[
                    pb.BacktestTrade(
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
                    for t in output.trades
                ],
                summary_report=output.summary_report,
                algo_mode=_algo_mode_to_proto(output.algo_mode),
                validation_report=output.validation_report,
            )
        except ValueError as exc:
            await context.abort(grpc.StatusCode.INVALID_ARGUMENT, str(exc))
            raise
        except Exception as exc:
            logger.exception("RunBacktest failed")
            await context.abort(grpc.StatusCode.INTERNAL, str(exc))
            raise


async def serve(host: str, port: int, stop_event) -> None:
    server = grpc.aio.server(
        options=[
            ("grpc.max_send_message_length", 32 * 1024 * 1024),
            ("grpc.max_receive_message_length", 32 * 1024 * 1024),
        ]
    )
    pb_grpc.add_StrategyServiceServicer_to_server(StrategyServicer(), server)
    bind_addr = f"{host}:{port}"
    server.add_insecure_port(bind_addr)
    await server.start()
    logger.info("Python Strategy Engine gRPC server listening on %s", bind_addr)

    await stop_event.wait()
    logger.info("Stopping Python Strategy Engine gRPC server gracefully...")
    await server.stop(grace=5)
