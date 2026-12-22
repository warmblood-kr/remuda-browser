#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
gui=remuda-browser/gui
node=$(bash scripts/node-source.sh "$gui/Cargo.toml")
fixtures="$gui/tests/pinned-node"
mkdir -p "$fixtures/scenarios" "$fixtures/presentation_policy"
cp "$node/tests/fixtures/"{deferred.lua,layout_fields.lua,session_open_cases.inc} "$fixtures/"
cp "$node/tests/fixtures/presentation_policy/"{review_confirm.lua,review_stacked.lua} "$fixtures/presentation_policy/"
cp "$node/src/workspace/controllers/scenarios/"{review.rs,review-return.json,review-cancel.json} "$fixtures/scenarios/"
