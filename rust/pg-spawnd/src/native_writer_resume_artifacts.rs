//! Rebind the writer's output declarations and keep its completed item report.
use crate::native_writer_host::outputs::{brief_sections, validate_inherited_status};
use serde_json::{json, Value};
use std::path::Path;

/// Quote a path for the existing brief directive parser.
fn directive_path(path: &Path) -> Result<String, String> {
    let path = path.to_str().ok_or("writer artifact path is not UTF-8")?;
    if path.contains(['\n', '\r']) || (path.contains('`') && path.contains('"')) {
        return Err("writer artifact path cannot be represented in the brief".into());
    }
    let quote = if path.contains('`') { '"' } else { '`' };
    Ok(format!("{quote}{path}{quote}"))
}

/// Keep the brief's prose and replace the output paths in its interpreted section.
fn rebind_brief(brief: &str, fields: &[(&str, &str)]) -> String {
    let (before, section, after) = brief_sections(brief);
    let mut rebound = before.to_owned();
    for line in section.split_inclusive('\n') {
        let field = line.trim().split_once(':').map(|(key, _)| key);
        if let Some((key, path)) = fields.iter().find(|(key, _)| Some(*key) == field) {
            rebound.push_str(&format!("{key}: {path}"));
            if line.ends_with('\n') {
                rebound.push('\n');
            }
        } else {
            rebound.push_str(line);
        }
    }
    rebound.push_str(after);
    rebound
}

/// Rebind both the authenticated launch request and its previously rendered manifest.
pub(super) fn relocate(
    request: &mut Value,
    record: &mut Value,
    prior: &Value,
    checkout: &Path,
    reviews: &Path,
    run: &Path,
) -> Result<Option<String>, String> {
    let status = reviews.join("status.txt");
    let slices = reviews.join("slices.json");
    let output = run.join("output");
    let status_field = directive_path(&status)?;
    let slices_field = directive_path(&slices)?;
    let output_field = directive_path(&output)?;
    let checkout_field = checkout.to_str().ok_or("worktree path is not UTF-8")?;
    let fields = [
        ("STATUS_FILE", status_field.as_str()),
        ("SLICES_FILE", slices_field.as_str()),
        ("OUTPUT_DIR", output_field.as_str()),
        ("WORKTREE", checkout_field),
    ];
    let raw = request["prompt"].as_str().ok_or("prompt missing")?;
    let prompt = pg_spawnd::batch_writer_brief::relocate_run(raw, checkout, &status_field)?
        .unwrap_or_else(|| rebind_brief(raw, &fields));
    request["prompt"] = json!(prompt);
    let card = request["card"]
        .as_object_mut()
        .ok_or("invalid writer card")?;
    card.insert("review_dir".into(), json!(reviews));
    for (key, path) in [
        ("writer_status_path", status),
        ("writer_slices_path", slices),
    ] {
        card.insert(key.into(), json!(path));
        record[key] = json!(path);
    }
    Ok(prior["manifest"]["brief"]
        .as_str()
        .map(|brief| rebind_brief(brief, &fields)))
}

/// Read the old report only from paths the source writer was allowed to use.
pub(super) fn status(prior: &Value, run: &Path) -> Result<Option<String>, String> {
    let Some(status) = prior["writer_status_path"].as_str() else {
        return Ok(None);
    };
    let cwd = Path::new(
        prior["cwd"]
            .as_str()
            .ok_or("source writer worktree missing")?,
    );
    let reviews = prior["review_dir"]
        .as_str()
        .map_or_else(|| cwd.join("reviews"), |value| cwd.join(value));
    validate_inherited_status(run, cwd, &reviews, status)?;
    // The host records absolute paths. Also support an older receipt with a relative path.
    crate::native_writer::status_contents(&json!({"writer_status_path":cwd.join(status)}))
}

/// A multi-item feeder payload keeps its typed keys and renders the new paths.
#[test]
fn typed_fresh_resume_rebinds_status_and_worktree() {
    let root = tempfile::tempdir().unwrap();
    let run = root.path();
    let checkout = run.join("new checkout");
    let reviews = run.join("new reviews");
    let payload = json!({
        "items":[
            {"key":"demo:ONE","title":"First","brief":"Why: first item"},
            {"key":"demo:TWO","title":"Second","brief":"Why: second item"}
        ],
        "run":{"name":"fixture","worktree":"old checkout","base":"fixture-base",
            "writer_family":"gpt","status_file":"old status","push":false,
            "review_cmd":"REVIEW: orchestrator","review_wait_seconds":20,
            "round_cap":5,"trailers":["Plan-Item: demo:ONE","Plan-Item: demo:TWO"]}
    });
    let mut request = json!({"prompt":format!("PLANGRAPH-BATCH-INPUT-V1\n{payload}"),"card":{}});
    let mut record = json!({});
    relocate(
        &mut request,
        &mut record,
        &Value::Null,
        &checkout,
        &reviews,
        run,
    )
    .unwrap();
    let prompt = request["prompt"].as_str().unwrap();
    let brief =
        pg_spawnd::batch_writer_brief::render_for_host(prompt, run, "fixture-host").unwrap();
    assert!(brief.contains("### demo:ONE | First") && brief.contains("### demo:TWO | Second"));
    assert!(brief.contains(&format!("WORKTREE: {}", checkout.display())));
    let status = reviews.join("status.txt");
    assert!(brief.contains(&format!("STATUS_FILE: `{}`", status.display())));
    assert_eq!(request["card"]["writer_status_path"], json!(status));
    assert_eq!(record["writer_status_path"], json!(status));
}
