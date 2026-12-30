use std::env;
use std::path::PathBuf;
use std::process::Command;

const SWIFT_SOURCES: &[&str] = &[
    "swift/CraftDrawerView.swift",
    "swift/JVMCombinerOverlay.swift",
    "swift/OverlayCommand.swift",
    "swift/OverlayIPC.swift",
    "swift/OverlayProtocol.swift",
    "swift/OverlayRequestHandler.swift",
    "swift/OverlayUDSServer.swift",
    "swift/OverlayWindow.swift",
    "swift/OverlayWindowManager.swift",
];

fn main() {
    for src in SWIFT_SOURCES {
        println!("cargo:rerun-if-changed={src}");
    }

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let out_bin = out_dir.join("jvm-combiner-overlay");
    let module_cache = out_dir.join("swift-module-cache");

    let mut cmd = Command::new("swiftc");
    cmd.arg("-O")
        .arg("-parse-as-library")
        .arg("-module-cache-path")
        .arg(&module_cache)
        .arg("-framework")
        .arg("AppKit");
    for src in SWIFT_SOURCES {
        cmd.arg(src);
    }
    cmd.arg("-o").arg(&out_bin);

    match cmd.status() {
        Ok(status) if status.success() => {
            println!(
                "cargo:rustc-env=JVM_COMBINER_OVERLAY_DEFAULT_BIN={}",
                out_bin.display()
            );
        }
        Ok(status) => {
            println!(
                "cargo:warning=failed to build Swift Overlay backend (exit {status}); set JVM_COMBINER_OVERLAY_BIN manually"
            );
        }
        Err(err) => {
            println!(
                "cargo:warning=swiftc unavailable ({err}); set JVM_COMBINER_OVERLAY_BIN manually"
            );
        }
    }
}
