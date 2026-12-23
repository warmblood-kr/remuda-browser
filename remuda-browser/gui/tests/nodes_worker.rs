#![cfg(unix)]

use std::{fs, os::unix::fs::symlink, process::Command};

#[test]
fn discovery_distinguishes_uninitialized_from_invalid_state_without_enrolling() {
    let dir = std::env::temp_dir().join(format!("remuda-gui-nodes-{}", std::process::id()));
    fs::create_dir(&dir).expect("private test directory");
    let absent = dir.join("absent");
    let output = Command::new(env!("CARGO_BIN_EXE_remuda-gui"))
        .arg("--internal-nodes-worker")
        .env("XDG_STATE_HOME", &absent)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"[]");
    assert!(!absent.exists(), "discovery must not initialize a cluster");

    let output = Command::new(env!("CARGO_BIN_EXE_remuda-gui"))
        .args(["--internal-nodes-worker", "--remuda-gui-directory-abi-2"])
        .env("XDG_STATE_HOME", &absent)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({
            "abi": "--remuda-gui-directory-abi-2",
            "payload": {"primary_alias": null, "primary_fingerprint": null, "peers": []}
        })
    );
    assert!(!absent.exists(), "directory must not initialize a cluster");

    let invalid = dir.join("invalid");
    fs::create_dir_all(invalid.join("remuda")).unwrap();
    symlink(&dir, invalid.join("remuda/cluster")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_remuda-gui"))
        .arg("--internal-nodes-worker")
        .env("XDG_STATE_HOME", &invalid)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "invalid state must not look local-only"
    );
    fs::remove_dir_all(dir).unwrap();
}
