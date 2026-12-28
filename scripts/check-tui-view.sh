#!/usr/bin/env bash
# Test the moved view against the Node and session host from its exact Cargo pin.
set -euo pipefail
cd "$(dirname "$0")/.."
tui=remuda-browser/tui/Cargo.toml
node=$(bash scripts/node-source.sh "$tui")
target=${CARGO_TARGET_DIR:-"$PWD/target/tui-view-check"}
export REMUDA_VERSION=0.1.0
export REMUDA_BUILD=local.browser-tui-view-fixture
if [[ "$(uname -s)" == Darwin || "$(uname -s)" == Linux ]]; then
  cargo build --locked --manifest-path "$node/Cargo.toml" --target-dir "$target" \
    --bin remuda --bin remuda-session-host
  cargo build --locked --manifest-path "$tui" --target-dir "$target"
  export REMUDA_TEST_NODE_CLI="$target/debug/remuda"
  cargo test --locked --manifest-path "$tui" --target-dir "$target" --features client-pty-tests
else
  cargo test --locked --manifest-path "$tui" --target-dir "$target" -- \
    workspace::tui::cluster::tests workspace::tui::local::port_tests workspace::tui::overview::tests tui_contract_tests::interaction
fi
