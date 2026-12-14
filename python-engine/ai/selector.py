"""AI-Assisted Strategy Selection & Confidence Estimator (Bounded, Interpretable, Fallback-Safe)."""

from __future__ import annotations

import math
from dataclasses import dataclass

from regime.detector import RegimeAssessment


@dataclass(frozen=True)
class AIAssessment:
    ai_confidence: float
    baseline_confidence: float
    recommended_strategy: str
    position_scale_hint: float  # Strictly <= 1.0 (AI may only suggest scaling DOWN, never UP)
    baseline_note: str
    used_fallback: bool


class AIAssistedSelector:
    """
    Interpretable feature-weighted logistic model that estimates signal confidence
    and compares against the deterministic non-AI baseline.
    Never predicts raw prices, never overrides risk/leverage/SL, and falls back deterministically.
    """

    def assess(
        self,
        enabled: bool,
        regime: RegimeAssessment,
        adx: float,
        volume_ratio: float,
        mtf_aligned: bool,
        baseline_confidence: float,
        deterministic_strategy: str,
    ) -> AIAssessment:
        if not enabled:
            return AIAssessment(
                ai_confidence=baseline_confidence,
                baseline_confidence=baseline_confidence,
                recommended_strategy=deterministic_strategy,
                position_scale_hint=1.0,
                baseline_note="ai_disabled: using deterministic baseline",
                used_fallback=True,
            )

        try:
            # Standardized interpretable features
            adx_feat = max(0.0, min(1.5, (adx - 14.0) / 20.0))
            vol_feat = max(-0.5, min(1.5, (volume_ratio - 0.8) / 1.0))
            mtf_feat = 1.0 if mtf_aligned else -0.6
            regime_feat = regime.confidence if regime.regime not in ("UNCERTAIN", "LOW_LIQUIDITY") else -1.0
            vol_penalty = max(0.0, regime.volatility_ratio - 1.5)

            logit = (
                -0.35
                + 1.15 * regime_feat
                + 0.85 * adx_feat
                + 0.55 * vol_feat
                + 0.90 * mtf_feat
                - 0.80 * vol_penalty
            )
            ai_conf = 1.0 / (1.0 + math.exp(-logit))
            ai_conf = max(0.05, min(0.98, ai_conf))

            if math.isnan(ai_conf) or math.isinf(ai_conf):
                raise ValueError("invalid model output")

            # AI may only suggest conservative down-scaling in elevated volatility
            scale_hint = 1.0
            if regime.regime == "HIGH_VOLATILITY":
                scale_hint = 0.5
            elif ai_conf < 0.45:
                scale_hint = 0.75

            delta = ai_conf - baseline_confidence
            note = (
                f"ai_conf={ai_conf:.2f} vs baseline={baseline_confidence:.2f} "
                f"(delta={delta:+.2f}, mtf_aligned={mtf_aligned}, regime={regime.regime})"
            )
            return AIAssessment(
                ai_confidence=ai_conf,
                baseline_confidence=baseline_confidence,
                recommended_strategy=deterministic_strategy,
                position_scale_hint=scale_hint,
                baseline_note=note,
                used_fallback=False,
            )
        except Exception:
            return AIAssessment(
                ai_confidence=baseline_confidence,
                baseline_confidence=baseline_confidence,
                recommended_strategy=deterministic_strategy,
                position_scale_hint=1.0,
                baseline_note="ai_fallback: invalid inference, reverted to deterministic baseline",
                used_fallback=True,
            )
