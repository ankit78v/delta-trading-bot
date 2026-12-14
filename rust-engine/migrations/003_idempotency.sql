CREATE TABLE IF NOT EXISTS signal_idempotency (
    idempotency_key TEXT PRIMARY KEY,
    symbol TEXT NOT NULL,
    timeframe TEXT NOT NULL,
    candle_timestamp INTEGER NOT NULL,
    side TEXT NOT NULL,
    created_at TEXT NOT NULL
);
