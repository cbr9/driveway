#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "Usage: $0 <owner/repo> <tag-or-local-release-hashes.json>" >&2
  exit 1
fi

REPO="$1"
SOURCE="$2"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
OUT_FILE="${REPO_ROOT}/release.nix"
TMP_JSON="$(mktemp)"
TMP_NIX="$(mktemp)"
trap 'rm -f "$TMP_JSON" "$TMP_NIX"' EXIT

if [[ -f "$SOURCE" ]]; then
  cp "$SOURCE" "$TMP_JSON"
else
  URL="https://github.com/${REPO}/releases/download/${SOURCE}/release-hashes.json"
  echo "Fetching ${URL}..."
  curl -fsSL "$URL" -o "$TMP_JSON"
fi

python3 - "$REPO" "$TMP_JSON" "$TMP_NIX" <<'PY'
import json
import sys

repo_arg, json_path, nix_path = sys.argv[1], sys.argv[2], sys.argv[3]
with open(json_path, "r", encoding="utf-8") as fh:
    data = json.load(fh)

version = data["version"]
repo = data.get("repo") or repo_arg
targets = data["targets"]

x86 = targets["x86_64-linux"]
arm = targets["aarch64-linux"]

content = f"""# Pre-built GitHub Release metadata consumed by flake.nix (`drivevfs-bin`).
# After pushing a tagged release (e.g. v0.1.0), update this file with:
#   ./scripts/update-release-nix.sh <owner/repo> v0.1.0
{{
  version = "{version}";
  repo = "{repo}";
  assets = {{
    x86_64-linux = {{
      artifact = "{x86['artifact']}";
      hash = "{x86['sri']}";
    }};
    aarch64-linux = {{
      artifact = "{arm['artifact']}";
      hash = "{arm['sri']}";
    }};
  }};
}}
"""

with open(nix_path, "w", encoding="utf-8") as fh:
    fh.write(content)
PY

mv "$TMP_NIX" "$OUT_FILE"
echo "Updated ${OUT_FILE}"
