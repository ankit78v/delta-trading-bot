CREATE TABLE IF NOT EXISTS portfolio_risk_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    peak_equity REAL NOT NULL DEFAULT 0.0,
    last_loss_epoch INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

INSERT OR IGNORE INTO portfolio_risk_state (id, peak_equity, last_loss_epoch, updated_at)
VALUES (1, 0.0, 0, '1970-01-01T00:00:00Z');
