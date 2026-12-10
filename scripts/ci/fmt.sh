#!/usr/bin/env bash
# Format the workspace on the nightly that CI pins, the only rustfmt whose output CI accepts.
#
# rustfmt.toml uses nightly-only options, and nightly rustfmt output drifts between dates, so a
# bare `cargo +nightly fmt` on a newer nightly rewrites files CI considers clean. The pin lives
# once, as the `toolchain:` of the "Install nightly rustfmt (pinned)" step in
# `.github/workflows/ci.yml`; this script reads it from there. From the repo root:
#
#     scripts/ci/fmt.sh            # format
#     scripts/ci/fmt.sh --check    # what CI runs
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
nightly="$(sed -n 's/^ *toolchain: *\(nightly-[0-9-]*\) *$/\1/p' "$root/.github/workflows/ci.yml" | head -n 1)"
if [[ -z "$nightly" ]]; then
  echo "error: no pinned nightly toolchain found in .github/workflows/ci.yml" >&2
  exit 2
fi

if ! rustup run "$nightly" rustfmt --version >/dev/null 2>&1; then
  echo "error: $nightly with rustfmt is not installed; run:" >&2
  echo "  rustup toolchain install $nightly --profile minimal --component rustfmt" >&2
  exit 2
fi

cd "$root"
exec cargo "+$nightly" fmt --all "$@"
