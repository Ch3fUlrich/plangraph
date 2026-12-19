use super::Host;
use serde_json::Value;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

/// Read the explicit output directives in the writer brief.
fn declarations(brief: &str) -> impl Iterator<Item = (&str, &str)> {
    brief_sections(brief).1.lines().filter_map(|line| {
        let (key, value) = line.trim().split_once(':')?;
        if !matches!(key, "STATUS_FILE" | "SLICES_FILE" | "OUTPUT_DIR") {
            return None;
        }
        let value = value.trim();
        let path = match value.chars().next() {
            Some(delimiter @ ('"' | '`')) => value[1..]
                .split_once(delimiter)
                .map_or("", |(path, _)| path),
            _ => value.split_whitespace().next().unwrap_or_default(),
        };
        Some((key, path))
    })
}

/// Locate the one Run values section interpreted by admission.
pub(super) fn brief_sections(brief: &str) -> (&str, &str, &str) {
    let fields = brief
        .rsplit_once("\n# Run values\n")
        .map(|(_, fields)| fields)
        .or_else(|| brief.strip_prefix("# Run values\n"));
    let Some(fields) = fields else {
        return ("", brief, "");
    };
    let split = fields.find("\n# ").unwrap_or(fields.len());
    (
        &brief[..brief.len() - fields.len()],
        &fields[..split],
        &fields[split..],
    )
}

/// Resolve an existing path or the nearest existing ancestor of a future output.
fn physical(path: &Path) -> io::Result<PathBuf> {
    let mut prefix = path;
    loop {
        match prefix.canonicalize() {
            Ok(resolved) => {
                return Ok(resolved.join(path.strip_prefix(prefix).expect("ancestor prefix")))
            }
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && matches!(prefix.symlink_metadata(), Err(missing) if missing.kind() == io::ErrorKind::NotFound) =>
            {
                prefix = prefix.parent().ok_or(error)?;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Resolve aliases of the admitted roots, then create the rest without following links.
fn create_under_roots(roots: &[&Path], path: &Path) -> io::Result<bool> {
    let canonical = roots
        .iter()
        .map(|root| root.canonicalize().ok())
        .collect::<Vec<_>>();
    let outer = roots
        .iter()
        .zip(&canonical)
        .filter_map(|(root, resolved)| {
            let resolved = resolved.as_deref()?;
            // A root inside another writable root must be opened from that outer root.
            // An independent alias for the inner root would skip those components.
            let nested = root.ancestors().skip(1).any(|ancestor| {
                roots.contains(&ancestor)
                    || ancestor.canonicalize().is_ok_and(|path| {
                        canonical
                            .iter()
                            .flatten()
                            .any(|root| path.starts_with(root))
                    })
            });
            (!nested).then_some(resolved)
        })
        .collect::<Vec<_>>();

    for prefix in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let Ok(resolved) = prefix.canonicalize() else {
            continue;
        };
        let Some(root) = outer
            .iter()
            .filter(|root| resolved.starts_with(root))
            .min_by_key(|root| root.components().count())
        else {
            continue;
        };
        if resolved != *root {
            return Err(io::Error::other("expected an alias of the writable root"));
        }
        let suffix = path.strip_prefix(prefix).map_err(io::Error::other)?;
        crate::native_writer_sandbox::create_directory(root, &root.join(suffix))?;
        return Ok(true);
    }
    if roots.iter().any(|root| path.starts_with(root)) {
        return Err(io::Error::other("writable root is unavailable"));
    }
    Ok(false)
}

impl Host {
    /// Prepare the review directory under its enclosing run or checkout when applicable.
    pub(super) fn prepare_reviews_directory(&self) -> Result<(), String> {
        let run = self.record_path.parent().ok_or("run directory missing")?;
        let prepare = || -> io::Result<()> {
            let reviews = std::path::absolute(&self.reviews)?;
            let cwd = std::path::absolute(&self.cwd)?;
            let run = std::path::absolute(run)?;
            if create_under_roots(&[&cwd, &run], &reviews)? {
                return Ok(());
            }
            // Only the review directory itself is granted in this supervisor-owned parent.
            let parent = reviews
                .parent()
                .ok_or_else(|| io::Error::other("review directory parent missing"))?;
            fs::create_dir_all(parent)?;
            crate::native_writer_sandbox::create_directory(parent, &reviews)
        };
        prepare().map_err(|error| format!("review directory: {error}"))
    }

    /// Refuse output declarations that resolve outside the roots granted to the run.
    pub(super) fn validate_outputs(&self, card: &Value) -> Result<(), String> {
        let run = self.record_path.parent().ok_or("run directory missing")?;
        let roots = [self.cwd.as_path(), self.reviews.as_path(), run]
            .into_iter()
            .map(physical)
            .collect::<io::Result<Vec<_>>>()
            .map_err(|error| format!("output_outside_run: {error}"))?;
        let explicit = ["writer_status_path", "writer_slices_path"]
            .into_iter()
            .filter_map(|key| card[key].as_str().map(|path| (key, path)));
        for (key, path) in declarations(&self.brief).chain(explicit) {
            validate_output_path(&self.cwd, key, path, &roots)?;
        }
        let output = self.output_directory();
        validate_output_path(&self.cwd, "OUTPUT_DIR", &output.to_string_lossy(), &roots)
    }

    /// Resolve the declared output directory, defaulting to the private run directory.
    pub(super) fn output_directory(&self) -> PathBuf {
        declarations(&self.brief)
            .find_map(|(key, path)| (key == "OUTPUT_DIR").then(|| self.cwd.join(path)))
            .unwrap_or_else(|| self.record_path.with_file_name("output"))
    }

    /// Create an output beneath one of the run's writable roots.
    pub(super) fn prepare_output_directory(&self, run: &Path, output: &Path) -> Result<(), String> {
        match create_under_roots(&[&self.cwd, run, &self.reviews], output) {
            Ok(true) => Ok(()),
            Ok(false) => Err("output_outside_run: OUTPUT_DIR".into()),
            Err(error) => Err(format!("output_directory: {error}")),
        }
    }
}

/// Keep declared paths inside the granted roots, including after resolving existing links.
pub(super) fn validate_output_path(
    cwd: &Path,
    key: &str,
    path: &str,
    roots: &[PathBuf],
) -> Result<(), String> {
    let refusal = || {
        format!(
            "output_outside_run: {key} {}",
            &path[..path.floor_char_boundary(256)]
        )
    };
    if path.is_empty()
        || path.len() > 4096
        || path.starts_with(['~', '$', '%'])
        || (!cfg!(windows) && path.contains('\\'))
    {
        return Err(refusal());
    }
    let path = Path::new(path);
    if path.components().any(|part| {
        matches!(part, Component::ParentDir)
            || matches!(part, Component::Normal(name) if [".git", ".codex", ".agents", ".aws"].iter().any(|blocked| name == *blocked))
    }) {
        return Err(refusal());
    }
    let resolved = physical(&cwd.join(path)).map_err(|_| refusal())?;
    if !roots
        .iter()
        .any(|root| resolved != *root && resolved.starts_with(root))
    {
        return Err(refusal());
    }
    Ok(())
}

/// Verify that an inherited status path still belongs to the ended run.
pub(super) fn validate_inherited_status(
    run: &Path,
    cwd: &Path,
    reviews: &Path,
    status: &str,
) -> Result<(), String> {
    let roots = [cwd, reviews, run]
        .map(physical)
        .into_iter()
        .collect::<io::Result<Vec<_>>>()
        .map_err(|error| format!("writer status roots: {error}"))?;
    validate_output_path(cwd, "STATUS_FILE", status, &roots)
}

/// Validate ordinary planner declarations against the actor's checkout before launch.
pub(crate) fn planner_output(brief: &str, cwd: &Path) -> Result<Option<PathBuf>, String> {
    let mut declarations = declarations(brief).peekable();
    if declarations.peek().is_none() {
        return Ok(None);
    }
    let root = physical(cwd).map_err(|error| format!("output_outside_run: {error}"))?;
    let mut output = None;
    for (key, value) in declarations {
        validate_output_path(cwd, key, value, std::slice::from_ref(&root))?;
        if key == "OUTPUT_DIR" {
            output = Some(cwd.join(value));
        }
    }
    Ok(output)
}

/// Copy a declared planner output while the checkout and its run receipt still exist.
pub(crate) fn finish_planner_output(record: &mut pg_worker_core::run::record::RunRecord) {
    let Some(output) = record.get("output_dir").and_then(Value::as_str) else {
        return;
    };
    let Some(cwd) = record.get("cwd").and_then(Value::as_str) else {
        return;
    };
    let Some(run) = record.path().parent() else {
        return;
    };
    let output = Path::new(output);
    let cwd = Path::new(cwd);
    let result = (|| {
        if record.get("survivors").is_some() {
            return Err("output may still be in use by surviving processes".into());
        }
        let root = physical(cwd).map_err(|error| error.to_string())?;
        validate_output_path(cwd, "OUTPUT_DIR", &output.to_string_lossy(), &[root])?;
        export(output, run, 0).map_err(|error| error.to_string())
    })();
    match result {
        Ok(Some(path)) => record.set("output_export", serde_json::json!(path)),
        Ok(None) => {}
        Err(error) => record.set("output_export_error", serde_json::json!(error)),
    }
}

/// Copy files from a finished writer's output directory into its retained run record directory.
pub(super) fn export(source: &Path, run: &Path, resume: u64) -> io::Result<Option<PathBuf>> {
    let meta = match source.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !meta.is_dir() {
        return Err(io::Error::other("output source is not a directory"));
    }
    let source = source.canonicalize()?;
    let run = run.canonicalize()?;
    if run.starts_with(&source) {
        return Err(io::Error::other("output source includes the run directory"));
    }
    let destination = if resume == 0 {
        run.join("output-export")
    } else {
        run.join(format!("output-export-{resume}"))
    };
    if let Ok(meta) = destination.symlink_metadata() {
        return if meta.is_dir() {
            Ok(Some(destination))
        } else {
            Err(io::Error::other("output destination is not a directory"))
        };
    }
    let staging = tempfile::Builder::new()
        .prefix(".output-export-")
        .tempdir_in(&run)?;
    let mut paths = vec![(source, staging.path().to_path_buf())];
    let mut files = 0;
    while let Some((source, target)) = paths.pop() {
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let target = target.join(entry.file_name());
            if kind.is_dir() {
                fs::create_dir(&target)?;
                paths.push((entry.path(), target));
            } else if kind.is_file() {
                let mut input = pg_spawnd::record_file::open_record(&entry.path())?;
                let mut output = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(target)?;
                io::copy(&mut input, &mut output)?;
                files += 1;
            } else {
                return Err(io::Error::other("output contains a link or special file"));
            }
        }
    }
    if files == 0 {
        return Ok(None);
    }
    match fs::rename(staging.path(), &destination) {
        Ok(()) => {}
        Err(_)
            if destination
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_dir()) => {}
        Err(error) => return Err(error),
    }
    Ok(Some(destination))
}

/// Reject empty, malformed, and oversized directives through planner admission.
#[test]
fn alpha_regression_invalid_output_directives_are_refused() {
    let cwd = tempfile::tempdir().unwrap();
    let long = "future/".repeat(20_000);
    for path in ["", "`unterminated", long.as_str()] {
        let error = planner_output(&format!("OUTPUT_DIR: {path}"), cwd.path()).unwrap_err();
        assert!(error.starts_with("output_outside_run: OUTPUT_DIR"));
        assert!(error.len() < 300);
    }
}
