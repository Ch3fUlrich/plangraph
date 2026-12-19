mod release;
mod trace;
mod writer;

use super::*;
use crate::keeper_policy::refresh_preview::{shared_library, Python};

/// Exercise the scope, observation and daemon adapters in a single Keeper interpreter.
#[test]
fn scoped_preview_pages_only_current_eligible_keys_and_reuses_prefetch() {
    let command = crate::test_python::command();
    let interpreter = PathBuf::from(command.get_program());
    let py = Python::new(&shared_library(&interpreter).unwrap(), &interpreter).unwrap();
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src");
    py.module("sys")
        .unwrap()
        .attr("path")
        .unwrap()
        .method(
            "insert",
            &[
                &py.int(0).unwrap(),
                &py.text(sources.to_str().unwrap()).unwrap(),
            ],
        )
        .unwrap();
    let builtins = py.module("builtins").unwrap();
    let none = builtins.attr("None").unwrap();
    let yes = builtins.attr("True").unwrap();
    let no = builtins.attr("False").unwrap();
    let namespace = py.module("types").unwrap().attr("SimpleNamespace").unwrap();
    let session = Session {
        py: &py,
        server: namespace.call(&[], &[]).unwrap(),
        refresh: namespace.call(&[], &[]).unwrap(),
        none,
        no,
    };
    let view = namespace.call(&[], &[]).unwrap();
    let mut scope = Selection {
        keys: (0..28).map(|n| format!("demo:{n:02}")).collect(),
        pins: BTreeMap::new(),
        candidate_ms: 0,
        fetch_ms: 0,
    };
    scope
        .keys
        .extend(["demo:GOAL", "demo:OPERATOR", "peer:LANE"].map(str::to_owned));
    let rows = py.dict().unwrap();
    let json_module = py.module("json").unwrap();
    for key in scope
        .keys
        .iter()
        .chain(["demo:UNRELATED".to_owned()].iter())
    {
        let mut row = json!({"key": key, "kind": "lane", "project": "demo", "state": "open"});
        match key.as_str() {
            "demo:GOAL" => row["kind"] = json!("goal"),
            "demo:OPERATOR" => row["kind"] = json!("operator_task"),
            "peer:LANE" => row["project"] = json!("peer"),
            _ => {}
        }
        if key == "demo:27" {
            row["state"] = json!("done");
        }
        let row = json_module
            .method("loads", &[&py.text(&row.to_string()).unwrap()])
            .unwrap();
        rows.method("__setitem__", &[&py.text(key).unwrap(), &row])
            .unwrap();
    }
    scope.keys.insert("demo:DELETED".into());
    view.set("_item", &rows.attr("get").unwrap()).unwrap();
    view.set(
        "AUTO_STATES",
        &json_module
            .method("loads", &[&py.text("[\"open\"]").unwrap()])
            .unwrap(),
    )
    .unwrap();
    let project = py.text("demo").unwrap();
    let get = |project, after| {
        scope.bind_page(&session, &view, project, after).unwrap();
        let page = view
            .method(
                "_auto_merge_candidates",
                &[project, after, &py.int(25).unwrap()],
            )
            .unwrap();
        page.decode_json::<Vec<serde_json::Value>>().unwrap()
    };
    assert_eq!(get(&project, &session.none).len(), PAGE_SIZE + 1);
    let after = py.text("demo:24").unwrap();
    let keys = |rows: Vec<serde_json::Value>| {
        rows.iter()
            .map(|row| row["key"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(get(&project, &after)), ["demo:25", "demo:26"]);
    assert_eq!(
        keys(get(&session.none, &after)),
        ["demo:25", "demo:26", "peer:LANE"]
    );
    assert_eq!(
        keys(get(&py.text("peer").unwrap(), &session.none)),
        ["peer:LANE"]
    );

    let observed = py.dict().unwrap();
    observed.method("__setitem__", &[&project, &yes]).unwrap();
    let fallback = py.select_page(&session.no).unwrap();
    let callback = py.cached_fetch(&fallback, &observed).unwrap();
    assert!(callback
        .call(&[&session.none, &project], &[])
        .unwrap()
        .truth()
        .unwrap());
    assert!(!callback
        .call(&[&session.none, &py.text("peer").unwrap()], &[])
        .unwrap()
        .truth()
        .unwrap());

    let sha = py.text("commit").unwrap();
    let reference = py.text("origin/main").unwrap();
    let identity = py.arguments(&[&project, &sha, &reference]).unwrap();
    observed.method("__setitem__", &[&identity, &yes]).unwrap();
    let callback = py.batch_lookup(&fallback, &observed).unwrap();
    assert!(callback
        .call(&[&project, &sha, &reference], &[])
        .unwrap()
        .truth()
        .unwrap());
    assert!(!callback
        .call(&[&project, &sha, &py.text("origin/other").unwrap()], &[])
        .unwrap()
        .truth()
        .unwrap());

    let scan = namespace.call(&[], &[]).unwrap();
    let original = py
        .module("unittest.mock")
        .unwrap()
        .method("Mock", &[])
        .unwrap();
    scan.set("_warm_merge_candidates", &original).unwrap();
    exercise_batch_observations(&py, &scan, &original);
    prepare_and_settle_real_refs(&py, &session, &namespace.call(&[], &[]).unwrap());
    release::exercise_host_sync_close(&py);
    trace::exercise_caught_worker_trace(&py);
    writer::exercise_native_control(&py);
    super::super::python::budget_test::exercise_cold_scheduled_refresh(&py);
}

fn prepare_and_settle_real_refs(py: &Python, session: &Session<'_>, scan: &Object<'_>) {
    let root = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = pg_worker_core::git_test_support::command(root.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-qb", "main"]);
    git(&["commit", "--allow-empty", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&[
        "commit",
        "--allow-empty",
        "-qm",
        "work\n\nPlan-Item: demo:NEW",
    ]);
    let tip = git(&["rev-parse", "HEAD"]);
    let config = py
        .json(&json!({"demo": root.path(), "alias": root.path()}))
        .unwrap();
    let adapter = py
        .module("plangraph.keeper.evidence_git")
        .unwrap()
        .method("GitAdapter", &[&config])
        .unwrap();
    scan.set("_adapter", &py.select_page(&adapter).unwrap())
        .unwrap();
    let rows = py
        .json(&json!({"demo:NEW": {}, "demo:WAIT": {}, "demo:UNRELATED": {}}))
        .unwrap();
    scan.set("_deploy_inputs", &rows).unwrap();
    let fetch = py
        .module("unittest.mock")
        .unwrap()
        .attr("Mock")
        .unwrap()
        .call(
            &[],
            &[(
                "return_value",
                &py.module("builtins").unwrap().attr("True").unwrap(),
            )],
        )
        .unwrap();
    scan.set("_refresh_merged_default_ref", &fetch).unwrap();
    let candidates = py
        .json(&json!([
            ["demo:NEW", "demo"],
            ["demo:WAIT", "demo"],
            ["demo:UNRELATED", "demo"]
        ]))
        .unwrap();
    session
        .refresh
        .set(
            "_read_candidates",
            &py.snapshot(&[&candidates, scan]).unwrap(),
        )
        .unwrap();
    let path = root.path().join("scope.json");
    let ledger = Ledger::read(&path).unwrap();
    let options = Options {
        project: "demo".into(),
        store: root.path().join("keeper.json"),
        python: None,
        cursors: BTreeMap::from([
            ("demo".into(), base.clone()),
            ("alias".into(), base.clone()),
            ("removed".into(), base),
        ]),
        retry_keys: BTreeSet::from(["demo:WAIT".into()]),
        full: false,
        cursor_state: None,
    };
    let selection = Selection::prepare(session, &options, Some(&ledger)).unwrap();
    assert_eq!(
        fetch
            .attr("call_count")
            .unwrap()
            .decode_json::<usize>()
            .unwrap(),
        1
    );
    let pinned = session.refresh.method("_read_candidates", &[]).unwrap();
    assert_eq!(
        pinned
            .tuple_at(0)
            .unwrap()
            .decode_json::<serde_json::Value>()
            .unwrap(),
        json!([["demo:NEW", "demo"], ["demo:WAIT", "demo"]])
    );
    assert_eq!(
        scan.attr("_deploy_inputs")
            .unwrap()
            .decode_json::<serde_json::Value>()
            .unwrap(),
        json!({"demo:NEW":{},"demo:WAIT":{}})
    );
    let bundle = py
        .json(&json!({"_warmed":{"demo":{"target":tip},"alias":{"target":tip}}}))
        .unwrap();
    session.refresh.set("_bundle", &bundle).unwrap();
    selection.verify(session).unwrap();
    selection
        .settle_applied(&ledger, &path, &BTreeSet::from(["demo:NEW".into()]))
        .unwrap();
    let latest = Ledger::read(&path).unwrap();
    assert_eq!(latest.repositories()["alias"].tip, tip);
    assert_eq!(
        latest.repositories()["demo"].unresolved,
        BTreeSet::from(["demo:WAIT".into()])
    );
    session.server.set("store", scan).unwrap();
    let full = py
        .json(&json!({"_warmed":{
            "demo":{"target":tip,"commits":{"NEW":[]}},
            "alias":{"target":tip,"commits":{}}
        }}))
        .unwrap();
    settle_full(
        session,
        &full,
        &latest,
        &path,
        &BTreeSet::from(["demo:NEW".into(), "demo:HINT".into(), "demo:WAIT".into()]),
        &BTreeSet::new(),
    )
    .unwrap();
    let latest = Ledger::read(&path).unwrap();
    assert_eq!(
        latest.repositories()["demo"].unresolved,
        BTreeSet::from(["demo:HINT".into(), "demo:NEW".into(), "demo:WAIT".into()])
    );
    assert_eq!(
        latest.repositories()["alias"].unresolved,
        BTreeSet::from(["demo:HINT".into(), "demo:WAIT".into()])
    );
    git(&["commit", "--allow-empty", "-qm", "advance"]);
    let changed = Selection::prepare(
        session,
        &Options {
            cursors: BTreeMap::from([("demo".into(), tip)]),
            ..options
        },
        Some(&latest),
    )
    .unwrap();
    assert!(changed.verify(session).is_err());
}

/// Verify that a detached generation can seed a batch of deployment observations.
fn exercise_batch_observations(py: &Python, scan: &Object<'_>, original: &Object<'_>) {
    let root = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = pg_worker_core::git_test_support::command(root.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-qb", "main"]);
    std::fs::write(root.path().join("delivery.md"), "delivery").unwrap();
    git(&["add", "delivery.md"]);
    git(&["commit", "-qm", "work\n\nPlan-Item: demo:A"]);
    let head = git(&["rev-parse", "HEAD"]);
    let git_cfg = py.json(&json!({"demo":root.path()})).unwrap();
    let git_adapter = py
        .module("plangraph.keeper.evidence_git")
        .unwrap()
        .method("GitAdapter", &[&git_cfg])
        .unwrap();
    let ci_cfg = py.json(&json!({"demo":"none"})).unwrap();
    let ci = py
        .module("plangraph.keeper.evidence_ci")
        .unwrap()
        .method("CIAdapter", &[&ci_cfg])
        .unwrap();
    scan.set("_adapter", &py.select_page(&ci).unwrap()).unwrap();
    scan.set("_landings", &py.dict().unwrap()).unwrap();
    scan.set("_LANDING_MISS_S", &py.int(600).unwrap()).unwrap();
    scan.set("now", &py.select_page(&py.int(1).unwrap()).unwrap())
        .unwrap();
    scan.set(
        "_deploy_inputs",
        &py.json(&json!({"demo:A":{"note":"","description":"ordinary"}}))
            .unwrap(),
    )
    .unwrap();
    let item = json!({"sha":head,"subject":"work"});
    let index = py
        .json(&json!({"target":head,"merged_history":{&head:[[],&item]},
        "trailed":{&head:["demo:A"]},"commits":{"demo:A":[&item]},"order":{&head:0}}))
        .unwrap();
    let candidates = py.json(&json!([["demo:A", "demo"]])).unwrap();
    let project = py.text("demo").unwrap();
    let clock = py.module("time").unwrap().attr("monotonic").unwrap();
    let timing = py
        .module("plangraph.keeper.timing")
        .unwrap()
        .method(
            "MergeRefreshTiming",
            &[&clock.call(&[], &[]).unwrap(), &clock],
        )
        .unwrap();
    let active = timing.method("active", &[]).unwrap();
    py.with(&active, |_| {
        let empty = py.module("builtins")?.method("list", &[])?;
        let snapshot = py.snapshot(&[&empty, scan])?;
        py.batch_snapshot(&snapshot)?.call(&[], &[])?;
        scan.attr("_warm_merge_candidates")?.call(
            &[
                &git_adapter,
                &project,
                &index,
                &candidates,
                &py.dict().unwrap(),
            ],
            &[],
        )
    })
    .unwrap();
    let args = original.attr("call_args").unwrap().tuple_at(0).unwrap();
    let prior = args.tuple_at(4).unwrap();
    let key = py
        .arguments(&[&project, &py.text("demo:A").unwrap()])
        .unwrap();
    let result: serde_json::Value = prior
        .method("__getitem__", &[&key])
        .unwrap()
        .decode_json()
        .unwrap();
    assert_eq!(result["changes"], json!([["A", "delivery.md"]]));
    let stage = timing
        .attr("elapsed")
        .unwrap()
        .decode_json::<serde_json::Value>()
        .unwrap();
    assert!(stage["merged_pr_for"].as_f64().unwrap() > 0.0);
}
