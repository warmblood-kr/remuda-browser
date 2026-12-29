fn main() {
    if let Err(error) = remuda_workspace_policy::check_workspace_installation(remuda::distribution::BUILD_VERSION) {
        eprintln!("remuda: invalid workspace installation: {error}");
        std::process::exit(1);
    }
    #[cfg(not(target_os = "android"))]
    remuda_browser::run();
}
