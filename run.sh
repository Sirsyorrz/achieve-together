#!/usr/bin/env bash
# Release run without bundling.
set -e
cd "$(dirname "$0")"
npm run build --silent
cd src-tauri
cargo build --release --bin achiv-app --features custom-protocol
exec ./target/release/achiv-app "$@"
