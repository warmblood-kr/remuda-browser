#!/usr/bin/env bash
# Publish only a complete, verified Browser matrix. Prior release packages are immutable.
set -euo pipefail
script_dir=$(cd "$(dirname "$0")" && pwd)
channel=${1:?Usage: publish-browser-packages.sh CHANNEL VERSION BUILD PACKAGES REVISION}
version=${2:?Missing version}
build=${3:?Missing build}
packages=${4:?Missing package matrix}
revision=${5:?Missing source revision}
repo=warmblood-kr/remuda-browser
test "${GITHUB_REPOSITORY:-}" = "$repo"
[[ $revision =~ ^[0-9a-f]{40}$ ]]
[[ $channel == stable || $channel == nightly ]]

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
current="$stage/current"
mkdir "$current"

release_exists() {
  local tag=$1 listing code
  listing="$stage/release.json"
  code=$(curl --proto '=https' --proto-redir '=https' -sS --max-time 30 \
    -o "$listing" -w '%{http_code}' "https://api.github.com/repos/$repo/releases/tags/$tag")
  case "$code" in
    200) jq -e --arg tag "$tag" '.tag_name == $tag and .draft == false' "$listing" >/dev/null ;;
    404) return 1 ;;
    *) printf 'Could not read published release %s (HTTP %s)\n' "$tag" "$code" >&2; return 2 ;;
  esac
}

new_release=false
if release_exists browser-index; then
  for app in browser tui tray; do
    name="$app-latest.json"
    if jq -e --arg name "$name" 'any(.assets[]; .name == $name)' "$stage/release.json" >/dev/null; then
      gh release download browser-index -R "$repo" -p "$name" -D "$current"
    fi
  done
else
  status=$?
  test "$status" -eq 1
  new_release=true
fi

"$BASH" "$script_dir/prepare-release-indexes.sh" "$channel" "$version" "$build" "$packages" "$current" "$stage/next"
for app in browser tui tray; do
  name="$app-latest.json"
  # Publishing any stale retry would create an asset the corresponding index will never select.
  jq -e --arg channel "$channel" --arg version "$version" \
    '.[$channel] | length > 0 and all(.[]; .version == $version)' "$stage/next/$name" >/dev/null
done

download_verified() {
  local tag=$1 asset=$2 temporary got expected
  temporary="$stage/verified-asset"
  expected=$(sha256sum -- "$asset" | cut -d ' ' -f 1)
  curl --proto '=https' --proto-redir '=https' --fail --silent --show-error --location \
    --retry 3 --max-time 180 "https://github.com/$repo/releases/download/$tag/${asset##*/}" -o "$temporary"
  got=$(sha256sum -- "$temporary" | cut -d ' ' -f 1)
  [[ "$got" == "$expected" ]]
}

for app in browser tui tray; do
  prefix=browser
  if [[ $app != browser ]]; then prefix="browser-$app"; fi
  tag="$prefix-$version"
  flags=(--latest=false --draft)
  if [[ $channel == stable ]]; then
    tag="$prefix-v$version"
  else
    flags+=(--prerelease)
  fi
  assets=()
  while IFS= read -r target; do
    suffix=
    if [[ $target == *-windows-* ]]; then suffix=.exe; fi
    source="$packages/browser-packages-$target/remuda-$app-$target"
    assets+=("$source$suffix" "$source.tar.gz")
  done < <(jq -r --arg channel "$channel" '.[$channel] | keys[]' "$stage/next/$app-latest.json")

  if ! gh release view "$tag" -R "$repo" --json isDraft >"$stage/view.json" 2>/dev/null; then
    gh release create "$tag" -R "$repo" --target "$revision" \
      --title "Remuda $app $version" --notes "Built from $revision." "${flags[@]}" "${assets[@]}"
  fi
  gh release view "$tag" -R "$repo" --json isDraft > "$stage/view.json"
  if jq -e '.isDraft' "$stage/view.json" >/dev/null; then
    draft="$stage/draft"
    mkdir -p "$draft"
    for asset in "${assets[@]}"; do
      gh release download "$tag" -R "$repo" -p "${asset##*/}" -D "$draft"
      cmp "$asset" "$draft/${asset##*/}"
    done
    gh release edit "$tag" -R "$repo" --draft=false --latest=false
  fi
  for asset in "${assets[@]}"; do
    download_verified "$tag" "$asset"
  done
done

# Advance the Browser feed only after the release assets are verifiably downloadable.
# Each installed app selects its own complete index file.
if [[ $new_release == true ]]; then
  gh release create browser-index -R "$repo" --target "$revision" --latest=false --prerelease \
    --title 'Browser installer indexes' --notes 'Current stable and nightly Browser component indexes.' \
    "$stage/next/"*-latest.json
else
  for index in "$stage/next/"*-latest.json; do
    if ! cmp -s "$index" "$current/${index##*/}"; then
      gh release upload browser-index -R "$repo" --clobber "$index"
    fi
  done
fi
for index in "$stage/next/"*-latest.json; do
  download_verified browser-index "$index"
done
