#!/usr/bin/env bash
# Assemble indexes from verified Browser-owned packages. This never publishes.
set -euo pipefail
script_dir=$(cd "$(dirname "$0")" && pwd)
channel=${1:?Usage: prepare-release-indexes.sh CHANNEL VERSION BUILD PACKAGES CURRENT OUTPUT}
version=${2:?Missing release version}
build=${3:?Missing build ID}
packages=${4:?Missing downloaded package artifacts}
current=${5:?Missing current index directory}
output=${6:?Missing output directory}
[[ $channel == nightly || $channel == stable ]]
[[ $build =~ ^[A-Za-z0-9._-]+$ ]]
test -d "$current"
test ! -e "$output"

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/next"
for app in browser tui tray; do
  case "$app" in
    browser|tray) targets=(aarch64-apple-darwin x86_64-pc-windows-msvc) ;;
    tui) targets=(aarch64-apple-darwin x86_64-pc-windows-msvc x86_64-unknown-linux-gnu aarch64-linux-android) ;;
  esac
  rows="$stage/$app.json"
  printf '{}\n' > "$rows"
  for target in "${targets[@]}"; do
    artifact="$packages/browser-packages-$target"
    if [[ "$(cat "$artifact/BUILD")" != "$version+$build" ]]; then
      printf 'Unexpected build identity for %s\n' "$target" >&2
      exit 1
    fi
    suffix=
    if [[ $target == *-windows-* ]]; then suffix=.exe; fi
    executable="remuda-$app-$target$suffix"
    archive="remuda-$app-$target.tar.gz"
    for asset in "$executable" "$archive"; do
      if [[ ! -s "$artifact/$asset" ]]; then
        printf 'Missing or empty artifact %s\n' "$asset" >&2
        exit 1
      fi
      expected=$(awk -v name="$asset" '{
        sub(/^\*/, "", $2)
        sub(/\r$/, "", $2)
        if ($2 == name) print $1
      }' "$artifact/SHA256SUMS")
      actual=$(sha256sum -- "$artifact/$asset" | cut -d ' ' -f 1)
      if [[ "$actual" != "$expected" ]]; then
        printf 'Checksum mismatch for %s\n' "$asset" >&2
        exit 1
      fi
    done
    jq --arg target "$target" --arg version "$version" --arg build "$version+$build" \
      --arg digest "$(sha256sum "$artifact/$executable" | cut -d ' ' -f 1)" \
      '.[$target] = {version:$version, build:$build, sha256:$digest}' "$rows" > "$rows.next"
    mv "$rows.next" "$rows"
  done
  index="$app-latest.json"
  input="$current/$index"
  if [[ ! -f "$input" ]]; then
    input="$stage/empty.json"
    printf '%s\n' '{"schema":1,"stable":{},"nightly":{}}' > "$input"
  fi
  jq -e --arg channel "$channel" --arg version "$version" --slurpfile candidate "$rows" \
    -f "$script_dir/browser-release-index.jq" "$input" > "$stage/next/$index"
done
mv "$stage/next" "$output"
