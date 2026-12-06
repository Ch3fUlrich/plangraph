use super::*;

pub(crate) struct TempDir(pub PathBuf);
impl TempDir {
    pub(crate) fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "og-claude-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A Claude project directory for `cwd` with one transcript and the given memory files.
pub(crate) fn project(root: &Path, cwd: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = root.join(encode(cwd));
    fs::create_dir_all(dir.join("memory")).unwrap();
    let first = serde_json::json!({"type":"custom-title","customTitle":"x"});
    let second = serde_json::json!({"type":"user","cwd":cwd});
    fs::write(dir.join("a.jsonl"), format!("{first}\n{second}\n")).unwrap();
    for (name, text) in files {
        fs::write(dir.join("memory").join(name), text).unwrap();
    }
    dir
}

#[test]
fn encode_matches_claude_directory_names() {
    assert_eq!(encode("/srv/code/notes-data"), "-srv-code-notes-data");
    assert_eq!(encode("C:\\Users\\u\\Code\\x.y"), "C--Users-u-Code-x-y");
}
#[test]
fn slug_comes_from_the_launch_directory_and_home_is_global() {
    assert_eq!(slug_for("/srv/code/AutoOS/", "/srv"), Some("autoos".into()));
    assert_eq!(
        slug_for("C:\\Users\\u\\Code\\great-wiki", ""),
        Some("great-wiki".into())
    );
    assert_eq!(slug_for("/srv/", "/srv"), Some("global".into()));
    assert_eq!(
        slug_for("C:\\Users\\U", "c:\\users\\u\\"),
        Some("global".into())
    );
    assert_eq!(
        slug_for("E:\\profiles\\X\\", "e:/profiles/x"),
        Some("global".into())
    );
    assert_eq!(slug_for("/", ""), None);
}
#[test]
fn project_slug_needs_a_cwd_that_encodes_to_the_directory() {
    let root = TempDir::new("slug");
    let dir = project(&root.0, "/srv/code/notes-data", &[]);
    assert_eq!(project_slug(&dir, "/srv"), Some("notes-data".into()));
    // A later cwd (a worktree) never renames the project.
    let moved = serde_json::json!({"cwd":"/srv/code/notes-data/.claude/worktrees/w"});
    fs::write(dir.join("0.jsonl"), format!("{moved}\n")).unwrap();
    assert_eq!(project_slug(&dir, "/srv"), Some("notes-data".into()));
    let orphan = root.0.join("-srv-code-gone");
    fs::create_dir_all(&orphan).unwrap();
    assert_eq!(project_slug(&orphan, "/srv"), None);
}
#[test]
fn memory_dirs_and_files_exclude_the_index_and_non_markdown() {
    let root = TempDir::new("files");
    project(
        &root.0,
        "/srv/code/b",
        &[
            ("MEMORY.md", "- index"),
            ("z.md", "z"),
            ("a.md", "a"),
            ("notes.txt", "n"),
        ],
    );
    project(&root.0, "/srv/code/a", &[]);
    fs::create_dir_all(root.0.join("-srv-code-nomemory")).unwrap();
    let dirs = memory_dirs(&root.0, "/srv").unwrap();
    let names: Vec<_> = dirs.iter().map(|d| d.dir_name.as_str()).collect();
    assert_eq!(names, ["-srv-code-a", "-srv-code-b"]);
    assert_eq!(dirs[1].project.as_deref(), Some("b"));
    let (files, excluded) = memory_files(&dirs[1].path).unwrap();
    let names: Vec<_> = files.iter().map(|f| f.0.as_str()).collect();
    assert_eq!(names, ["a.md", "z.md"]);
    assert_eq!(excluded, ["MEMORY.md", "notes.txt"]);
}
#[cfg(unix)]
#[test]
fn symlinked_memory_dirs_and_files_are_excluded_not_read() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new("symlink");
    let outside = root.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.md"), "---\ntype: user\n---\nsecret\n").unwrap();

    let linked = root.0.join(encode("/srv/code/linked"));
    fs::create_dir_all(&linked).unwrap();
    symlink(&outside, linked.join("memory")).unwrap();

    let real = project(&root.0, "/srv/code/real", &[]);
    symlink(
        outside.join("secret.md"),
        real.join("memory").join("link.md"),
    )
    .unwrap();

    let dirs = memory_dirs(&root.0, "/srv").unwrap();
    let names: Vec<_> = dirs.iter().map(|d| d.dir_name.as_str()).collect();
    assert_eq!(
        names,
        ["-srv-code-real"],
        "a symlinked memory dir is skipped"
    );
    let (files, excluded) = memory_files(&dirs[0].path).unwrap();
    assert!(files.is_empty(), "a symlinked file was read: {files:?}");
    assert_eq!(excluded, ["link.md"]);
}
#[test]
fn oversized_files_are_read_only_past_the_limit() {
    let root = TempDir::new("big");
    let big = "x".repeat(MAX_FILE_BYTES + 100);
    let dir = project(&root.0, "/srv/code/big", &[("big.md", &big)]);
    let (files, _) = memory_files(&dir.join("memory")).unwrap();
    assert_eq!(files[0].1.len(), MAX_FILE_BYTES + 1);
}
