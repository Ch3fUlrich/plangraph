//! Package call relationships and component properties from the reviewed commit.
use crate::fast_checks::replay::git;
use pg_ctx::nav::{connected, Pin};
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{self, Write};
use std::path::Path;

const MAX_SLICE: usize = 256 * 1024;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Properties {
    entry_points: Vec<String>,
    invariants: Vec<String>,
}

#[derive(Serialize)]
struct Slice<'a> {
    head: &'a str,
    index: &'a str,
    component: &'a str,
    slice: usize,
    rows: &'a [Value],
}

/// Write one JSON object per review slice, or report an unresolved commit or scope.
pub fn run(args: &[String]) -> i32 {
    match pack(args, io::stdout().lock()) {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!("review-pack: {reason}");
            2
        }
    }
}

/// Read graph and properties at the same head before emitting bounded JSON lines.
fn pack(args: &[String], mut output: impl Write) -> Result<(), String> {
    let [commit, index, component, paths @ ..] = args else {
        return Err("usage: plangraph review-pack HEAD INDEX_ID COMPONENT PATH...".into());
    };
    if paths.is_empty()
        || component.is_empty()
        || !component
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err("expected a component name and one or more repository paths".into());
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let pin = Pin {
        commit: commit.clone(),
        index_identity: index.clone(),
    };
    let graph = connected(&cwd, paths, &pin).map_err(|error| error.to_string())?;
    let root = git(&cwd, &["rev-parse", "--show-toplevel"])?;
    let property_path = format!("properties/{component}.toml");
    let source = git(
        Path::new(root.trim_end_matches(['\r', '\n'])),
        &["show", &format!("{}:{property_path}", graph.head)],
    )?;
    let properties: Properties =
        toml::from_str(&source).map_err(|error| format!("{property_path}: {error}"))?;
    if properties.entry_points.is_empty()
        || properties.invariants.is_empty()
        || properties
            .entry_points
            .iter()
            .chain(&properties.invariants)
            .any(|text| text.trim().is_empty())
    {
        return Err(format!(
            "{property_path}: expected nonempty entry points and invariants"
        ));
    }
    let rows: Vec<_> = properties
        .entry_points
        .into_iter()
        .map(|text| json!({"kind":"entry_point","source":property_path,"text":text}))
        .chain(
            properties
                .invariants
                .into_iter()
                .map(|text| json!({"kind":"property","source":property_path,"text":text})),
        )
        .chain(graph.rows)
        .collect();
    let mut slice = Slice {
        head: &graph.head,
        index,
        component,
        slice: 1,
        rows: &[],
    };
    let envelope = encoded_size(&Slice {
        slice: usize::MAX,
        ..slice
    })? + 1;
    let sizes = rows
        .iter()
        .map(encoded_size)
        .collect::<Result<Vec<_>, _>>()?;
    if sizes.iter().any(|size| envelope + size > MAX_SLICE) {
        return Err(format!(
            "one row in {component} exceeds the 256 KiB slice limit"
        ));
    }
    let mut start = 0;
    while start < rows.len() {
        let mut size = envelope;
        let mut end = start;
        while end < rows.len() && size + sizes[end] + usize::from(end > start) <= MAX_SLICE {
            size += sizes[end] + usize::from(end > start);
            end += 1;
        }
        slice.rows = &rows[start..end];
        serde_json::to_writer(&mut output, &slice).map_err(|e| e.to_string())?;
        writeln!(output).map_err(|e| e.to_string())?;
        slice.slice += 1;
        start = end;
    }
    Ok(())
}

/// Measure encoded bytes using the same serializer that writes the output.
fn encoded_size(value: &impl Serialize) -> Result<usize, String> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|error| error.to_string())
}
