"""Entry point for the Python Strategy & Backtesting Engine."""

from __future__ import annotations

import asyncio
import logging
import signal
import sys
from pathlib import Path

# Ensure `python-engine/` is on sys.path regardless of CWD
sys.path.insert(0, str(Path(__file__).resolve().parent))

from communication.grpc_server import serve  # noqa: E402
from config import PythonEngineConfig  # noqa: E402


def configure_logging(level_name: str) -> None:
    level = getattr(logging, level_name.upper(), logging.INFO)
    logging.basicConfig(
        level=level,
        format="%(asctime)s [%(levelname)s] %(name)s: %(message)s",
        stream=sys.stdout,
    )


async def main_async() -> None:
    cfg = PythonEngineConfig.from_env()
    configure_logging(cfg.log_level)

    stop_event = asyncio.Event()
    loop = asyncio.get_running_loop()

    for sig_name in ("SIGINT", "SIGTERM"):
        sig = getattr(signal, sig_name, None)
        if sig is not None:
            try:
                loop.add_signal_handler(sig, stop_event.set)
            except NotImplementedError:
                # Windows event loops may not support add_signal_handler for SIGTERM
                signal.signal(sig, lambda *_: stop_event.set())

    await serve(cfg.grpc_host, cfg.grpc_port, stop_event)


if __name__ == "__main__":
    try:
        asyncio.run(main_async())
    except KeyboardInterrupt:
        pass
