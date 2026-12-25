#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <package-name> [additional cargo check args...]" >&2
  exit 2
fi

package="$1"
shift

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/.." && pwd)"

exec python3 "${repo_root}/scripts/cargo_agent.py" check -p "${package}" "$@"
