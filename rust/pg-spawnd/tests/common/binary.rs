//! Resolve checkout-owned CLI binaries only when Cargo's target is shared.
use sha2::{Digest, Sha256};
use std::{
    path::{Component, Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

pub(crate) fn spawnd() -> &'static str {
    static BINARY: OnceLock<String> = OnceLock::new();
    BINARY.get_or_init(|| {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let checkout = manifest.parent().unwrap().join("../..");
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .or_else(|| std::env::var_os("CARGO_BUILD_TARGET_DIR"));
        // Cargo starts tests in the crate directory, which can differ from
        // the invocation directory that relative target variables refer to.
        // Cargo's integration-test scratch path records the actual target root.
        let target = target.map(PathBuf::from).map(|target| {
            if target.is_relative() {
                Path::new(env!("CARGO_TARGET_TMPDIR"))
                    .parent()
                    .unwrap()
                    .to_owned()
            } else {
                target
            }
        });
        resolve(&checkout, target.as_deref(), |target| {
            build(&manifest, target, "pg-spawnd")
        })
    })
}

/// Reuse the CLI for checkout-local, managed run and verified archive targets.
pub(crate) fn resolve(
    checkout: &Path,
    target: Option<&Path>,
    build_cli: impl FnOnce(&Path) -> String,
) -> String {
    let Some(target) = target else {
        return env!("CARGO_BIN_EXE_pg-spawnd").to_owned();
    };
    let checkout = absolute(checkout);
    let target = absolute(target);
    let binary = env!("CARGO_BIN_EXE_pg-spawnd");
    if target.starts_with(&checkout) || managed_run_target(&target, Path::new(binary)) {
        return env!("CARGO_BIN_EXE_pg-spawnd").to_owned();
    }
    #[cfg(target_os = "linux")]
    if let Some(binary) = archive_cli(&checkout, &target) {
        return binary;
    }
    // Cargo's uplifted target/debug executable can be replaced by another
    // checkout after Cargo releases its lock. Isolate fingerprints as well as
    // the executable, while keeping all extra build output in the shared cap.
    let hash = Sha256::digest(checkout.as_os_str().as_encoded_bytes());
    let key = format!("{hash:x}");
    build_cli(&target.join("cli-tests").join(&key[..16]))
}

/// The run pool leases a target exclusively and stamps it for its owning writer.
pub(crate) fn managed_run_target(target: &Path, binary: &Path) -> bool {
    pg_worker_core::cargo_run_target::is_managed_run_target(target)
        && absolute(binary).starts_with(absolute(target))
}

/// Select the CLI already extracted into this CI shard's namespace.
#[cfg(target_os = "linux")]
fn archive_cli(checkout: &Path, target: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;

    let root = PathBuf::from(std::env::var_os("RUST_ARCHIVE_ROOT")?);
    let shard = PathBuf::from(std::env::var_os("RUST_SHARD_DIR")?);
    if checkout != absolute(&root.join("workspace"))
        || target != absolute(&root.join("build/target"))
    {
        return None;
    }
    // The workflow mounts the per-shard directory under the fixed archive alias.
    // A matching path alone cannot establish that the active target is private.
    let mounted = target.metadata().ok()?;
    let original = shard.join("target").metadata().ok()?;
    if (mounted.dev(), mounted.ino()) != (original.dev(), original.ino()) {
        return None;
    }
    let binary = std::env::var_os("NEXTEST_BIN_EXE_pg-spawnd")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_pg-spawnd")));
    assert!(
        binary.is_file() && absolute(&binary).starts_with(target),
        "archive shard is missing its pg-spawnd executable: {}",
        binary.display()
    );
    Some(
        binary
            .into_os_string()
            .into_string()
            .expect("UTF-8 CLI path"),
    )
}

fn absolute(path: &Path) -> PathBuf {
    // Compare filesystem spellings on both sides: Windows canonicalization
    // resolves verbatim prefixes, case and short names for existing paths.
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    // A target need not exist yet. Canonicalize its existing ancestors, then
    // retain the missing suffix so it uses the same spelling as the checkout.
    let mut result = PathBuf::new();
    for component in std::env::current_dir().unwrap().join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => {
                result.push(other.as_os_str());
                if let Ok(canonical) = result.canonicalize() {
                    result = canonical;
                }
            }
        }
    }
    result
}

/// Build a checkout-owned executable with the fixture support used by Cargo's test binaries.
pub(crate) fn build(manifest: &Path, target: &Path, name: &str) -> String {
    let mut cargo = Command::new(env!("CARGO"));
    cargo
        .args(["build", "--quiet", "--manifest-path"])
        .arg(manifest)
        .arg("--target-dir")
        .arg(target)
        .args(["--bin", name]);
    if cfg!(target_os = "linux") && name == "pg-spawnd" {
        cargo.args(["--features", "pg-worker-core/test-support"]);
    }
    let output = cargo
        .output()
        .expect("build checkout's CLI for integration tests");
    assert!(
        output.status.success(),
        "CLI build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    target
        .join("debug")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
        .to_str()
        .unwrap()
        .to_owned()
}
