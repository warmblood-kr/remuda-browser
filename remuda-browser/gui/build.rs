fn main() {
    println!("cargo:rerun-if-changed=windows/remuda-icon.rc");
    println!("cargo:rerun-if-changed=windows/remuda.ico");
    if matches!(
        std::env::var("CARGO_CFG_TARGET_OS").as_deref(),
        Ok("ios" | "macos")
    ) {
        println!("cargo:rerun-if-changed=apple/notifications.m");
        cc::Build::new()
            .file("apple/notifications.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("remuda_notifications");
        println!("cargo:rustc-link-lib=framework=UserNotifications");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-lib=framework=AppKit");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("ios") {
        println!("cargo:rerun-if-changed=ios/documents.m");
        cc::Build::new()
            .file("ios/documents.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("remuda_documents");
        println!("cargo:rerun-if-changed=ios/dictation.m");
        cc::Build::new()
            .file("ios/dictation.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("remuda_dictation");
        println!("cargo:rerun-if-changed=ios/invitation_scanner.m");
        cc::Build::new()
            .file("ios/invitation_scanner.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("remuda_invitation_scanner");
        for framework in ["AVFoundation", "Foundation", "Speech", "UIKit"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for(
            "windows/remuda-icon.rc",
            ["remuda-gui"],
            embed_resource::NONE,
        )
        .manifest_required()
        .expect("embed the Windows application icon");
    }
}
