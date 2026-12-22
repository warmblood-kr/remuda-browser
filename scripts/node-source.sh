#!/usr/bin/env bash
# Resolve the Node contract and controllers from the app's locked dependency.
set -euo pipefail
manifest=${1:?Usage: node-source.sh BROWSER_CARGO_TOML}
host=$(rustc -vV | sed -n 's/^host: //p')
manifest_path=$(cargo metadata --locked --format-version 1 --filter-platform "$host" --manifest-path "$manifest" |
  jq -er '[.packages[] | select(.name == "remuda-node") | .manifest_path] |
    if length == 1 then .[0] else error("expected exactly one locked remuda-node dependency") end')
printf '%s\n' "${manifest_path%/Cargo.toml}"
