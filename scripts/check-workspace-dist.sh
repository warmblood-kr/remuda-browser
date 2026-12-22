#!/usr/bin/env bash
# Exercise the installed executable from outside the checkout, including failure paths.
set -euo pipefail
archive=$1
host=${2##*/}
name=${host%.exe}
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
tar -xzf "$archive" -C "$stage"
app="$stage/$name/bin/$host"
dir="$stage/$name/share/remuda/workspace"
check() {
    (cd "$stage" && "$app" --internal-workspace-check)
}
before=$(check)
[[ "$before" == "$3 tree_indent_px=Some(12) back_to_list=false" ]]
sed 's/tree_indent_px = 12/tree_indent_px = 17/' "$dir/workspace.lua" >"$stage/layout"
mv "$stage/layout" "$dir/workspace.lua"
sed 's/restore_origin/show_list/' "$dir/conversation.lua" >"$stage/back"
mv "$stage/back" "$dir/conversation.lua"
[[ "$(check)" == "$3 tree_indent_px=Some(17) back_to_list=true" ]]
cmp "$2" "$app"
reject() {
    if check >"$stage/out" 2>&1; then
        echo "unexpected success for $1" >&2
        exit 1
    fi
    grep -F 'invalid workspace installation' "$stage/out"
}
mv "$dir/session.lua" "$stage/session.lua"
reject missing
echo 'invalid lua!' >"$dir/session.lua"
reject invalid
mv "$stage/session.lua" "$dir/session.lua"
echo 'different build' >"$dir/BUILD"
reject mismatch
