# Remuda Browser for iPadOS

The iPad app uses the shared GPUI workspace. Its display name is
**Remuda Browser** and its bundle ID is `dev.remuda.browser`. It accepts
`remuda-browser://pair` invitations and the earlier `remuda-ipad://pair` links.

The new bundle installs separately from `dev.remuda.ipad-local`. It has its
own app data and Keychain access group. In **Clusters**, choose **Scan QR**
or **Paste Invitation**, then confirm the issuing node's fingerprint to pair.

## Build

Use Xcode and Rust with the `aarch64-apple-ios` target. From the repository
root, run:

```sh
remuda-browser/gui/ios/build-app.sh /tmp/remuda-ios
```

The script builds the device executable, compiles the icon catalog, and
assembles `Remuda Browser.app` without a development signature. To install on
a device, sign the bundle with an Apple Development certificate and a
provisioning profile covering `dev.remuda.browser` and the target device.
