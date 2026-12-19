use std::fs;
use std::path::Path;
use std::process::{Command, Output};

/// Run the installed CLI shape with an isolated working directory and configuration.
fn spec(repo: &Path, args: &[&str]) -> Output {
    spec_command(repo, args).output().unwrap()
}

/// Prepare a CLI invocation so a fixture can supply its own Keeper endpoint.
fn spec_command(repo: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
    command
        .current_dir(repo)
        .env("PLANGRAPH_ENV_FILE", repo.join("isolated.env"))
        .args(["spec"])
        .args(args);
    command
}

/// Create a base commit in a private repository for staged spec files.
fn fixture_repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    for args in [
        ["init", "-q"].as_slice(),
        &["commit", "--allow-empty", "-qm", "base"],
    ] {
        assert!(Command::new("git")
            .envs([
                ("GIT_AUTHOR_NAME", "Fixture"),
                ("GIT_AUTHOR_EMAIL", "fixture@example.test"),
                ("GIT_COMMITTER_NAME", "Fixture"),
                ("GIT_COMMITTER_EMAIL", "fixture@example.test"),
            ])
            .current_dir(root)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    repo
}

/// Start a spec from one YAML item, preserving its link and identifying missing design inputs.
#[test]
fn spec_start_generates_rows_and_names_missing_inputs() {
    let repo = fixture_repo();
    let root = repo.path();
    let plan = "items:\n- id: SAMPLE\n  title: Keep the fixture\n  evidence_after_deploy: no deploy needed for the fixture\n  files: [src/lib.rs]\n  checks:\n  - test: 'cargo target fixture::keeps_input'\n    entry: src/lib.rs::keep_input\n    result: Input remains available\n    command: cargo test --test fixture keeps_input\n- id: DRAFT\n  title: Fill in the design\n";
    fs::write(root.join("plan.yaml"), plan).unwrap();
    let args = ["start", "demo:SAMPLE", ".", "plan.yaml"];
    for _ in 0..2 {
        let result = spec(root, &args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let markdown = fs::read_to_string(root.join("docs/specs/SAMPLE.md")).unwrap();
    let digest = pg_sha(plan);
    assert!(markdown.contains(&format!("plan.yaml#SAMPLE SHA-256 {digest}")));
    assert!(markdown.contains("X1. E1, changed. cargo target fixture::keeps_input"));
    let tree = fs::read_to_string(root.join("docs/specs/SAMPLE.tree.tsv")).unwrap();
    assert!(tree.contains("src/lib.rs\twrite\tyes\tE1\tpredicted"));
    let rendered = spec(root, &["render", "demo:SAMPLE"]);
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );

    let result = spec(root, &["start", "demo:DRAFT", ".", "plan.yaml"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let draft = fs::read_to_string(root.join("docs/specs/DRAFT.md")).unwrap();
    assert!(draft.contains("Name the files and entry points"));
    assert!(draft.contains("Name the checks and observable results"));
    assert!(!draft.contains("- X1."));
}

/// Link both references with one edit while preserving the existing multiline note.
#[test]
fn spec_start_links_keeper_references_without_replacing_the_note() {
    use serde_json::{json, Value};
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;

    let repo = fixture_repo();
    let root = repo.path();
    fs::write(
        root.join("plan.yaml"),
        "items: [{id: SAMPLE, title: Fixture}]\n",
    )
    .unwrap();
    let token_file = root.join("fixture-token");
    fs::write(&token_file, "fixture-token\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let responses = [
            (
                "GET /v1/snapshot?",
                json!({"head_seq": 43, "items": [
                    {"key": "demo:SAMPLE", "state": "open", "note": "line one\nplan_source: old.yaml#SAMPLE\nline two"}
                ]}),
            ),
            ("POST /v1/apply_ops?", json!({"applied": 1})),
        ];
        for (route, response) in responses {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            assert!(first.starts_with(route), "{first}");
            let mut length = 0;
            for header in reader
                .by_ref()
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
            {
                if let Some(value) = header.strip_prefix("Content-Length: ") {
                    length = value.parse::<usize>().unwrap();
                }
            }
            if route.starts_with("POST") {
                let mut request = vec![0; length];
                reader.read_exact(&mut request).unwrap();
                let request: Value = serde_json::from_slice(&request).unwrap();
                assert_eq!(
                    request,
                    json!({"base_seq": 43, "ops": [{"op": "edit", "key": "demo:SAMPLE", "fields": {
                        "design_ref": "docs/specs/SAMPLE.md",
                        "note": "line one\nline two\nplan_source: plan.yaml#SAMPLE"
                    }}]})
                );
            }
            let body = response.to_string();
            write!(reader.into_inner(),
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()).unwrap();
        }
    });
    let result = spec_command(root, &["start", "demo:SAMPLE", ".", "plan.yaml", "--link"])
        .env("PG_URL", format!("http://{address}"))
        .env("PG_TOKEN_FILE", token_file)
        .env("NO_PROXY", "*")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    server.join().unwrap();
}

/// Compute the digest independently over the exact plan document bytes.
fn pg_sha(plan: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(plan.as_bytes()))
}

const GOLDEN: [&str; 5] = [
    "FIX-ROUND-RESUME-THROUGH-SPAWNER",
    "LE-WRITER-RESPAWN-STARTS-FRESH-SESSION",
    "FLOW-SNAPSHOT-COLLECTOR",
    "LE-ATTEMPT-ROWS-MISSING-ON-MOST-SPAWN-PATHS",
    "LE-CI-FLAKE-ENTRY-REPLAY",
];

/// Resolve the repository holding the five approved historical spec fixtures.
fn fixture_root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

/// Render with a fresh run suffix and compare the packet across every role and round.
#[test]
fn spec_render_keeps_the_five_golden_packets_stable() {
    let tmp = tempfile::tempdir().unwrap();
    let findings = tmp.path().join("findings.txt");
    fs::write(&findings, "HIGH: fixture finding\n").unwrap();
    for key in GOLDEN {
        let first = spec(fixture_root(), &["render", key]);
        assert!(
            first.status.success(),
            "{key}: {}",
            String::from_utf8_lossy(&first.stderr)
        );
        let next = spec(
            fixture_root(),
            &[
                "render",
                key,
                "--round",
                "2",
                "--findings",
                findings.to_str().unwrap(),
            ],
        );
        assert!(
            next.status.success(),
            "{key}: {}",
            String::from_utf8_lossy(&next.stderr)
        );
        let first: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
        let next: serde_json::Value = serde_json::from_slice(&next.stdout).unwrap();
        let packet = first["item_packet"].as_str().unwrap();
        assert_eq!(next["item_packet"], packet);
        for (role, prefix) in [
            ("writer", "# Writer brief"),
            ("review", "# Review brief"),
            ("fix_round", "# Fix-round brief"),
        ] {
            for output in [&first, &next] {
                let brief = output[role].as_str().unwrap();
                let suffix = brief
                    .strip_prefix(prefix)
                    .unwrap()
                    .strip_prefix("\n\n")
                    .unwrap()
                    .strip_prefix(packet)
                    .unwrap();
                assert!(suffix.starts_with("## Run values\n\nBASE: "));
            }
            assert!(next[role]
                .as_str()
                .unwrap()
                .contains("ROUND: 2\n\n## Findings\n\nHIGH: fixture finding\n"));
        }
        assert_eq!(first["digests"], next["digests"]);
        for (kind, extension) in [("spec", "md"), ("card", "card.yaml"), ("tree", "tree.tsv")] {
            let content =
                fs::read_to_string(fixture_root().join(format!("docs/specs/{key}.{extension}")))
                    .unwrap();
            assert_eq!(first["digests"][kind], pg_sha(&content));
        }
    }
}

/// Name the offending row for duplicates, dangling links, uncovered pairs and bad digests.
#[test]
fn spec_render_rejects_invalid_rows_and_digests() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("docs/specs");
    fs::create_dir_all(&dir).unwrap();
    let key = GOLDEN[0];
    for ext in ["md", "tree.tsv", "card.yaml"] {
        let name = format!("{key}.{ext}");
        fs::write(
            dir.join(&name),
            fs::read(fixture_root().join("docs/specs").join(&name)).unwrap(),
        )
        .unwrap();
    }
    let spec_path = dir.join(format!("{key}.md"));
    let original = fs::read_to_string(&spec_path).unwrap();
    let tree_path = dir.join(format!("{key}.tree.tsv"));
    let tree = fs::read_to_string(&tree_path).unwrap();
    let card = fs::read_to_string(dir.join(format!("{key}.card.yaml"))).unwrap();
    let variants = [
        (original.replace("- E2.", "- E1."), "E1: duplicate row"),
        (
            original.replace("| I1 | E1 |", "| I1 | E99 |"),
            "I1: dangling link E99",
        ),
        (
            original.replace("| X1 |", "|  |"),
            "B1: uncovered pair B1/E1",
        ),
        (
            original.replace("| X1 |", "| X3 |"),
            "B1: uncovered pair B1/E1: X3",
        ),
        (
            original.replace("| B1 | E1 |", "| B1 | E1 E2 |"),
            "B1: uncovered pair B1/E2",
        ),
        (
            original.replace("| X1 |", "| judged: review the witness |"),
            "B1: judged criterion needs a reason, pass condition and evidence",
        ),
        (
            original.replace(
                "cargo target native_resume_route::",
                "cargo target native_resume_route:",
            ),
            "X1: malformed test id",
        ),
        (
            original.replace(&pg_sha(&tree), &"0".repeat(64)),
            "tree SHA-256: digest mismatch",
        ),
        (
            original.replace(&pg_sha(&card), &"0".repeat(64)),
            "card SHA-256: digest mismatch",
        ),
    ];
    for (broken, diagnostic) in variants {
        fs::write(&spec_path, broken).unwrap();
        let result = spec(tmp.path(), &["render", key]);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success() && stderr.contains(diagnostic),
            "expected {diagnostic}, got {stderr}"
        );
    }
    let broken_tree = tree.replacen("\tE1 E2\t", "\tE99\t", 1);
    fs::write(&tree_path, &broken_tree).unwrap();
    fs::write(
        &spec_path,
        original.replace(&pg_sha(&tree), &pg_sha(&broken_tree)),
    )
    .unwrap();
    let result = spec(tmp.path(), &["render", key]);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success()
            && stderr.contains("tree row 2")
            && stderr.contains("dangling link E99"),
        "{stderr}"
    );
}
