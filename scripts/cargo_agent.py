#!/usr/bin/env python3
"""
Run a Cargo command while holding a cross-platform process lock.

Usage:
  python scripts/cargo_agent.py check -p gollum
  python scripts/cargo_agent.py test -p gollum
  python scripts/cargo_agent.py build --workspace

This serializes only commands launched through this wrapper. It does not
coordinate with Zed/Rust Analyzer or ordinary `cargo` invocations.
"""
from __future__ import annotations

import os
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LOCK_DIR = ROOT / ".cargo"
LOCK_FILE = LOCK_DIR / "agent-cargo.lock"


def acquire_lock():
    LOCK_DIR.mkdir(parents=True, exist_ok=True)
    handle = open(LOCK_FILE, "a+b")
    if os.name == "nt":
        import msvcrt
        handle.seek(0, os.SEEK_END)
        if handle.tell() == 0:
            handle.write(b"\0")
            handle.flush()
        while True:
            try:
                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
                return handle
            except OSError:
                print("Waiting for another Agent Cargo command...", flush=True)
                time.sleep(1)
    else:
        import fcntl
        while True:
            try:
                fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                return handle
            except BlockingIOError:
                print("Waiting for another Agent Cargo command...", flush=True)
                time.sleep(1)


def release_lock(handle):
    try:
        if os.name == "nt":
            import msvcrt
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl
            fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
    finally:
        handle.close()


def main() -> int:
    if len(sys.argv) < 2:
        print(
            "Usage: python scripts/cargo_agent.py <cargo-subcommand> [args...]",
            file=sys.stderr,
        )
        return 2

    lock = acquire_lock()
    try:
        env = os.environ.copy()
        env.setdefault("CARGO_TERM_COLOR", "always")
        command = ["cargo", *sys.argv[1:]]
        print("+ " + " ".join(command), flush=True)
        return subprocess.call(command, cwd=ROOT, env=env)
    finally:
        release_lock(lock)


if __name__ == "__main__":
    raise SystemExit(main())
