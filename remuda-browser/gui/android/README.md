# Remuda Browser for Android

The Android app runs the GPUI Browser workspace used by macOS, Windows, and
iOS. The paired workspace supplies the session tree, conversation, terminal
and Drive. Android provides the activity, GPUI renderer, IME, clipboard, saved
credentials, the WebView surface, and the system file save dialog.

The app ID is `dev.remuda.browser`. Android installs it separately from the
earlier `dev.remuda.dryfit` builds. Pair the new app with your cluster using
a new invitation. When both apps are installed, open the newly installed
Remuda Browser and paste the invitation into its pairing screen.

Use **Scan QR** in Clusters, open a `remuda-browser://pair` invitation with Camera, or paste an invitation
into the common pairing screen. Incoming links are delivered both when the
app is starting and when it is already open.

## Build

Use JDK 21, Android SDK platform 36, Build Tools 36.0.0, NDK 28.2.13676358,
and Rust with the `aarch64-linux-android` target. Run from the repository root.

```sh
remuda-browser/gui/android/build-apk.sh /path/to/android-sdk /path/to/jdk /tmp/remuda-android
```

This builds `remuda-browser-android.apk`, a locally signed ARM64 APK for API 26
or newer, and verifies its APK signature and 16 KiB ZIP alignment. Set
`REMUDA_ANDROID_KEYSTORE` to a persistent development keystore for updates
with `adb install -r`. You can pass the existing development keystore path
to the renamed variable.

The script fetches GPUI Mobile at revision
`7548ebc4b24f00494af9976af8852c7163ded9ce` and applies a small compatibility
patch to use GPUI 0.3.16, the same GPUI types as the other Remuda Browser
builds. Upstream hosts the platform implementation and its Java IME, clipboard,
and picker helpers. An existing checkout containing that revision can be
passed as `REMUDA_GPUI_MOBILE_SOURCE` for an offline build with cached crates.

The APK build also applies `gpui-base-0.13.0-wrap.patch` to the checksum-verified
GPUI Kit crate. It reuses measured substring widths between edits, including
Hangul IME updates in the chat composer. Font and tab-stop changes still reset
the measurements. The APK initializes the platform fonts and bundled UI fonts
before opening the workspace. Remove the patch when the pinned Kit release
includes the fix.
