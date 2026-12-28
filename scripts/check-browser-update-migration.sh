#!/usr/bin/env bash
# macOS fixture using real previous and candidate packages through the CLI installer.
set -euo pipefail
[[ "$(uname -s)/$(uname -m)" == Darwin/arm64 ]]
node_bin=$(cd "${1:?Pass the exact Node binary directory}" && pwd -P)
previous=$(cd "${2:?Pass the verified previous asset directory}" && pwd -P)
candidate=$(cd "${3:?Pass the candidate asset directory}" && pwd -P)
scope=$(mktemp -d /private/tmp/rmb.XXXXXX)
cli="$scope/bin/remuda"
server=browser-migration
daemon_pid=
cleanup() {
  if [[ -n $daemon_pid ]]; then
    "$cli" -s "$server" stop --force --yes >/dev/null 2>&1 || kill "$daemon_pid" 2>/dev/null || true
    wait "$daemon_pid" 2>/dev/null || true
  fi
  rm -rf "$scope"
}
trap cleanup EXIT
mkdir -p "$scope"/{bin,home,conf,data,state,cache,r,fixture}
cp "$node_bin"/{remuda,remuda-daemon,remuda-session-host} "$scope/bin/"
export HOME="$scope/home" XDG_CONFIG_HOME="$scope/conf" XDG_DATA_HOME="$scope/data"
export XDG_STATE_HOME="$scope/state" XDG_CACHE_HOME="$scope/cache" REMUDA_RUNTIME_DIR="$scope/r"
export REMUDA_NO_UPDATE_CHECK=1 REMUDA_NO_TUI_INSTALL_PROMPT=1
export REMUDA_MIGRATION_FIXTURE="$scope/fixture"
cat > "$scope/bin/curl" <<'CURL'
#!/bin/bash
set -eu
for url do :; done
printf '%s\n' "$url" >> "$REMUDA_MIGRATION_FIXTURE/requests"
case "$url" in
  https://warmblood-kr.github.io/remuda/browser-latest.json) file=legacy/browser-latest.json ;;
  https://warmblood-kr.github.io/remuda/tui-latest.json) file=legacy/tui-latest.json ;;
  https://github.com/warmblood-kr/remuda-browser/releases/download/browser-index/browser-latest.json) file=browser/browser-latest.json ;;
  https://github.com/warmblood-kr/remuda-browser/releases/download/browser-index/tui-latest.json) file=browser/tui-latest.json ;;
  https://github.com/warmblood-kr/remuda/releases/download/*/remuda-browser-aarch64-apple-darwin) file=legacy/remuda-browser-aarch64-apple-darwin ;;
  https://github.com/warmblood-kr/remuda/releases/download/*/remuda-tui-aarch64-apple-darwin) file=legacy/remuda-tui-aarch64-apple-darwin ;;
  https://github.com/warmblood-kr/remuda-browser/releases/download/*/remuda-browser-aarch64-apple-darwin) file=browser/remuda-browser-aarch64-apple-darwin ;;
  https://github.com/warmblood-kr/remuda-browser/releases/download/*/remuda-tui-aarch64-apple-darwin) file=browser/remuda-tui-aarch64-apple-darwin ;;
  *) exit 22 ;;
esac
exec cat "$REMUDA_MIGRATION_FIXTURE/$file" 2>/dev/null
CURL
chmod 700 "$scope/bin/curl"
export PATH="$scope/bin:/usr/bin:/bin:/usr/sbin:/sbin:$PATH"
ln -s "$previous" "$REMUDA_MIGRATION_FIXTURE/legacy"
run() { "$cli" -s "$server" "$@"; }
run daemon > "$scope/daemon.log" 2>&1 &
daemon_pid=$!
for _ in {1..70}; do
  [[ -S "$REMUDA_RUNTIME_DIR/remuda/$server.sock" ]] && break
  sleep .1
done
[[ -S "$REMUDA_RUNTIME_DIR/remuda/$server.sock" ]]
run -e 'return remuda.session.new("migration-proof", {"/bin/sh", "-c", "echo live; sleep 120"})' >/dev/null
instance() {
  run -e 'for _,row in ipairs(remuda.session.list()) do if row.name=="migration-proof" then return row.instance_id end end'
}
identity=$(instance)
test -n "$identity"
node_hash=$(shasum -a 256 "$scope/bin/"{remuda,remuda-daemon,remuda-session-host})

checkout() {
  local app=$1 directory=$2
  local selection store build active asset
  if [[ $app == browser ]]; then
    store="$scope/bin/.remuda-gui"
    selection="$store/browser-selection.json"
    active=remuda-gui
  else
    store="$scope/data/remuda/apps/tui"
    selection="$store/tui-selection.json"
    active=remuda-tui
  fi
  build=$(jq -er '.active.build' "$selection")
  asset="$store/builds/build-$build/$active"
  cmp "$directory/remuda-$app-aarch64-apple-darwin" "$asset"
  if [[ $app == browser ]]; then test "$("$asset" --internal-build-id)" = "$build";
  else test "$("$asset" --version)" = "remuda-tui $build"; fi
}

for app in browser tui; do
  run app "$app" install --channel nightly
  checkout "$app" "$previous"
done
mkdir "$REMUDA_MIGRATION_FIXTURE/browser"
for app in browser tui; do
  version=$(cut -d+ -f1 "$candidate/BUILD")
  build=$(cat "$candidate/BUILD")
  asset="remuda-$app-aarch64-apple-darwin"
  digest=$(shasum -a 256 "$candidate/$asset")
  jq -n --arg version "$version" --arg build "$build" --arg sha "${digest%% *}" \
    '{schema:1,nightly:{"aarch64-apple-darwin":{version:$version,build:$build,sha256:$sha}}}' \
    > "$REMUDA_MIGRATION_FIXTURE/browser/$app-latest.json"
  ln -s "$candidate/$asset" "$REMUDA_MIGRATION_FIXTURE/browser/$asset"
  run app "$app" upgrade
  checkout "$app" "$candidate"
done
for app in browser tui; do
  run app "$app" rollback
  checkout "$app" "$previous"
done
test "$(instance)" = "$identity"
test "$(shasum -a 256 "$scope/bin/"{remuda,remuda-daemon,remuda-session-host})" = "$node_hash"
kill -0 "$daemon_pid"
grep -F 'github.com/warmblood-kr/remuda-browser/releases/download/' "$REMUDA_MIGRATION_FIXTURE/requests"
printf 'Existing and candidate macOS GUI/TUI installers upgraded and rolled back with one live Node and session.\n'
