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

## Package candidate verification

The Browser package workflow builds the existing GUI and TUI archive formats
and a separate desktop Tray executable. It stores candidate assets and hashes
in Actions artifacts. Test the user migration against a previously published
asset set with the matching Node CLI binaries in an isolated directory:

```sh
bash scripts/check-browser-update-migration.sh NODE_BIN OLD_ASSETS CANDIDATE_ASSETS
```

The migration fixture uses a test-only HTTPS command adapter and a private
Node runtime directory. It verifies the old and Browser-owned asset routes,
the active executable bytes, and rollback across one live session.

The candidate workflow prepares all three installer indexes from one shared
build identity. Its Actions artifacts are the input to publication. To
compare a stable package before publishing, dispatch the workflow with the
desired stable version. Without a stable version it verifies the nightly
upgrade path. Candidate runs never advance the public installer indexes.

## Standalone Tray

The native Tray package can be used on its own. A compatible Remuda CLI
installs it with `remuda app tray install` and launches it with
`remuda tray`. The portable archive also contains a directly runnable Tray.
It discovers the Browser and Node independently. After selecting a Tray
update or rollback, quit and reopen only the Tray.
