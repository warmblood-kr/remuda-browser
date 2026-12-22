#!/bin/sh
set -eu

if [ "$#" -ne 1 ]; then
    echo "Usage: $0 OUTPUT_DIR" >&2
    exit 2
fi

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
mkdir -p "$1"
out=$(CDPATH= cd -- "$1" && pwd)
bundle_name='Remuda Browser.app'
if [ -e "$out/$bundle_name" ] || [ -L "$out/$bundle_name" ]; then
    echo "App bundle already exists at $out/$bundle_name. Use a new output directory." >&2
    exit 1
fi

target=aarch64-apple-ios
target_dir=${CARGO_TARGET_DIR:-"$out/cargo"}
case "$target_dir" in
    /*) ;;
    *) target_dir="$(pwd)/$target_dir" ;;
esac
minimum=$(/usr/libexec/PlistBuddy -c 'Print :MinimumOSVersion' "$here/Info.plist")
executable=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$here/Info.plist")
IPHONEOS_DEPLOYMENT_TARGET="$minimum" CARGO_TARGET_DIR="$target_dir" \
    cargo build --locked --manifest-path "$here/../Cargo.toml" \
    --target "$target" --bin "$executable"

stage=$(mktemp -d "$out/.remuda-browser.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
bundle="$stage/$bundle_name"
mkdir "$bundle"
cp "$here/Info.plist" "$bundle/Info.plist"
install -m 755 "$target_dir/$target/debug/$executable" "$bundle/$executable"
xcrun --sdk iphoneos actool --compile "$bundle" --platform iphoneos \
    --minimum-deployment-target "$minimum" --target-device ipad --app-icon AppIcon \
    --output-partial-info-plist "$stage/icons.plist" "$here/Assets.xcassets"
/usr/libexec/PlistBuddy -c "Merge \"$stage/icons.plist\"" "$bundle/Info.plist"
plutil -lint "$bundle/Info.plist"
mv "$bundle" "$out/"
printf '%s\n' "$out/$bundle_name"
