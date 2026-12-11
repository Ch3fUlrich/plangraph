//! Bridge to the test-file discovery used by preflight.

use std::path::Path;

/// List or validate the test paths for a brief targeting a plangraph checkout.
pub fn run(args: &[String]) -> i32 {
    let [flag, root, args @ ..] = args else {
        return usage();
    };
    if flag != "--repo" || args.is_empty() {
        return usage();
    }
    let root = Path::new(root);
    let script = root.join("tools/preflight.py");
    match pg_worker_core::writer_families::python_command(Some(root))
        .arg(script)
        .arg("brief-tests")
        .args(args)
        .status()
    {
        Ok(status) => status.code().unwrap_or(2),
        Err(error) => {
            eprintln!("brief-tests: {error}");
            2
        }
    }
}

/// Explain the list and validation forms of the command.
fn usage() -> i32 {
    eprintln!("usage: plangraph brief-tests --repo CHECKOUT [--check LIST] -- FILE ...");
    2
}
