"""Automatic protobuf compilation helper for Python gRPC stubs."""

from __future__ import annotations

from pathlib import Path
from grpc_tools import protoc


def ensure_proto_compiled() -> None:
    comm_dir = Path(__file__).resolve().parent
    root_dir = comm_dir.parent.parent
    proto_dir = root_dir / "proto"
    proto_file = proto_dir / "trading_engine.proto"

    pb2_path = comm_dir / "trading_engine_pb2.py"
    grpc_path = comm_dir / "trading_engine_pb2_grpc.py"

    needs_build = (
        not pb2_path.exists()
        or not grpc_path.exists()
        or proto_file.stat().st_mtime > grpc_path.stat().st_mtime
    )
    if not needs_build:
        return

    args = [
        "grpc_tools.protoc",
        f"-I{proto_dir}",
        f"--python_out={comm_dir}",
        f"--grpc_python_out={comm_dir}",
        str(proto_file),
    ]
    rc = protoc.main(args)
    if rc != 0:
        raise RuntimeError(f"grpc_tools.protoc failed with exit code {rc}")

    # Ensure package-qualified import inside generated *_pb2_grpc.py
    content = grpc_path.read_text(encoding="utf-8")
    old_import = "import trading_engine_pb2 as trading__engine__pb2"
    new_import = "from communication import trading_engine_pb2 as trading__engine__pb2"
    if old_import in content and new_import not in content:
        content = content.replace(old_import, new_import)
        grpc_path.write_text(content, encoding="utf-8")
