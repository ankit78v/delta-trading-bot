"""Technical indicator calculations using vectorized NumPy and Pandas."""

from __future__ import annotations

import numpy as np
import pandas as pd


def compute_ema(series: pd.Series, span: int) -> pd.Series:
    return series.ewm(span=span, adjust=False, min_periods=min(span, len(series))).mean()


def compute_rsi(close: pd.Series, period: int = 14) -> pd.Series:
    """Wilder's smoothed RSI (14)."""
    delta = close.diff()
    gain = delta.clip(lower=0.0)
    loss = (-delta).clip(lower=0.0)
    avg_gain = gain.ewm(alpha=1.0 / period, adjust=False, min_periods=period).mean()
    avg_loss = loss.ewm(alpha=1.0 / period, adjust=False, min_periods=period).mean()
    rs = avg_gain / avg_loss.replace(0.0, np.nan)
    rsi = 100.0 - (100.0 / (1.0 + rs))
    rsi = rsi.where(~((avg_loss == 0.0) & (avg_gain > 0.0)), 100.0)
    rsi = rsi.where(~((avg_loss == 0.0) & (avg_gain == 0.0)), 50.0)
    return rsi


def compute_macd(
    close: pd.Series,
    fast: int = 12,
    slow: int = 26,
    signal: int = 9,
) -> tuple[pd.Series, pd.Series, pd.Series]:
    ema_fast = compute_ema(close, fast)
    ema_slow = compute_ema(close, slow)
    macd_line = ema_fast - ema_slow
    macd_signal = macd_line.ewm(span=signal, adjust=False, min_periods=signal).mean()
    macd_hist = macd_line - macd_signal
    return macd_line, macd_signal, macd_hist


def compute_atr(
    high: pd.Series,
    low: pd.Series,
    close: pd.Series,
    period: int = 14,
) -> pd.Series:
    prev_close = close.shift(1)
    tr = pd.concat(
        [
            high - low,
            (high - prev_close).abs(),
            (low - prev_close).abs(),
        ],
        axis=1,
    ).max(axis=1)
    return tr.ewm(alpha=1.0 / period, adjust=False, min_periods=period).mean()


def compute_adx(
    high: pd.Series,
    low: pd.Series,
    close: pd.Series,
    period: int = 14,
) -> tuple[pd.Series, pd.Series, pd.Series]:
    """Wilder's ADX (14), +DI, and -DI for trend-strength regime filtering."""
    up_move = high.diff()
    down_move = -low.diff()

    plus_dm = up_move.where((up_move > down_move) & (up_move > 0.0), 0.0)
    minus_dm = down_move.where((down_move > up_move) & (down_move > 0.0), 0.0)

    atr = compute_atr(high, low, close, period=period).replace(0.0, np.nan)
    plus_di = 100.0 * (
        plus_dm.ewm(alpha=1.0 / period, adjust=False, min_periods=period).mean() / atr
    )
    minus_di = 100.0 * (
        minus_dm.ewm(alpha=1.0 / period, adjust=False, min_periods=period).mean() / atr
    )

    di_sum = (plus_di + minus_di).replace(0.0, np.nan)
    dx = 100.0 * ((plus_di - minus_di).abs() / di_sum)
    adx = dx.ewm(alpha=1.0 / period, adjust=False, min_periods=period).mean()
    return adx.fillna(0.0), plus_di.fillna(0.0), minus_di.fillna(0.0)


def compute_bollinger_bands(
    close: pd.Series,
    period: int = 20,
    std_dev: float = 2.0,
) -> tuple[pd.Series, pd.Series, pd.Series, pd.Series, pd.Series]:
    """Bollinger Bands (upper, mid, lower, bandwidth, %B)."""
    mid = close.rolling(window=period, min_periods=period).mean()
    std = close.rolling(window=period, min_periods=period).std(ddof=0)
    upper = mid + std_dev * std
    lower = mid - std_dev * std
    band_range = (upper - lower).replace(0.0, np.nan)
    bandwidth = (upper - lower) / mid.replace(0.0, np.nan)
    pct_b = (close - lower) / band_range
    return upper, mid, lower, bandwidth.fillna(0.0), pct_b.fillna(0.5)


def compute_donchian_channel(
    high: pd.Series,
    low: pd.Series,
    period: int = 20,
) -> tuple[pd.Series, pd.Series, pd.Series]:
    """Donchian Channel (upper, mid, lower) shifted by 1 bar for non-lookahead breakout reference."""
    upper = high.rolling(window=period, min_periods=min(period, len(high))).max()
    lower = low.rolling(window=period, min_periods=min(period, len(low))).min()
    mid = (upper + lower) / 2.0
    return upper, mid, lower


def compute_supertrend(
    high: pd.Series,
    low: pd.Series,
    close: pd.Series,
    period: int = 10,
    multiplier: float = 3.0,
) -> tuple[pd.Series, pd.Series]:
    """Computes Supertrend value and direction (+1 bullish, -1 bearish)."""
    atr = compute_atr(high, low, close, period=period)
    hl2 = (high + low) / 2.0
    basic_upper = (hl2 + multiplier * atr).to_numpy(dtype=float)
    basic_lower = (hl2 - multiplier * atr).to_numpy(dtype=float)
    close_arr = close.to_numpy(dtype=float)

    n = len(close_arr)
    final_upper = np.copy(basic_upper)
    final_lower = np.copy(basic_lower)
    supertrend = np.full(n, np.nan, dtype=float)
    direction = np.ones(n, dtype=int)

    for i in range(1, n):
        if np.isnan(basic_upper[i]) or np.isnan(basic_lower[i]):
            continue
        if np.isnan(final_upper[i - 1]):
            final_upper[i] = basic_upper[i]
            final_lower[i] = basic_lower[i]
            direction[i] = 1 if close_arr[i] >= final_upper[i] else -1
            supertrend[i] = final_lower[i] if direction[i] == 1 else final_upper[i]
            continue

        if basic_upper[i] < final_upper[i - 1] or close_arr[i - 1] > final_upper[i - 1]:
            final_upper[i] = basic_upper[i]
        else:
            final_upper[i] = final_upper[i - 1]

        if basic_lower[i] > final_lower[i - 1] or close_arr[i - 1] < final_lower[i - 1]:
            final_lower[i] = basic_lower[i]
        else:
            final_lower[i] = final_lower[i - 1]

        prev_dir = direction[i - 1]
        if prev_dir == 1:
            if close_arr[i] < final_lower[i]:
                direction[i] = -1
                supertrend[i] = final_upper[i]
            else:
                direction[i] = 1
                supertrend[i] = final_lower[i]
        else:
            if close_arr[i] > final_upper[i]:
                direction[i] = 1
                supertrend[i] = final_lower[i]
            else:
                direction[i] = -1
                supertrend[i] = final_upper[i]

    return pd.Series(supertrend, index=close.index), pd.Series(direction, index=close.index)


def compute_vwap(
    timestamps: pd.Series,
    high: pd.Series,
    low: pd.Series,
    close: pd.Series,
    volume: pd.Series,
) -> pd.Series:
    """Computes UTC-session anchored VWAP."""
    typical_price = (high + low + close) / 3.0
    tp_vol = typical_price * volume.clip(lower=0.0)
    dates = pd.to_datetime(timestamps, unit="s", utc=True).dt.date
    cum_tp_vol = tp_vol.groupby(dates).cumsum()
    cum_vol = volume.clip(lower=0.0).groupby(dates).cumsum()
    vwap = cum_tp_vol / cum_vol.replace(0.0, np.nan)
    return vwap.fillna(close)


def add_all_indicators(df: pd.DataFrame) -> pd.DataFrame:
    """Enriches an OHLCV DataFrame with EMA 9/21/50/200, Donchian, ADX, Bollinger, ATR, Supertrend, VWAP."""
    out = df.copy()
    out["ema_9"] = compute_ema(out["close"], 9)
    out["ema_21"] = compute_ema(out["close"], 21)
    out["ema_50"] = compute_ema(out["close"], 50)
    out["ema_200"] = compute_ema(out["close"], 200)
    out["ema_21_slope"] = out["ema_21"].diff(3)
    out["rsi_14"] = compute_rsi(out["close"], 14)

    macd_line, macd_signal, macd_hist = compute_macd(out["close"], 12, 26, 9)
    out["macd_line"] = macd_line
    out["macd_signal"] = macd_signal
    out["macd_histogram"] = macd_hist

    out["atr_14"] = compute_atr(out["high"], out["low"], out["close"], 14)
    out["atr_pct"] = (out["atr_14"] / out["close"].replace(0.0, np.nan)).fillna(0.0)
    out["atr_pct_sma_50"] = out["atr_pct"].rolling(window=50, min_periods=10).mean().fillna(out["atr_pct"])

    adx_14, plus_di, minus_di = compute_adx(out["high"], out["low"], out["close"], 14)
    out["adx_14"] = adx_14
    out["plus_di"] = plus_di
    out["minus_di"] = minus_di

    bb_upper, bb_mid, bb_lower, bb_bw, bb_pct_b = compute_bollinger_bands(
        out["close"], 20, 2.0
    )
    out["bb_upper"] = bb_upper
    out["bb_mid"] = bb_mid
    out["bb_lower"] = bb_lower
    out["bb_bandwidth"] = bb_bw
    out["bb_bw_sma_20"] = bb_bw.rolling(window=20, min_periods=5).mean().fillna(bb_bw)
    out["bb_pct_b"] = bb_pct_b

    # Multiple lookback Donchian Channels (20-bar tactical, 55-bar structural)
    dc_u20, dc_m20, dc_l20 = compute_donchian_channel(out["high"], out["low"], 20)
    out["dc_upper_20"] = dc_u20
    out["dc_mid_20"] = dc_m20
    out["dc_lower_20"] = dc_l20
    out["dc_prev_upper_20"] = dc_u20.shift(1)
    out["dc_prev_lower_20"] = dc_l20.shift(1)

    dc_u55, dc_m55, dc_l55 = compute_donchian_channel(out["high"], out["low"], 55)
    out["dc_upper_55"] = dc_u55
    out["dc_mid_55"] = dc_m55
    out["dc_lower_55"] = dc_l55

    st_val, st_dir = compute_supertrend(out["high"], out["low"], out["close"], 10, 3.0)
    out["supertrend"] = st_val
    out["supertrend_direction"] = st_dir

    out["vwap"] = compute_vwap(
        out["timestamp"], out["high"], out["low"], out["close"], out["volume"]
    )
    out["volume_sma_20"] = out["volume"].rolling(window=20, min_periods=5).mean()
    out["volume_ratio"] = (
        out["volume"] / out["volume_sma_20"].replace(0.0, np.nan)
    ).fillna(1.0)

    candle_range = (out["high"] - out["low"]).replace(0.0, np.nan)
    out["body_ratio"] = ((out["close"] - out["open"]).abs() / candle_range).fillna(0.0)
    return out
