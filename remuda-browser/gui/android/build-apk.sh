#!/bin/sh
set -eu

if [ "$#" -ne 3 ]; then
    echo "Usage: $0 ANDROID_SDK JDK OUTPUT_DIR" >&2
    exit 2
fi

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
sdk=$1
jdk=$2
mkdir -p "$3"
out=$(CDPATH= cd -- "$3" && pwd)
build_tools="$sdk/build-tools/36.0.0"
android_jar="$sdk/platforms/android-36/android.jar"
ndk="$sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt"
set -- "$ndk"/*/bin
ndk_bin=$1
target=aarch64-linux-android
target_dir=${CARGO_TARGET_DIR:-"$out/cargo"}
case "$target_dir" in
    /*) ;;
    *) target_dir="$(pwd)/$target_dir" ;;
esac
# Patch source in a disposable directory outside the Browser Git worktree.
stage=$(mktemp -d "${TMPDIR:-/tmp}/remuda-browser-android.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/classes" "$stage/payload/lib/arm64-v8a"

revision=7548ebc4b24f00494af9976af8852c7163ded9ce
if [ -n "${REMUDA_GPUI_MOBILE_SOURCE:-}" ]; then
    source_repo=$REMUDA_GPUI_MOBILE_SOURCE
    git -C "$source_repo" cat-file -e "$revision^{commit}" || {
        echo "GPUI Mobile checkout does not contain $revision" >&2
        exit 1
    }
else
    source_repo="$out/gpui-mobile"
    if [ ! -d "$source_repo/.git" ]; then
        git init --quiet "$source_repo"
    fi
    if ! git -C "$source_repo" cat-file -e "$revision^{commit}"; then
        git -C "$source_repo" fetch --quiet --depth 1 https://github.com/longbridge/gpui-mobile.git "$revision"
    fi
fi
backend="$stage/gpui-mobile"
mkdir "$backend"
git -C "$source_repo" archive "$revision" | tar -x -C "$backend"
(cd "$backend" && git apply --unidiff-zero "$here/gpui-0.3.16.patch")
# Apply the wrapping fix to the exact published Kit source used by this APK.
kit_crate=gpui-base-0.13.0.crate
kit_sha256=32a77e3d0a9fd6527d9616a1ede22460a8e7f94b5ce3b4873aa2c7aa2c823856
kit_archive="$stage/$kit_crate"
for cached in "${CARGO_HOME:-$HOME/.cargo}"/registry/cache/*/"$kit_crate"; do
    if [ -f "$cached" ]; then
        kit_archive=$cached
        break
    fi
done
if [ ! -f "$kit_archive" ]; then
    curl --fail --silent --show-error --location \
        "https://static.crates.io/crates/gpui-base/$kit_crate" -o "$kit_archive"
fi
actual_sha256=$(shasum -a 256 < "$kit_archive")
if [ "${actual_sha256%% *}" != "$kit_sha256" ]; then
    echo "Checksum mismatch for $kit_crate" >&2
    exit 1
fi
kit_base="$stage/gpui-base"
mkdir "$kit_base"
tar -xzf "$kit_archive" --strip-components=1 -C "$kit_base"
(cd "$kit_base" && git apply "$here/gpui-base-0.13.0-wrap.patch")

toml_path() {
    printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}
cat > "$stage/cargo-config.toml" <<EOF
[patch.crates-io]
gpui-pre-mobile = { path = "$(toml_path "$backend")" }
gpui-base = { path = "$(toml_path "$kit_base")" }
EOF

export CC_aarch64_linux_android="$ndk_bin/aarch64-linux-android26-clang"
export AR_aarch64_linux_android="$ndk_bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
CARGO_TARGET_DIR="$target_dir" cargo --config "$stage/cargo-config.toml" build --locked \
    --manifest-path "$here/Cargo.toml" --target "$target"

# ZXing decodes QR images locally. Keep the decoder pinned for both cached and online builds.
zxing_version=3.5.4
zxing_sha256=71de5d89341b5fcf5dd89da7f44e84d825d0e084cdf3ec77c9abe26b0f0ceb13
zxing_jar=${REMUDA_ZXING_CORE_JAR:-"$stage/zxing-core.jar"}
if [ ! -f "$zxing_jar" ]; then
    curl --fail --silent --show-error --location \
        "https://repo.maven.apache.org/maven2/com/google/zxing/core/$zxing_version/core-$zxing_version.jar" \
        -o "$zxing_jar"
fi
actual_sha256=$(shasum -a 256 < "$zxing_jar")
if [ "${actual_sha256%% *}" != "$zxing_sha256" ]; then
    echo "Checksum mismatch for ZXing Core $zxing_version" >&2
    exit 1
fi

android_glue="$backend/example/android/gradle/app/src/main/java/dev/gpui/mobile"
"$jdk/bin/javac" -encoding UTF-8 --release 11 -cp "$android_jar:$zxing_jar" \
    -d "$stage/classes" "$android_glue/GpuiInputActivity.java" "$android_glue/GpuiClipboard.java" \
    "$android_glue/GpuiPathPicker.java" \
    "$here"/java/dev/remuda/browser/*.java
"$jdk/bin/jar" --create --file "$stage/classes.jar" -C "$stage/classes" .
JAVA_HOME="$jdk" "$build_tools/d8" --min-api 26 --lib "$android_jar" \
    --output "$stage/payload" "$stage/classes.jar" "$zxing_jar"
mkdir -p "$stage/res/drawable-nodpi"
cp "$here/../assets/remuda.png" "$stage/res/drawable-nodpi/remuda.png"
"$build_tools/aapt2" compile --dir "$stage/res" -o "$stage/resources.zip"
"$build_tools/aapt2" link "$stage/resources.zip" -I "$android_jar" --manifest "$here/AndroidManifest.xml" \
    --min-sdk-version 26 --target-sdk-version 36 -o "$stage/unsigned.apk"

lib=libremuda_browser_android.so
"$ndk_bin/llvm-strip" --strip-debug \
    -o "$stage/payload/lib/arm64-v8a/$lib" "$target_dir/$target/debug/$lib"
mkdir -p "$stage/payload/assets"
cp "$backend/LICENSE-APACHE" "$stage/payload/assets/gpui-mobile-license.txt"
cp "$kit_base/LICENSE-APACHE" "$stage/payload/assets/gpui-base-license.txt"
cp "$here/../assets/NotoSans-OFL.txt" "$stage/payload/assets/NotoSans-OFL.txt"
printf '%s\n' "$revision" > "$stage/payload/assets/gpui-mobile-revision.txt"
printf '%s\n' "ZXing Core $zxing_version · Apache License 2.0 · https://github.com/zxing/zxing" \
    > "$stage/payload/assets/zxing-notice.txt"
cp "$backend/LICENSE-APACHE" "$stage/payload/assets/zxing-license.txt"
(cd "$stage/payload" && zip -q -0 "$stage/unsigned.apk" classes.dex "lib/arm64-v8a/$lib" assets/*.txt)
"$build_tools/zipalign" -P 16 -f 4 "$stage/unsigned.apk" "$stage/aligned.apk"

# This test-only certificate can stay in an isolated output directory for adb updates.
keystore=${REMUDA_ANDROID_KEYSTORE:-"$stage/development.p12"}
if [ ! -f "$keystore" ]; then
    (umask 077 && "$jdk/bin/keytool" -genkeypair -keystore "$keystore" -alias remuda-browser \
        -storepass android -keypass android -dname 'CN=Remuda Browser Development' \
        -keyalg RSA -keysize 2048 -validity 30)
fi
apk="$out/remuda-browser-android.apk"
JAVA_HOME="$jdk" "$build_tools/apksigner" sign --ks "$keystore" \
    --ks-pass pass:android --v4-signing-enabled false --out "$apk" "$stage/aligned.apk"
JAVA_HOME="$jdk" "$build_tools/apksigner" verify --verbose "$apk"
"$build_tools/zipalign" -c -P 16 4 "$apk"
"$build_tools/aapt2" dump badging "$apk"
printf '\n%s\n' "$apk"
