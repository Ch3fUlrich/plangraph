use std::{env, fs};

/// CI uses the Rust verifier as the sole implementation of landing verification.
#[test]
fn landing_verification_has_one_entrypoint() {
    // Resolve from the crate's working directory when Cargo reuses a shared test binary.
    let root = env::current_dir().unwrap().join("../..");
    let workflow = fs::read_to_string(root.join(".github/workflows/tests.yml")).unwrap();
    assert!(workflow.contains("-- land-train go-verify --evidence"));

    assert!(
        !root
            .join("src/plangraph/prmgmt/decision.py")
            .try_exists()
            .unwrap(),
        "the legacy Python landing verifier still exists"
    );
}
