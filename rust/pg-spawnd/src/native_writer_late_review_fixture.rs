use super::*;

const FIXTURE_FINDING: &str =
    r"MED src/lib.rs:1 - fixture finding - ENTRY POINT src/lib.rs:1\nVERDICT: REQUEST_CHANGES";

pub(super) fn write_review_transport_fixture(
    cli: &Path,
    script: impl AsRef<str>,
) -> std::io::Result<()> {
    let route = r#"import json, sys
if sys.argv[sys.argv.index('--state') + 2] == 'route':
    print(json.dumps({'legs': [{'id': 'agy-gemini-4-hydrogen-high'}], 'skipped': []}))
    sys.exit(0)
"#;
    fs::write(cli, format!("{route}{}", script.as_ref()))
}

pub(super) fn check_review_resume_after_missing_client(
    host: &mut Host,
    base: &str,
    head: &str,
    cli: &Path,
) {
    let previous = json!({"head":base,"text":"HIGH src/lib.rs:1 - previous finding"});
    let diagnostic = "REVIEW run-missing FAIL client_missing /fixture/codex";
    write_review_transport_fixture(
        cli,
        format!("import json, sys\nprint(json.dumps(dict(run_id='run-missing', stderr_tail={diagnostic:?})))\nsys.exit(10)\n"),
    ).unwrap();
    let missing = host.review(head, Some(&previous)).unwrap();
    assert_eq!(missing["status"], "client_missing");
    assert_eq!(missing["reason"], diagnostic);

    write_review_transport_fixture(cli, r#"import json, pathlib, sys
argv = sys.argv
value = lambda flag: argv[argv.index(flag) + 1]
card = json.loads(value('--card'))
prompt = pathlib.Path(value('--prompt-file')).read_text()
assert 'HIGH src/lib.rs:1 - previous finding' in prompt, prompt
assert 'delta ' + card['diff_ref']['base'] + '..' + card['diff_ref']['head'] in prompt, prompt
print(json.dumps(dict(run_id='run-retry', status='completed', host='fixture-worker', head_sha=card['diff_ref']['head'], stdout_tail='VERDICT: REQUEST_CHANGES')))
"#.replace("VERDICT: REQUEST_CHANGES", FIXTURE_FINDING)).unwrap();
    let retried = host.review(head, Some(&previous)).unwrap();
    assert_eq!(retried["verdict"], "REQUEST_CHANGES", "{retried}");
}

pub(super) fn check_late_review_reuses_completed_run(host: &mut Host, head: &str, cli: &Path) {
    let run = host.state.join("runs/run-late");
    fs::create_dir_all(&run).unwrap();
    let record = run.join("record.json");
    let started = pg_worker_core::run::finalize::now().floor() as u64;
    let phase_budget = 600;
    let writer_record = fs::read(&host.record_path).unwrap();
    let mut writer: Value = serde_json::from_slice(&writer_record).unwrap();
    writer["review_deadline_unix"] = json!(started + phase_budget);
    fs::write(&host.record_path, writer.to_string()).unwrap();
    let mut receipt = json!({"run_id":"run-late","status":"running","started":started});
    fs::write(&record, receipt.to_string()).unwrap();
    write_review_transport_fixture(cli, format!("print({:?})\n", receipt.to_string())).unwrap();
    let args_path = host.state.join("late-review-argv");
    let original_cli = std::mem::take(&mut host.review_cli);
    host.review_cli = vec![
        "sh".into(),
        "-c".into(),
        "output=$1; shift; printf '%s\\n' \"$@\" > \"$output\"; exec \"$@\"".into(),
        "review-fixture".into(),
        args_path.to_string_lossy().into_owned(),
    ];
    host.review_cli.extend(original_cli.iter().cloned());
    let running = host.review(head, None).unwrap();
    host.review_cli = original_cli;
    let args = fs::read_to_string(args_path).unwrap();
    let wait: u64 = args
        .lines()
        .skip_while(|arg| *arg != "--wait")
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    assert!(wait > 0 && wait < phase_budget);
    assert_eq!(running["status"], "review_running");
    assert_eq!(running["run_id"], "run-late");
    assert_eq!(
        running["expected_end"].as_f64(),
        Some((started + 3600) as f64)
    );
    let pending = host.reviews.join(format!("late-review-{head}.json"));
    assert!(pending.is_file());
    assert!(!pending.with_extension("txt").exists());

    receipt["status"] = json!("completed");
    receipt["head_sha"] = json!(head);
    receipt["host"] = json!("fixture-worker");
    receipt["stdout_tail"] = json!("FILES READ: src/lib.rs\nVERDICT: ACCEPT\n");
    fs::write(&record, receipt.to_string()).unwrap();
    fs::remove_file(cli).unwrap();
    let reviewed = host.review(head, None).unwrap();
    assert_eq!(reviewed["run_id"], "run-late");
    assert_eq!(reviewed["verdict"], "ACCEPT");
    assert!(!pending.exists());
    let artifact = fs::read_to_string(pending.with_extension("txt")).unwrap();
    assert_eq!(
        artifact,
        format!("HEAD: {head}\nTESTS: none: reviewer supplied no test result\nFILES READ: src/lib.rs\nVERDICT: ACCEPT\n")
    );
    fs::write(&host.record_path, writer_record).unwrap();
}

pub(super) fn check_review_replaces_unreadable_run(host: &mut Host, head: &str, cli: &Path) {
    let pending = host.reviews.join(format!("late-review-{head}.json"));
    let run = host.state.join("runs/run-pruned/record.json");
    fs::create_dir_all(run.parent().unwrap()).unwrap();
    write_review_transport_fixture(cli, format!("import json\nprint(json.dumps(dict(run_id='run-replacement', status='completed', host='fixture-worker', head_sha={head:?}, stdout_tail='VERDICT: REQUEST_CHANGES')))\n")).unwrap();
    let replacement = fs::read_to_string(cli)
        .unwrap()
        .replace("VERDICT: REQUEST_CHANGES", FIXTURE_FINDING);
    fs::write(cli, replacement).unwrap();
    for corrupt in [false, true] {
        fs::write(&run, "corrupt record").unwrap();
        fs::write(
            &pending,
            json!({"head":head,"run_id":"run-pruned"}).to_string(),
        )
        .unwrap();
        if !corrupt {
            fs::remove_file(&run).unwrap();
        }
        let result = host.review(head, None).unwrap();
        assert_eq!(result["run_id"], "run-replacement");
        assert!(!pending.exists());
    }
}

pub(super) fn check_review_reads_fallback_seat_results(host: &mut Host, head: &str, cli: &Path) {
    for mode in [
        "accept",
        "request_changes",
        "duplicate",
        "excluded",
        "wrong_head",
        "incomplete",
        "short_replacement",
        "unwitnessed",
    ] {
        fs::write(host.state.join("review-mode"), mode).unwrap();
        write_review_transport_fixture(
            cli,
            r#"import json, pathlib, sys
assert '--seats' in sys.argv, sys.argv
value = lambda flag: sys.argv[sys.argv.index(flag) + 1]
head = json.loads(value('--card'))['diff_ref']['head']
mode = (pathlib.Path(value('--state')) / 'review-mode').read_text()
group = 'seats-' + 'e' * 32
def seat(run_id, identity, family):
    chosen = dict(id=identity, harness='opencode', family=family, tool_mode='tools')
    return dict(run_id=run_id, status='completed', role='review', exit_code=0,
                head_sha=head, host='fixture-worker', chosen_leg=chosen,
                served_family=family, served_model=family + '-fixture', witness_kind='response-side',
                plan=dict(legs=[chosen], review_seats=[chosen],
                          seat_coverage=[dict(seat_group=group, leg=identity, family=family,
                                              keeper_family=family, eligible_families=[family])]),
                stdout_tail='FILES READ: src/lib.rs:1\nHEAD: ' + head + '\nVERDICT: ACCEPT\n')
left = seat('run-deepseek', 'opencode-go-deepseek-v4-flash', 'deepseek')
right = seat('run-glm', 'opencode-go-glm-5.3-flash',
             {'duplicate':'deepseek', 'excluded':'openai'}.get(mode, 'zhipu'))
if mode == 'request_changes':
    right['stdout_tail'] = 'MED src/lib.rs:1 - fixture finding - ENTRY POINT src/main.rs:1\nVERDICT: REQUEST_CHANGES\n'
if mode == 'wrong_head':
    right['head_sha'] = '3' * 40
if mode == 'unwitnessed':
    right['served_family'] = right['served_model'] = 'unwitnessed'
print(json.dumps(dict(seat_group=group,
                      seats=[left] if mode == 'short_replacement' else [left, right],
                      replaced_run='run-smartseat',
                      status='completed', verdict='PASS', incomplete=mode == 'incomplete')))
"#,
        )
        .unwrap();
        let review = host.review(head, None);
        match mode {
            "accept" | "request_changes" | "unwitnessed" => {
                let review = review.unwrap();
                assert_eq!(
                    review["verdict"],
                    if mode == "request_changes" {
                        "REQUEST_CHANGES"
                    } else {
                        "ACCEPT"
                    },
                    "{review}",
                );
                let text = review["text"].as_str().unwrap();
                assert!(text.contains("src/lib.rs:1"), "{text}");
                assert!(review.to_string().contains("run-deepseek"), "{review}");
                assert!(review.to_string().contains("run-glm"), "{review}");
                if mode == "unwitnessed" {
                    assert_eq!(review["seats"][1]["witness_kind"], "unwitnessed");
                }
                if mode == "request_changes" {
                    assert!(
                        text.contains("MED src/lib.rs:1 - fixture finding"),
                        "{text}"
                    );
                }
            }
            _ => assert!(
                review.is_err() || review.unwrap()["verdict"] != "ACCEPT",
                "accepted invalid seat group: {mode}",
            ),
        }
    }
}

pub(super) fn check_review_refuses_an_unexpanded_prompt(host: &mut Host, head: &str, cli: &Path) {
    let old = std::mem::replace(
        &mut host.brief,
        "Plan item: plangraph:HOST-TEST-ITEM\nDone criteria: $done_criteria\n".into(),
    );
    write_review_transport_fixture(
        cli,
        "raise AssertionError('spawn must not see an unexpanded template')\n",
    )
    .unwrap();
    let error = host.review(head, None).unwrap_err();
    host.brief = old;
    assert!(error.contains("unexpanded"), "{error}");
}
