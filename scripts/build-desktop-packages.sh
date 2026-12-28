#!/usr/bin/env bash
# Build the existing distribution formats for isolated installer verification.
set -euo pipefail
cd "$(dirname "$0")/.."
target=${1:?Usage: build-desktop-packages.sh RUST_TARGET ABSOLUTE_OUTPUT_DIRECTORY}
output=${2:?Missing output directory}
: "${REMUDA_VERSION:?Missing artifact version}"
: "${REMUDA_BUILD:?Missing build ID}"
build_id="$REMUDA_VERSION+$REMUDA_BUILD"
build_root=${CARGO_TARGET_DIR:-"$PWD/target/distribution"}
suffix=
case "$target" in
  aarch64-apple-darwin) apps=(gui tui tray) ;;
  x86_64-pc-windows-msvc) apps=(gui tui tray); suffix=.exe ;;
  x86_64-unknown-linux-gnu|aarch64-linux-android) apps=(tui) ;;
  *) printf 'Unsupported Browser target %s\n' "$target" >&2; exit 2 ;;
esac
mkdir -p "$output"
outputs=()
for app in "${apps[@]}"; do
  manifest="remuda-browser/$app/Cargo.toml"
  executable="remuda-$app"
  asset=$executable
  if [[ $app == gui ]]; then asset=remuda-browser; fi
  binary="$build_root/$target/release/$executable$suffix"
  single="$output/$asset-$target$suffix"
  archive="$output/$asset-$target.tar.gz"
  build=(cargo build --locked --release --manifest-path "$manifest" --target "$target" --target-dir "$build_root")
  "${build[@]}"
  case "$app/$target" in
    tui/aarch64-linux-android)
      readelf -W -l "$binary" | grep -F '[Requesting program interpreter: /system/bin/linker64]' ;;
    gui/*)
      test "$("$binary" --internal-build-id)" = "$build_id"
      if [[ $target == aarch64-apple-darwin ]]; then "$binary" --internal-font-check; fi ;;
    *)
      test "$("$binary" --version)" = "$executable $build_id" ;;
  esac
  cp "$binary" "$single"
  if [[ $app == tray ]]; then
    cargo test --locked --release --lib --manifest-path "$manifest" --target "$target" --target-dir "$build_root"
    stage=$(mktemp -d)
    trap 'rm -rf "$stage"' EXIT
    mkdir -p "$stage/remuda-tray/bin"
    cp "$binary" "$stage/remuda-tray/bin/"
    tar -czf "$archive" -C "$stage" remuda-tray
    rm -rf "$stage"
    trap - EXIT
  else
    "${build[@]}" --features remuda/workspace-dist
    bash scripts/package-workspace.sh "$binary" "$build_id" "$archive" "$manifest"
    if [[ $target != aarch64-linux-android ]]; then
      bash scripts/check-workspace-dist.sh "$archive" "$binary" "$build_id"
    fi
  fi
  outputs+=("${single##*/}" "${archive##*/}")
done
(
  cd "$output"
  if command -v sha256sum >/dev/null; then sha256sum "${outputs[@]}";
  else shasum -a 256 "${outputs[@]}"; fi
) > "$output/SHA256SUMS"
printf '%s\n' "$build_id" > "$output/BUILD"
