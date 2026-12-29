#!/usr/bin/env bash
# Desktop fixture using real previous and candidate packages through the CLI installer.
set -euo pipefail
case "$(uname -s)/$(uname -m)" in
  Darwin/arm64)
    export REMUDA_MIGRATION_TARGET=aarch64-apple-darwin
    temp=/private/tmp
    suffix=
    session='remuda.session.new("migration-proof", {"/bin/sh", "-c", "echo live; sleep 120"})'
    ;;
  MINGW*/x86_64|MSYS*/x86_64)
    export REMUDA_MIGRATION_TARGET=x86_64-pc-windows-msvc
    temp=${TMPDIR:-/tmp}
    suffix=.exe
    session='remuda.session.new("migration-proof", {"cmd.exe", "/d", "/c", "echo live & timeout /t 120 /nobreak"})'
    ;;
  *) printf 'This migration smoke needs a desktop package host.\n' >&2; exit 2 ;;
esac
target=$REMUDA_MIGRATION_TARGET
script_dir=$(cd "$(dirname "$0")" && pwd -P)
node_bin=$(cd "${1:?Pass the exact Node binary directory}" && pwd -P)
previous=$(cd "${2:?Pass the verified previous asset directory}" && pwd -P)
candidate=$(cd "${3:?Pass the candidate asset directory}" && pwd -P)
channel=${4:-nightly}
case "$channel" in stable|nightly) ;; *) exit 2 ;; esac
scope=$(mktemp -d "$temp/rmb.XXXXXX")
cli="$scope/bin/remuda$suffix"
# The installed GUI worker uses the default server inside this private runtime.
server=default
daemon_pid=
cleanup() {
  if [[ -n $daemon_pid ]]; then
    "$cli" -s "$server" stop --force >/dev/null 2>&1 || kill "$daemon_pid" 2>/dev/null || true
    wait "$daemon_pid" 2>/dev/null || true
  fi
  rm -rf "$scope"
}
trap cleanup EXIT
mkdir -p "$scope"/{bin,conf,data,state,cache,r,fixture}
node_files=(remuda remuda-daemon remuda-session-host)
for file in "${node_files[@]}"; do cp "$node_bin/$file$suffix" "$scope/bin/"; done
rustc --edition 2021 "$script_dir/installer-download-fixture.rs" -o "$scope/bin/curl$suffix"
export XDG_CONFIG_HOME="$scope/conf" XDG_DATA_HOME="$scope/data"
export XDG_STATE_HOME="$scope/state" XDG_CACHE_HOME="$scope/cache" REMUDA_RUNTIME_DIR="$scope/r"
export REMUDA_NO_UPDATE_CHECK=1 REMUDA_NO_TUI_INSTALL_PROMPT=1
export REMUDA_MIGRATION_FIXTURE="$scope/fixture"
if [[ -n $suffix ]]; then
  export LOCALAPPDATA=$(cygpath -w "$scope/data")
  export REMUDA_RUNTIME_DIR=$(cygpath -w "$scope/r")
  export XDG_CONFIG_HOME=$(cygpath -w "$scope/conf")
  export XDG_DATA_HOME=$(cygpath -w "$scope/data")
  export XDG_STATE_HOME=$(cygpath -w "$scope/state")
  export XDG_CACHE_HOME=$(cygpath -w "$scope/cache")
  export REMUDA_MIGRATION_FIXTURE=$(cygpath -w "$scope/fixture")
fi
# Keep toolchain work outside the existing 120-second migration session.
if [[ $target == aarch64-apple-darwin && ${GITHUB_REF_NAME:-} == verify/installed-workspace-once && ${GITHUB_EVENT_NAME:-} == workflow_dispatch ]]; then
    swiftc "$script_dir/task-window.swift" -o "$scope/task-window"
    checkout_public() {
      local path="$scope/$1"
      git init -q "$path"
      git -C "$path" fetch -q --depth=1 "https://github.com/warmblood-kr/$1.git" "$2"
      git -C "$path" checkout -q --detach FETCH_HEAD
      [[ $(git -C "$path" rev-parse HEAD) == "$2" ]]
    }
    checkout_public remuda 083058a375eb99348880c1e9e0cd760c94fc4a79
    checkout_public remuda-butler 983af85c693286402fef10be2387d4717a7e16cd
    cargo build --quiet --locked --manifest-path "$scope/remuda/Cargo.toml" -p remuda-node \
      --bin remuda --bin remuda-daemon --bin remuda-session-host
fi
export PATH="$scope/bin:$PATH"
mkdir "$scope/fixture/legacy"
cp "$previous/"* "$scope/fixture/legacy/"
run() { "$cli" -s "$server" "$@"; }
"$cli" -s "$server" daemon > "$scope/daemon.log" 2>&1 &
daemon_pid=$!
ready() {
  local status
  status=$(run doctor 2>/dev/null) || return 1
  [[ "$status" == *'Daemon (running): '* && "$status" != *'Daemon (running): not running'* ]]
}
for _ in {1..100}; do
  if ready; then break; fi
  kill -0 "$daemon_pid"
  sleep .1
done
ready
run -e "$session" >/dev/null
instance() {
  run -e 'for _,row in ipairs(remuda.session.list()) do if row.name=="migration-proof" then return row.instance_id end end'
}
identity=$(instance)
test -n "$identity"
node_executables=()
for file in "${node_files[@]}"; do node_executables+=("$scope/bin/$file$suffix"); done
digest() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }
node_hash=$(digest "${node_executables[@]}")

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
  asset="$store/builds/build-$build/$active$suffix"
  cmp "$directory/remuda-$app-$target$suffix" "$asset"
  if [[ $app == browser ]]; then
    test "$("$asset" --internal-build-id)" = "$build"
    "$asset" --internal-list-worker | jq -e --arg id "$identity" \
      'any(.[]; .name == "migration-proof" and .instance_id == $id and .alive)' >/dev/null
    "$asset" --internal-nodes-worker | jq -e '. == []' >/dev/null
  else
    test "$("$asset" --version)" = "remuda-tui $build"
  fi
}

for app in browser tui; do
  run app "$app" install --channel "$channel"
  checkout "$app" "$previous"
done
mkdir "$scope/fixture/browser"
for app in browser tui; do
  version=$(cut -d+ -f1 "$candidate/BUILD")
  build=$(cat "$candidate/BUILD")
  asset="remuda-$app-$target$suffix"
  hash=$(digest "$candidate/$asset")
  jq -n --arg channel "$channel" --arg version "$version" --arg build "$build" --arg sha "${hash%% *}" --arg target "$target" \
    '{schema:1,($channel):{($target):{version:$version,build:$build,sha256:$sha}}}' \
    > "$scope/fixture/browser/$app-latest.json"
  cp "$candidate/$asset" "$scope/fixture/browser/$asset"
  run app "$app" upgrade
  checkout "$app" "$candidate"
  if [[ $app == browser && $target == aarch64-apple-darwin && ${GITHUB_REF_NAME:-} == verify/installed-workspace-once && ${GITHUB_EVENT_NAME:-} == workflow_dispatch ]]; then
    installed="$scope/bin/.remuda-gui/builds/build-$build/remuda-gui"
    echo "Task return on installed workspace $build"
    (
    export PATH="${PATH#*:}"
    REMUDA_BIN="$scope/remuda/target/debug/remuda" bash "$script_dir/task-return.sh" \
      "$scope/remuda-butler" "$installed" "$scope/task-window"
    )
  fi
  mv "$scope/fixture/browser/$app-latest.json" "$scope/fixture/browser/$app-latest.offline"
  if run app "$app" upgrade >"$scope/$app-unavailable.log" 2>&1; then
    printf 'Expected unavailable Browser publisher to preserve the selected %s build.\n' "$app" >&2
    exit 1
  fi
  checkout "$app" "$candidate"
done
for app in browser tui; do
  run app "$app" rollback
  checkout "$app" "$previous"
done
test "$(instance)" = "$identity"
test "$(digest "${node_executables[@]}")" = "$node_hash"
kill -0 "$daemon_pid"
grep -F 'github.com/warmblood-kr/remuda-browser/releases/download/' "$scope/fixture/requests"
printf 'Existing and candidate desktop GUI/TUI installers upgraded and rolled back with one live Node and session.\n'
