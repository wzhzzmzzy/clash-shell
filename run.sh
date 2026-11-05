#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --locked
exec ./target/debug/clash-shell "$@"
