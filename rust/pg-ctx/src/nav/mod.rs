//! One navigation index per commit and auxiliary inputs, shared by every worktree of the
//! repository, for CLI and context consumers.
mod build;
mod cache;
mod connected;
mod git;
mod markdown;
mod query;
mod semantic;
mod syntax;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

pub use cache::{INDEX_CAP_ENV, SYNTAX_CAP_ENV};

pub type NavResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Version of the assembled index layout; part of every index identity.
pub const INDEX_SCHEMA_VERSION: u32 = 2;
/// Version of the syntax extractor and its grammars; part of every artifact key and identity.
pub const EXTRACTOR_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Location {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Symbol {
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub location: Location,
    pub signature: String,
    pub doc_comment: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Section {
    pub title: String,
    pub location: Location,
    terms: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Item {
    pub key: String,
    #[serde(default)]
    pub title: String,
    pub refs: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RecentCommit {
    pub commit: String,
    pub subject: String,
}

#[derive(Debug, Default)]
pub struct BuildOptions {
    /// Build for this commit instead of the checked-out HEAD.
    pub commit: Option<String>,
    /// Publish the worktree's default pointer even when a commit is specified.
    pub publish_default: bool,
    pub scip: Vec<ScipInput>,
    pub links: Option<PathBuf>,
    pub rules: Option<PathBuf>,
}

#[derive(Debug)]
pub struct ScipInput {
    pub file: PathBuf,
    pub prefix: String,
}

/// An explicit index selection: both the identity and the commit it was built for.
#[derive(Debug)]
pub struct Pin {
    pub commit: String,
    pub index_identity: String,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct Index {
    index_identity: String,
    index_commit: String,
    tracked_paths: BTreeSet<String>,
    symbols: Vec<Symbol>,
    sections: Vec<Section>,
    items: Vec<Item>,
    semantic: semantic::Edges,
    scip_covered_files: BTreeSet<String>,
}

/// The per-worktree record of the build selected for default queries.
#[derive(Deserialize, Serialize)]
struct Pointer {
    index_identity: String,
    index_commit: String,
}

#[derive(Serialize)]
pub struct BuildReport {
    pub index_identity: String,
    pub index_commit: String,
    pub index: PathBuf,
    pub symbols: usize,
    pub sections: usize,
    pub items: usize,
    pub scip_covered_files: usize,
    /// Files parsed for this build; files served from the syntax cache.
    pub syntax_parsed: usize,
    pub syntax_reused: usize,
    /// True when the assembled index of this identity was already cached.
    pub reused: bool,
}

pub use connected::{connected, Connections};
pub use query::Navigation;
pub use semantic::{Definition as ScipDefinition, Reference as ScipReference, ScipSymbol};

pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Build from committed blobs and publish the completed index atomically.
pub fn build(cwd: &Path, options: &BuildOptions) -> NavResult<BuildReport> {
    build::build(cwd, options)
}

impl Index {
    fn retain_section_links(&mut self) {
        let mut names = BTreeSet::new();
        for symbol in &self.symbols {
            names.insert(symbol.name.clone());
            names.insert(symbol.qualified_name.clone());
            names.insert(format!(
                "{}::{}",
                symbol.location.path, symbol.qualified_name
            ));
        }
        let keys: BTreeSet<_> = self.items.iter().map(|item| item.key.as_str()).collect();
        for section in &mut self.sections {
            section.terms.retain(|term| {
                self.tracked_paths.contains(term)
                    || names.contains(term)
                    || keys.contains(term.as_str())
                    || markdown::is_rule_id(term)
            });
        }
    }

    fn add_markdown(&mut self, path: &str, source: &str) -> NavResult<()> {
        let (headings, sections) = markdown::extract(path, source)?;
        self.symbols.extend(headings);
        if markdown::is_doc(path) {
            self.sections.extend(sections);
        }
        Ok(())
    }
}

/// Resolve an exact symbol, tracked path, or keeper key. Unpinned, against the index of the
/// worktree's last build, reporting staleness against its HEAD. Pinned, against exactly the
/// named index, refusing an absent index, one built for another commit, or a key it does
/// not resolve.
pub fn navigate(cwd: &Path, key: &str, pin: Option<&Pin>) -> NavResult<Navigation> {
    let root = git::root(cwd)?;
    let (identity, commit) = match pin {
        Some(pin) => (
            pin.index_identity.clone(),
            git::resolve(&root, &pin.commit)?,
        ),
        None => {
            let path = git::default_index(&root)?;
            let pointer: Pointer = File::open(&path)
                .map_err(|error| error.to_string())
                .and_then(|file| {
                    serde_json::from_reader(BufReader::new(file)).map_err(|e| e.to_string())
                })
                .map_err(|error| format!("{}: {error}; run pg-ctx nav-build", path.display()))?;
            (pointer.index_identity, pointer.index_commit)
        }
    };
    let index = load_index(&root, &identity, &commit)?;
    let navigation = query::lookup(index, &root, key, pin.is_some())?;
    if pin.is_some() && !navigation.resolved {
        return Err(format!("unresolved reference {key:?} at {commit}").into());
    }
    Ok(navigation)
}

/// Load one exact index under the cache's shared read lock.
fn load_index(root: &Path, identity: &str, commit: &str) -> NavResult<Index> {
    let cache = cache::Cache::open(git::cache_root(root)?)?;
    // The shared lock keeps a concurrent build from evicting the entry during extraction.
    let _shared = cache.shared()?;
    let index: Index = cache.read(cache::Layer::Index, identity)?.ok_or_else(|| {
        format!("navigation index {identity} is absent (never built or evicted); run pg-ctx nav-build --commit {commit}")
    })?;
    if index.index_commit != commit {
        return Err(format!(
            "navigation index {identity} was built for {}, not {commit}",
            index.index_commit
        )
        .into());
    }
    Ok(index)
}
