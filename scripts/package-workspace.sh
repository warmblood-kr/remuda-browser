#!/usr/bin/env bash
# Package an already built workspace-dist host. No Cargo or source checkout at runtime.
set -euo pipefail
if [[ $# != 4 || -z $2 ]]; then
    echo "usage: $0 EXECUTABLE BUILD_ID OUTPUT.tar.gz BROWSER_CARGO_TOML" >&2
    exit 2
fi
host=${1##*/}
name=${host%.exe}
case "$name" in
    remuda-gui|remuda-tui) ;;
    *) echo "expected a Browser executable" >&2; exit 2 ;;
esac
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
dir="$stage/$name/share/remuda/workspace"
mkdir -p "$dir" "$stage/$name/bin"
cp "$1" "$stage/$name/bin/$host"
printf '%s\n' "$2" >"$dir/BUILD"
node=$(bash "$(dirname "$0")/node-source.sh" "$4")
cp "$node"/src/workspace/controllers/*.lua "$dir/"
tar -czf "$3" -C "$stage" "$name"
