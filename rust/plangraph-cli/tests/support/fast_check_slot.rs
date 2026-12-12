use pg_worker_core::{
    cargo_build_target::PIN_ENV,
    cargo_cache::{try_exclusive_lease, ExclusiveLease},
    cargo_pool::{pool_slots, DEFAULT_POOL_SLOTS},
    executable_test_support::write_script,
    git_test_support,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

pub const PACKAGES: [&str; 4] = ["pg-jail", "reuse-leaf", "reuse-user", "reuse-control"];
const LEAF_SOURCE: &str = "rust/reuse-leaf/src/lib.rs";
const TOOLCHAIN: &str = include_str!("../../../../rust-toolchain.toml");
const STUBS: &[&str] = &[
    "tools/check_file_size.py",
    "tools/check_new_code_lang.py",
    "tools/check_changelog_docs.py",
    "tools/ci_commit_gate.py",
];

pub struct Fixture {
    pub cli: PathBuf,
    root: PathBuf,
    tool_bin: PathBuf,
    path: std::ffi::OsString,
}

pub struct Arm {
    pub name: &'static str,
    pub repo: PathBuf,
    pub source: PathBuf,
    pub primary: PathBuf,
    pub state: PathBuf,
    pub base: String,
    pub a: String,
    pub b: String,
    _other_slots: Vec<ExclusiveLease>,
}

impl Fixture {
    pub fn new(root: &Path, cli: PathBuf) -> Self {
        let tool_bin = directory("PG_X0_TOOLCHAIN_BIN");
        for path in ["home", "cargo-home", "tmp", "bin"] {
            fs::create_dir(root.join(path)).unwrap();
        }
        for ancestor in root.ancestors() {
            for config in [".cargo/config", ".cargo/config.toml"] {
                let path = ancestor.join(config);
                assert!(!path.exists(), "ambient Cargo configuration at {path:?}");
            }
        }

        // Only the Python test-environment probe is intercepted. Python still runs
        // the committed selector and each fixture gate through the stock CLI.
        write_script(
            &root.join("bin"),
            "python3",
            r#"#!/usr/bin/python3
import os
import sys
if sys.argv[1:2] == ['-m']:
    assert sys.argv[1:] == ['-m', 'pytest', '-q', 'tests/test_spawner_import_guard.py']
else:
    os.execv(sys.executable, [sys.executable, '-I', *sys.argv[1:]])
"#,
        );
        let system = [Path::new("/usr/bin"), Path::new("/bin")];
        let bin = root.join("bin");
        let path = env::join_paths([tool_bin.as_path(), &bin].into_iter().chain(system)).unwrap();
        Self {
            cli,
            root: root.into(),
            tool_bin,
            path,
        }
    }

    pub fn command(&self, repo: &Path, program: &Path) -> Command {
        let mut command = Command::new(program);
        command.env_clear();
        git_test_support::configure(&mut command, repo);
        command
            .env("HOME", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("PATH", &self.path)
            .env("LC_ALL", "C")
            .env("CARGO_HOME", self.root.join("cargo-home"))
            .env("CARGO_BUILD_JOBS", "1")
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TERM_COLOR", "never")
            .env("CARGO_TERM_VERBOSE", "true")
            .env("CARGO_LOG", "cargo::compiler::fingerprint=trace")
            .env("RUSTC", self.tool_bin.join("rustc"))
            .env("RUSTDOC", self.tool_bin.join("rustdoc"))
            .env("PLANGRAPH_SCCACHE", self.root.join("absent-sccache"))
            .env("PLANGRAPH_CARGO_TARGET_CAP_GB", "32")
            .env("PG_FAST_CHECK_SLOT_WAIT_S", "0");
        command
    }

    pub fn toolchain(&self) -> Value {
        let config: toml::Value = TOOLCHAIN.parse().unwrap();
        let pinned = config["toolchain"]["channel"].as_str().unwrap();
        let mut result = serde_json::Map::new();
        for (program, flag) in [
            ("cargo", "-vV"),
            ("rustc", "-vV"),
            ("rustdoc", "--version"),
            ("rustfmt", "--version"),
            ("cargo-clippy", "--version"),
        ] {
            let path = self.tool_bin.join(program);
            assert_eq!(path.canonicalize().unwrap(), path);
            let output = self.command(&self.root, &path).arg(flag).output().unwrap();
            let version = command_output(&output).trim_end();
            if matches!(program, "cargo" | "rustc" | "rustdoc") {
                assert_eq!(version.split_whitespace().nth(1), Some(pinned));
            }
            result.insert(program.into(), json!({"path": path, "version": version}));
        }
        json!(result)
    }

    pub fn arm(&self, name: &'static str) -> Arm {
        let root = self.root.join(name);
        let repo = root.join("repo");
        let primary = root.join("cache/cargo-target");
        fs::create_dir_all(&repo).unwrap();
        let init = ["init", "-q", "--template=", "--object-format=sha1"];
        git(&repo, &init);
        populate(&repo);
        let lock = self
            .command(&repo.join("rust"), &self.tool_bin.join("cargo"))
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap();
        command_output(&lock);
        let base = commit(&repo, "base");
        leaf(&repo, 2);
        let a = commit(&repo, "A");
        leaf(&repo, 3);
        let b = commit(&repo, "B");
        for (old, new) in [(&base, &a), (&a, &b)] {
            assert_eq!(git(&repo, &["rev-parse", &format!("{new}^")]), *old);
            assert_eq!(git(&repo, &["diff", "--name-only", old, new]), LEAF_SOURCE);
        }
        git(&repo, &["checkout", "--detach", &a]);
        // The ordinary pool prefers an idle nonzero slot. Reserve those empty
        // private paths so both rounds exercise the real index-0 shared lease.
        let other_slots = pool_slots(&primary, DEFAULT_POOL_SLOTS)
            .unwrap()
            .into_iter()
            .skip(1)
            .map(|slot| {
                fs::create_dir_all(slot.parent().unwrap()).unwrap();
                try_exclusive_lease(&slot).unwrap().unwrap()
            })
            .collect();
        assert!(!primary.exists(), "the first sample must start cold");
        Arm {
            name,
            repo,
            primary,
            source: root.join("linked"),
            state: root.join("state"),
            base,
            a,
            b,
            _other_slots: other_slots,
        }
    }
}

impl Arm {
    pub fn trees(&self) -> [String; 3] {
        [&self.base, &self.a, &self.b]
            .map(|head| git(&self.repo, &["rev-parse", &format!("{head}^{{tree}}")]))
    }
}

fn populate(root: &Path) {
    let members = serde_json::to_string(&PACKAGES).unwrap();
    let workspace = format!("[workspace]\nresolver = \"2\"\nmembers = {members}\nexclude = [\"worker\", \"spikes/temporal-spike\"]\n");
    write(&root.join("rust/Cargo.toml"), workspace);
    write(&root.join("rust-toolchain.toml"), TOOLCHAIN);
    for package in PACKAGES {
        package_manifest(&root.join("rust").join(package), package);
    }
    let standalone = [
        ("worker", "pg-worker"),
        ("spikes/temporal-spike", "temporal-spike"),
    ];
    for (path, package) in standalone {
        let crate_root = root.join("rust").join(path);
        package_manifest(&crate_root, package);
        write(&crate_root.join("src/lib.rs"), "pub fn fixture() {}\n");
    }
    leaf(root, 1);
    write(&root.join("rust/pg-jail/src/main.rs"), "fn main() {}\n");
    let user = "pub fn value() -> u8 {\n    reuse_leaf::value()\n}\n";
    write(&root.join("rust/reuse-user/src/lib.rs"), user);
    let control = r#"#[test]
fn independent_control_ran() {
    assert_eq!(std::env::var("CARGO_INCREMENTAL").unwrap(), "{INCREMENTAL}");
}
"#;
    let flag = pg_worker_core::rust_build::RustBuild::current().incremental_flag();
    write(
        &root.join("rust/reuse-control/src/lib.rs"),
        control.replace("{INCREMENTAL}", flag),
    );
    write(&root.join("tools/ci_select.py"), format!(
        "import sys\nassert sys.argv[1:] == ['select', '--files', '{LEAF_SOURCE}']\nprint('rust=true\\nfull=true')\n"
    ));
    for path in STUBS {
        write(&root.join(path), "");
    }
    let probe = format!(
        r#"
import json
import os
import subprocess

print('X0 ' + json.dumps({{
    'cwd': os.getcwd(),
    'head': subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip(),
    'target': os.environ['CARGO_TARGET_DIR'],
    'build_dir': os.environ['CARGO_BUILD_BUILD_DIR'],
    'pin': json.loads(os.environ['{PIN_ENV}']),
    'incremental': os.environ['CARGO_INCREMENTAL'],
    'wrappers': {{key: val for key, val in os.environ.items() if 'WRAPPER' in key}},
}}))
"#
    );
    write(&root.join("tools/split/scrub_check.py"), probe);
}

fn package_manifest(root: &Path, name: &str) {
    let dependency = if name == "reuse-user" {
        "\n[dependencies]\nreuse-leaf = { path = \"../reuse-leaf\" }\n"
    } else {
        ""
    };
    let text = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{dependency}"
    );
    write(&root.join("Cargo.toml"), text);
}

fn leaf(root: &Path, value: u8) {
    let body = format!("pub fn value() -> u8 {{\n    {value}\n}}\n");
    write(&root.join(LEAF_SOURCE), body);
}

fn commit(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", message]);
    git(root, &["rev-parse", "HEAD"])
}

pub fn git(root: &Path, args: &[&str]) -> String {
    let mut command = Command::new("/usr/bin/git");
    command.env_clear().env("PATH", "/usr/bin:/bin");
    git_test_support::configure(&mut command, root);
    let output = command
        .env("LC_ALL", "C")
        .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
        .args(args)
        .output()
        .unwrap();
    command_output(&output).trim_end().into()
}

pub fn command_output(output: &Output) -> &str {
    assert!(
        output.status.success(),
        "{}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::str::from_utf8(&output.stdout).unwrap()
}

pub fn directory(name: &str) -> PathBuf {
    let path = PathBuf::from(env::var_os(name).unwrap_or_else(|| panic!("set {name}")));
    assert!(path.is_absolute() && path.is_dir(), "{name}: {path:?}");
    path.canonicalize().unwrap()
}

pub fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub fn write(path: &Path, content: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}
