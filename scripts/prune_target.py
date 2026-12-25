#!/usr/bin/env python3
"""
Remove stale Cargo build artifact directories from a profile target directory.

This script implements the safe cleanup procedure for Cargo's build directory
layout (`target/<profile>/build/<package>/<hash>`):

1. Run `cargo check/build --workspace --all-targets` and
   `cargo test --workspace --no-run` with `--message-format=json` to collect
   every active build unit (fresh or rebuilt).
2. Resolve all reported artifact paths to `build/<package>/<hash>` ancestors
   using absolute paths.
3. Keep directories containing files hardlinked to non-build outputs such as
   `target/<profile>/gollum`.
4. Report unreferenced non-empty hash directories and remove them only when
   `--delete` is passed.

Empty hash placeholders (for example the empty `out/` directories recreated by
`cargo test --workspace --no-run` for workspace crates) are ignored because
they hold no files. Dry run is the default. Incremental caches,
`target/<profile>/<binary>`, and Cargo's lock metadata are never touched. The
script refuses legacy target layouts (`target/<profile>/deps`) instead of
guessing.

Usage:
  python3 scripts/prune_target.py
  python3 scripts/prune_target.py --delete
  python3 scripts/prune_target.py --delete -- --config 'source.ustc.registry=...'
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT_DIR = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(SCRIPT_DIR))

from cargo_agent import acquire_lock, release_lock  # noqa: E402

CARGO_COMMANDS = (
    ("check", "--workspace", "--all-targets"),
    ("build", "--workspace", "--all-targets"),
    ("test", "--workspace", "--no-run"),
)


def split_cargo_args(argv: list[str]) -> tuple[list[str], list[str]]:
    if "--" in argv:
        index = argv.index("--")
        return argv[:index], argv[index + 1 :]
    return argv, []


def default_target_dir() -> Path:
    value = os.environ.get("CARGO_TARGET_DIR")
    if not value:
        return ROOT / "target"
    path = Path(value).expanduser()
    if not path.is_absolute():
        path = ROOT / path
    return path


def to_hash_dir(raw: str, build_root: Path) -> Path | None:
    try:
        path = Path(raw).resolve()
    except OSError:
        return None
    try:
        relative = path.relative_to(build_root)
    except ValueError:
        return None
    if len(relative.parts) < 2:
        return None
    return build_root / relative.parts[0] / relative.parts[1]


def collect_active_hash_dirs(
    build_root: Path, cargo_args: list[str]
) -> set[Path]:
    active: set[Path] = set()
    for subcommand, *args in CARGO_COMMANDS:
        command = [
            "cargo",
            subcommand,
            *args,
            "--message-format=json",
            *cargo_args,
        ]
        print("+ " + " ".join(command), flush=True)
        process = subprocess.Popen(
            command,
            cwd=ROOT,
            stdout=subprocess.PIPE,
            stderr=None,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        assert process.stdout is not None
        for line in process.stdout:
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            reason = message.get("reason")
            paths: list[str] = []
            if reason == "compiler-artifact":
                paths.extend(message.get("filenames") or [])
                if message.get("executable"):
                    paths.append(message["executable"])
            elif reason == "build-script-executed":
                if message.get("out_dir"):
                    paths.append(message["out_dir"])
            for raw in paths:
                hash_dir = to_hash_dir(raw, build_root)
                if hash_dir is not None:
                    active.add(hash_dir)
        returncode = process.wait()
        if returncode != 0:
            raise SystemExit(
                f"cargo {' '.join((subcommand, *args))} failed with exit code "
                f"{returncode}; no directories were removed"
            )
    return active


def protected_inodes(profile_dir: Path) -> set[tuple[int, int]]:
    """Inodes reachable from outputs outside `build/` (e.g. debug/gollum)."""
    candidates: list[Path] = []
    if not profile_dir.is_dir():
        return set()
    for entry in profile_dir.iterdir():
        if entry.is_file():
            candidates.append(entry)
        elif entry.name == "examples" and entry.is_dir():
            candidates.extend(
                path for path in entry.rglob("*") if path.is_file()
            )
    inodes: set[tuple[int, int]] = set()
    for path in candidates:
        try:
            stat = path.stat()
        except OSError:
            continue
        inodes.add((stat.st_dev, stat.st_ino))
    return inodes


def contains_protected_inode(
    directory: Path, inodes: set[tuple[int, int]]
) -> bool:
    if not inodes:
        return False
    for path in directory.rglob("*"):
        try:
            if not path.is_file():
                continue
            stat = path.stat()
        except OSError:
            continue
        if (stat.st_dev, stat.st_ino) in inodes:
            return True
    return False


def contains_files(directory: Path) -> bool:
    for path in directory.rglob("*"):
        try:
            if path.is_file():
                return True
        except OSError:
            continue
    return False


def directory_size(directory: Path) -> int:
    total = 0
    for path in directory.rglob("*"):
        try:
            if path.is_file():
                total += path.stat().st_size
        except OSError:
            continue
    return total


def format_size(num_bytes: int) -> str:
    return f"{num_bytes / (1024 * 1024):.1f} MiB"


def main(argv: list[str]) -> int:
    script_args, cargo_args = split_cargo_args(argv)
    parser = argparse.ArgumentParser(
        description=(
            "Remove unreferenced Cargo build hash directories. "
            "Dry run unless --delete is passed."
        ),
        epilog=(
            "Arguments after `--` are forwarded to every cargo invocation "
            "(for example --config overrides)."
        ),
    )
    parser.add_argument(
        "--delete",
        action="store_true",
        help="actually delete stale directories (default: dry run)",
    )
    parser.add_argument(
        "--target-dir",
        type=Path,
        default=default_target_dir(),
        help="Cargo target directory (default: $CARGO_TARGET_DIR or ./target)",
    )
    parser.add_argument(
        "--profile-dir",
        default="debug",
        help="profile output directory under target (default: debug)",
    )
    args = parser.parse_args(script_args)

    target_dir = args.target_dir.expanduser().resolve()
    profile_dir = (target_dir / args.profile_dir).resolve()
    build_root = (profile_dir / "build").resolve()

    if (profile_dir / "deps").is_dir():
        print(
            "Refusing to run: legacy Cargo target layout detected "
            f"({profile_dir / 'deps'}). This script supports the "
            "build/<package>/<hash> layout.",
            file=sys.stderr,
        )
        return 2
    if not build_root.is_dir():
        print(f"No build directory found at {build_root}; nothing to clean.")
        return 0

    lock = acquire_lock()
    try:
        try:
            active = collect_active_hash_dirs(build_root, cargo_args)
        except SystemExit as error:
            print(error, file=sys.stderr)
            return 1

        present = sorted(
            directory.resolve()
            for directory in build_root.glob("*/*")
            if directory.is_dir()
        )
        protected = protected_inodes(profile_dir)

        stale_candidates: list[Path] = []
        kept_by_link: list[Path] = []
        for directory in present:
            if directory in active:
                continue
            if contains_protected_inode(directory, protected):
                kept_by_link.append(directory)
                continue
            stale_candidates.append(directory)

        stale = [
            directory
            for directory in stale_candidates
            if contains_files(directory)
        ]
        ignored_empty = len(stale_candidates) - len(stale)
        stale_sizes = {directory: directory_size(directory) for directory in stale}
        stale.sort(key=lambda directory: stale_sizes[directory], reverse=True)
        stale_bytes = sum(stale_sizes.values())

        print(f"Target dir: {target_dir}")
        print(f"Profile dir: {profile_dir}")
        print(f"Active build hash dirs: {len(active)}")
        print(f"Present build hash dirs: {len(present)}")
        print(f"Kept by hardlink protection: {len(kept_by_link)}")
        print(f"Ignored empty placeholder dirs: {ignored_empty}")
        print(
            f"Stale build hash dirs: {len(stale)} "
            f"({format_size(stale_bytes)})"
        )
        if not stale:
            print("Nothing to clean.")
            return 0
        for directory in stale:
            try:
                display = directory.relative_to(target_dir)
            except ValueError:
                display = directory
            print(f"  {format_size(stale_sizes[directory]):>12}  {display}")

        if not args.delete:
            print(
                "Dry run: nothing deleted. Re-run with --delete to remove "
                f"{len(stale)} stale directories."
            )
            return 0

        failures = 0
        for directory in stale:
            try:
                shutil.rmtree(directory)
                try:
                    directory.parent.rmdir()
                except OSError:
                    pass
            except OSError as error:
                failures += 1
                print(
                    f"Failed to remove {directory}: {error}",
                    file=sys.stderr,
                )
        if failures:
            print(f"{failures} directories could not be removed.", file=sys.stderr)
            return 1
        print(
            f"Removed {len(stale)} stale directories "
            f"({format_size(stale_bytes)})."
        )
        return 0
    finally:
        release_lock(lock)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
