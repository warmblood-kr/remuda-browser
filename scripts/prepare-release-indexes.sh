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
    test "$(cat "$artifact/BUILD")" = "$version+$build"
    suffix=
    if [[ $target == *-windows-* ]]; then suffix=.exe; fi
    executable="remuda-$app-$target$suffix"
    archive="remuda-$app-$target.tar.gz"
    for asset in "$executable" "$archive"; do
      test -s "$artifact/$asset"
      sha=$(cd "$artifact" && sha256sum -- "$asset")
      grep -Fx -- "$sha" "$artifact/SHA256SUMS" >/dev/null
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
