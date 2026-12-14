# syntax=docker/dockerfile:1
FROM rust:1.85-bookworm AS rust-builder

WORKDIR /app
COPY Cargo.toml Cargo.lock* ./
COPY proto ./proto
COPY rust-engine ./rust-engine

RUN cargo build --release --bin delta-trading-bot

FROM python:3.12-slim-bookworm

WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    sqlite3 \
    bash \
    && rm -rf /var/lib/apt/lists/*

COPY pyproject.toml ./
COPY proto ./proto
COPY python-engine ./python-engine
COPY --from=rust-builder /app/target/release/delta-trading-bot /usr/local/bin/delta-trading-bot
COPY run.sh stop.sh .env.example ./

RUN pip install --no-cache-dir -e . && mkdir -p /app/data /app/logs

CMD ["bash", "-lc", "python3 python-engine/main.py & PY_PID=$!; sleep 2; delta-trading-bot; RC=$?; kill -TERM $PY_PID 2>/dev/null || true; wait $PY_PID 2>/dev/null || true; exit $RC"]
