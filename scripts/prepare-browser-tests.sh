#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
gui=remuda-browser/gui
node=$(bash scripts/node-source.sh "$gui/Cargo.toml")
policy=remuda-browser/workspace-policy
fixtures="$gui/tests/pinned-node"
mkdir -p "$fixtures/scenarios" "$fixtures/presentation_policy"
cp "$node/tests/fixtures/"{deferred.lua,session_open_cases.inc} "$fixtures/"
cp "$policy/tests/fixtures/layout_fields.lua" "$fixtures/"
cp "$policy/tests/fixtures/presentation_policy/"{review_confirm.lua,review_stacked.lua} "$fixtures/presentation_policy/"
cp "$policy/src/controllers/scenarios/"{review.rs,review-return.json,review-cancel.json} "$fixtures/scenarios/"
