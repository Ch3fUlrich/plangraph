//! Make the selected embedded Python runtime available to the CLI's clean-environment callers.

/// Retain the linker's Python library directory on platforms that support a runtime search path.
fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if !matches!(target_os.as_str(), "linux" | "macos") {
        return;
    }
    let python = pyo3_build_config::get();
    if let Some(directory) = python.lib_dir.as_deref().filter(|_| python.shared) {
        println!("cargo:rustc-link-arg-bin=plangraph=-Wl,-rpath");
        println!("cargo:rustc-link-arg-bin=plangraph=-Xlinker");
        println!("cargo:rustc-link-arg-bin=plangraph={directory}");
    }
}
