# Remuda Browser

Remuda Browser contains the graphical and terminal clients, including the
shared desktop and mobile GUI. It connects to a local Remuda Node, a paired
gateway, or an SSH destination using the existing runtime contracts.

This standalone checkout pins a Remuda revision in the three Cargo manifests
and their lockfiles. The temporary Node library dependency carries the
existing client adapters, Tray integration and TUI implementation during
extraction. Controller archives and integration fixtures use that same
resolved revision.

## macOS development smoke

```sh
cargo build --locked --manifest-path remuda-browser/gui/Cargo.toml --bin remuda-gui
cargo build --locked --manifest-path remuda-browser/tui/Cargo.toml --bin remuda-tui
bash scripts/prepare-browser-tests.sh
cargo test --locked --manifest-path remuda-browser/gui/Cargo.toml --lib -- --test-threads=1
```

The test preparation and archive scripts use Cargo, bash, and jq. The
cross-product acceptance script needs a separate Node checkout and is not part
of the source-only smoke. The Node and Browser installer indexes still live
in the original repository until the publication handoff is verified.
