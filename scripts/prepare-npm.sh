#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
NPM_DIR="${ROOT_DIR}/packaging/npm"
BIN_SRC="${ROOT_DIR}/target/release/thcap"

if [[ ! -x "${BIN_SRC}" ]]; then
  echo "Building release binary..."
  RUSTFLAGS="-C force-unwind-tables=no" cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml"
fi

mkdir -p "${NPM_DIR}/bin"
cp "${BIN_SRC}" "${NPM_DIR}/bin/thcap"
chmod 0755 "${NPM_DIR}/bin/thcap"
cp "${ROOT_DIR}/README.md" "${NPM_DIR}/README.md"
cp "${ROOT_DIR}/LICENSE" "${NPM_DIR}/LICENSE"

echo "Staged npm package in ${NPM_DIR}:"
ls -lh "${NPM_DIR}/bin/thcap"
