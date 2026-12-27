#!/usr/bin/env python3
"""Regenerate THIRD_PARTY_LICENSES.md from direct workspace dependencies.

Only external crates declared in the workspace members' `[dependencies]` and
`[dev-dependencies]` (including target-specific dependency tables) are listed;
transitive dependencies are intentionally omitted. License metadata comes from
`cargo metadata`.
"""

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "THIRD_PARTY_LICENSES.md"

HEADER = """\
# Third-Party Licenses

gollum includes the following direct third-party Rust dependencies declared in the workspace manifests (`dependencies` and `dev-dependencies`). Each entry lists the resolved crate version, the license expression reported by its package metadata, authors, and repository URL when available.

This list intentionally covers only direct dependencies, not the full transitive dependency graph. Full license texts are available in the corresponding crate packages and upstream repositories.

Regenerate this file with `python3 scripts/generate_third_party_licenses.py` after changing direct dependencies.
"""


def load_metadata(extra_args):
    base = ["cargo", "metadata", "--format-version", "1", "--locked"]
    for offline_args in (["--offline"], []):
        command = base + offline_args + extra_args
        completed = subprocess.run(
            command,
            cwd=ROOT,
            capture_output=True,
            text=True,
        )
        if completed.returncode == 0:
            return json.loads(completed.stdout)
        last_error = completed.stderr
    sys.stderr.write(last_error)
    raise SystemExit(1)


def collect_direct_dependencies(metadata):
    workspace_members = set(metadata.get("workspace_members", []))
    packages = {package["id"]: package for package in metadata["packages"]}
    workspace_names = {
        packages[member_id]["name"]
        for member_id in workspace_members
        if member_id in packages
    }

    declared_external = set()
    for member_id in workspace_members:
        member = packages.get(member_id)
        if member is None:
            continue
        for dependency in member.get("dependencies", []):
            if dependency.get("kind") not in (None, "dev"):
                continue
            if dependency.get("path") is not None:
                continue
            if dependency["name"] in workspace_names:
                continue
            declared_external.add(dependency["name"])

    resolve_nodes = {
        node["id"]: node
        for node in metadata.get("resolve", {}).get("nodes", [])
    }

    direct_ids = set()
    for member_id in workspace_members:
        node = resolve_nodes.get(member_id)
        if node is None:
            continue
        for dependency in node.get("deps", []):
            kinds = {
                dep_kind.get("kind")
                for dep_kind in dependency.get("dep_kinds", [])
            }
            if not kinds.intersection((None, "dev")):
                continue
            package_id = dependency["pkg"]
            if package_id in workspace_members:
                continue
            package = packages.get(package_id)
            if package is None:
                continue
            if package["name"] in declared_external:
                direct_ids.add(package_id)

    resolved_names = {packages[package_id]["name"] for package_id in direct_ids}
    for name in sorted(declared_external - resolved_names):
        candidates = [
            package
            for package in packages.values()
            if package["name"] == name
        ]
        if len(candidates) == 1:
            direct_ids.add(candidates[0]["id"])
        else:
            sys.stderr.write(
                "warning: could not resolve declared dependency "
                f"{name!r} to a single package; skipped\n"
            )

    return [packages[package_id] for package_id in direct_ids]


def render(packages):
    packages.sort(key=lambda p: (p["name"].lower(), p["name"], p["version"]))
    lines = [HEADER.rstrip(), ""]
    for package in packages:
        lines.append(f"## {package['name']} {package['version']}")
        lines.append(
            "License: " + (package.get("license") or "Unknown")
        )
        authors = package.get("authors") or []
        if authors:
            lines.append("Authors: " + ", ".join(authors))
        repository = package.get("repository")
        if repository:
            lines.append("Repository: " + repository)
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def main():
    metadata = load_metadata(sys.argv[1:])
    packages = collect_direct_dependencies(metadata)
    OUTPUT.write_text(render(packages), encoding="utf-8")
    print(
        f"Wrote {len(packages)} direct third-party dependencies to "
        f"{OUTPUT.relative_to(ROOT)}"
    )


if __name__ == "__main__":
    main()
