#!/usr/bin/env bash
# Install `lcw` and `lcw-mcp` from a GitHub release, so using Livewalk needs no
# local build (and no multi-GB target dir).
#
# usage: scripts/install-lcw.sh [TAG]
#   TAG                 a release tag such as v0.2.0 (default: the latest release)
#   LCW_INSTALL_DIR     where the binaries go (default: ~/.cargo/bin)
#   LCW_REPO            owner/name to download from (default: westerngazoo/astracer)
#
# Needs the GitHub CLI (`gh`). Exits non-zero when the host has no release
# build or the download fails; nothing is installed in that case.
set -euo pipefail

TAG="${1:-}"
DEST="${LCW_INSTALL_DIR:-${HOME}/.cargo/bin}"
REPO="${LCW_REPO:-westerngazoo/astracer}"

command -v gh >/dev/null || { echo "install-lcw: needs the GitHub CLI (gh)" >&2; exit 1; }

# The release targets built by .github/workflows/release.yml.
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) target=aarch64-apple-darwin ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
  Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-gnu ;;
  *) echo "install-lcw: no release build for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac

if [[ -z "${TAG}" ]]; then
  TAG="$(gh release view --repo "${REPO}" --json tagName --jq .tagName)"
fi

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

stage="lcw-${TAG}-${target}"
gh release download "${TAG}" --repo "${REPO}" --pattern "${stage}.tar.gz" --dir "${work}"
tar -xzf "${work}/${stage}.tar.gz" -C "${work}"

mkdir -p "${DEST}"
for bin in lcw lcw-mcp; do
  [[ -f "${work}/${stage}/${bin}" ]] || { echo "install-lcw: ${bin} missing from ${stage}" >&2; exit 1; }
done
for bin in lcw lcw-mcp; do
  install -m 0755 "${work}/${stage}/${bin}" "${DEST}/${bin}"
done
echo "installed lcw and lcw-mcp ${TAG} (${target}) into ${DEST}"
