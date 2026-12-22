fn main() {
    if let Err(error) = remuda::workspace::presentation_policy::check_workspace_installation() {
        eprintln!("remuda: invalid workspace installation: {error}");
        std::process::exit(1);
    }
    #[cfg(not(target_os = "android"))]
    remuda_browser::run();
}
