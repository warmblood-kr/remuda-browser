pub use remuda::workspace_client_test_support::{
    daemon_is_definitively_gone, display_cursor, install_tools, keymap,
};

pub static PROCESS_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub struct TestPolicyFile(pub std::path::PathBuf);

impl TestPolicyFile {
    pub fn new(name: &str) -> Self {
        let suffix = getrandom::u64().unwrap();
        Self(std::env::temp_dir().join(format!("remuda-{name}-{suffix}.lua")))
    }
}

impl Drop for TestPolicyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn styled_cells(
    screen: &vt100::Screen,
    size: remuda_core::Size,
) -> Vec<Vec<remuda_core::session::agent::StyledCell>> {
    remuda::session::pty::styled_cells_in(screen, size.rows(), size.cols())
}
