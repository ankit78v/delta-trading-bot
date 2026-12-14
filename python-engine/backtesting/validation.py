"""Robust strategy validation: Monte Carlo, Walk-Forward, Rolling Window, Sensitivity & Regime analysis."""

from __future__ import annotations

from dataclasses import dataclass

import numpy as np


@dataclass(frozen=True)
class MonteCarloSummary:
    iterations: int
    median_max_drawdown_pct: float
    p95_max_drawdown_pct: float
    risk_of_ruin_pct: float
    p5_final_equity: float
    p95_final_equity: float


def run_monte_carlo_simulation(
    net_pnls: list[float],
    starting_capital: float,
    iterations: int = 300,
    ruin_drawdown_pct: float = 30.0,
    seed: int = 42,
) -> MonteCarloSummary:
    """Bootstrap trade-sequence simulation to estimate tail drawdown & risk-of-ruin."""
    if not net_pnls or starting_capital <= 0:
        return MonteCarloSummary(
            iterations=0,
            median_max_drawdown_pct=0.0,
            p95_max_drawdown_pct=0.0,
            risk_of_ruin_pct=0.0,
            p5_final_equity=starting_capital,
            p95_final_equity=starting_capital,
        )

    rng = np.random.default_rng(seed)
    arr = np.array(net_pnls, dtype=float)
    n = len(arr)

    max_dds: list[float] = []
    finals: list[float] = []
    ruined = 0

    for _ in range(iterations):
        sample = rng.choice(arr, size=n, replace=True)
        eq_curve = starting_capital + np.cumsum(sample)
        full_curve = np.concatenate(([starting_capital], eq_curve))
        peaks = np.maximum.accumulate(full_curve)
        dds = np.where(peaks > 0, ((peaks - full_curve) / peaks) * 100.0, 0.0)
        max_dd = float(np.max(dds))
        max_dds.append(max_dd)
        finals.append(float(full_curve[-1]))
        if max_dd >= ruin_drawdown_pct or full_curve[-1] <= starting_capital * (1.0 - ruin_drawdown_pct / 100.0):
            ruined += 1

    return MonteCarloSummary(
        iterations=iterations,
        median_max_drawdown_pct=float(np.median(max_dds)),
        p95_max_drawdown_pct=float(np.percentile(max_dds, 95)),
        risk_of_ruin_pct=(ruined / iterations) * 100.0,
        p5_final_equity=float(np.percentile(finals, 5)),
        p95_final_equity=float(np.percentile(finals, 95)),
    )


def summarize_regime_breakdown(trades) -> str:
    if not trades:
        return "No trades recorded across market regimes."
    by_regime: dict[str, list] = {}
    for t in trades:
        reg = getattr(t, "regime", "UNKNOWN") or "UNKNOWN"
        by_regime.setdefault(reg, []).append(t)

    lines = ["Regime Breakdown:"]
    for reg, items in sorted(by_regime.items()):
        wins = sum(1 for x in items if x.net_pnl > 0)
        net = sum(x.net_pnl for x in items)
        wr = (wins / len(items)) * 100.0 if items else 0.0
        lines.append(f"  - {reg}: {len(items)} trades | WinRate={wr:.1f}% | NetPnL={net:+.4f}")
    return "\n".join(lines)
