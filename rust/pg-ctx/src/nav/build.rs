//! Assemble the index of one commit from cached syntax artifacts and publish it under its
//! identity: the commit plus a digest of every auxiliary input.
use super::cache::{self, Cache, Layer};
use super::{
    digest, git, markdown, semantic, syntax, BuildOptions, BuildReport, Index, Item, NavResult,
    Pointer, EXTRACTOR_VERSION, INDEX_SCHEMA_VERSION,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Auxiliary inputs read once: the identity hashes exactly the bytes that are parsed.
struct Inputs {
    scip: semantic::Inputs,
    rules: Option<String>,
    links: Option<Vec<Item>>,
    identity: String,
}

fn optional(label: &str, bytes: Option<&[u8]>) -> String {
    // An absent input differs from an empty one.
    bytes.map_or_else(
        || format!("{label} absent\n"),
        |bytes| format!("{label} {}\n", digest(bytes)),
    )
}

impl Inputs {
    fn read(commit: &str, options: &BuildOptions) -> NavResult<Self> {
        let scip = semantic::Inputs::read(&options.scip)?;
        let rules = options.rules.as_ref().map(fs::read_to_string).transpose()?;
        let links = options.links.as_ref().map(fs::read).transpose()?;
        let mut text = format!(
            "pg-ctx index {INDEX_SCHEMA_VERSION}\nextractor {EXTRACTOR_VERSION}\ncommit {commit}\n"
        );
        text += &optional("rules", rules.as_deref().map(str::as_bytes));
        text += &optional("links", links.as_deref());
        text += &format!("scip {}\n", scip.digests.len());
        for line in &scip.digests {
            text += &format!("scip {line}\n");
        }
        let links = links
            .map(|bytes| serde_json::from_slice(&bytes))
            .transpose()?;
        Ok(Self {
            scip,
            rules,
            links,
            identity: digest(text.as_bytes()),
        })
    }
}

fn artifact_key(blob: &gix::ObjectId, grammar: &str) -> String {
    digest(format!("pg-ctx syntax {EXTRACTOR_VERSION}\0{grammar}\0{blob}").as_bytes())
}

#[derive(Default)]
struct Counts {
    parsed: usize,
    reused: usize,
}

/// Build the index for `commit` (the checked-out HEAD when `None`) and publish it.
pub(super) fn build(cwd: &Path, options: &BuildOptions) -> NavResult<BuildReport> {
    let root = git::root(cwd)?;
    let pinned = options.commit.is_some();
    let commit = match &options.commit {
        Some(rev) => git::resolve(&root, rev)?,
        None => git::head(&root)?,
    };
    let inputs = Inputs::read(&commit, options)?;
    let cache = Cache::open(git::cache_root(&root)?)?;
    let identity = inputs.identity.clone();
    let hit = {
        let _shared = cache.shared()?;
        cache.read::<Index>(Layer::Index, &identity)?
    };
    let (index, counts, reused) = match hit {
        Some(index) if index.index_commit == commit => (index, Counts::default(), true),
        _ => {
            let (index, counts, artifacts) = assemble(&root, &cache, &commit, &identity, inputs)?;
            if !pinned && git::head(&root)? != commit {
                return Err(
                    "HEAD changed during navigation index build; rebuild at the new HEAD".into(),
                );
            }
            publish(&cache, &index, artifacts)?;
            (index, counts, false)
        }
    };
    if !pinned || options.publish_default {
        let pointer = Pointer {
            index_identity: identity.clone(),
            index_commit: commit.clone(),
        };
        let destination = git::default_index(&root)?;
        let parent = destination
            .parent()
            .ok_or("navigation index pointer has no parent")?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(temporary.as_file_mut(), &cache::encode(&pointer)?)?;
        temporary.persist(&destination)?;
    }
    Ok(BuildReport {
        index_identity: identity.clone(),
        index_commit: commit,
        index: cache.path(Layer::Index, &identity)?,
        symbols: index.symbols.len(),
        sections: index.sections.len(),
        items: index.items.len(),
        scip_covered_files: index.scip_covered_files.len(),
        syntax_parsed: counts.parsed,
        syntax_reused: counts.reused,
        reused,
    })
}

type Artifacts = Vec<(String, Vec<u8>)>;

fn assemble(
    root: &Path,
    cache: &Cache,
    commit: &str,
    identity: &str,
    inputs: Inputs,
) -> NavResult<(Index, Counts, Artifacts)> {
    let mut index = Index {
        index_identity: identity.to_owned(),
        index_commit: commit.to_owned(),
        ..Index::default()
    };
    let semantic_paths = inputs.scip.paths();
    let mut source_maps = BTreeMap::new();
    let mut counts = Counts::default();
    let mut artifacts = Artifacts::new();
    let repo = gix::open_opts(root, gix::open::Options::isolated())?;
    for (path, id) in git::files(root, commit)? {
        index.tracked_paths.insert(path.clone());
        let grammar = syntax::grammar(&path);
        let is_markdown = path.ends_with(".md");
        let extensionless = !path.rsplit('/').next().unwrap_or("").contains('.');
        if grammar.is_none() && !extensionless && !semantic_paths.contains(&path) {
            continue;
        }
        let blob = repo.find_blob(id)?;
        let source = match std::str::from_utf8(&blob.data) {
            Ok(source) => source,
            Err(_) if grammar.is_none() => continue,
            Err(error) => return Err(format!("{path}: {error}").into()),
        };
        if is_markdown {
            if !(markdown::is_rule(&path) && inputs.rules.is_some()) {
                index.add_markdown(&path, source)?;
            }
            continue;
        }
        let grammar = grammar.or_else(|| {
            extensionless
                .then(|| syntax::shell_script(source))
                .flatten()
        });
        let syntax = match grammar {
            None => None,
            Some(grammar) => {
                let key = artifact_key(&id, grammar.id);
                // A damaged or concurrently evicted artifact is a miss, never a failed build.
                match cache
                    .read::<syntax::Syntax>(Layer::Syntax, &key)
                    .ok()
                    .flatten()
                {
                    Some(found) => {
                        counts.reused += 1;
                        Some(found)
                    }
                    None => {
                        let tree = syntax::parse(&grammar.language, source)?;
                        let parsed = syntax::extract(source, &tree);
                        counts.parsed += 1;
                        artifacts.push((key, cache::encode(&parsed)?));
                        Some(parsed)
                    }
                }
            }
        };
        if semantic_paths.contains(&path) {
            source_maps.insert(
                path.clone(),
                semantic::SourceMap::new(source, syntax.as_ref(), index.symbols.len()),
            );
        }
        if let Some(syntax) = syntax {
            index
                .symbols
                .extend(syntax.definitions.iter().map(|def| def.symbol(&path)));
        }
    }
    if let Some(rules) = &inputs.rules {
        index.add_markdown("router/DECISIONS.md", rules)?;
    }
    if let Some(items) = inputs.links {
        index.items = items;
    }
    index.retain_section_links();
    index.scip_covered_files = source_maps.keys().cloned().collect();
    index.semantic = inputs.scip.resolve(&source_maps)?;
    Ok((index, counts, artifacts))
}

/// Publish new syntax artifacts and the assembled index, then hold both layers to their caps.
/// An index larger than its cap is refused; existing entries stay available.
fn publish(cache: &Cache, index: &Index, artifacts: Artifacts) -> NavResult<()> {
    let syntax_cap = Layer::Syntax.cap()?;
    let index_cap = Layer::Index.cap()?;
    let encoded = cache::encode(index)?;
    let _exclusive = cache.exclusive()?;
    for (key, bytes) in &artifacts {
        if bytes.len() as u64 <= syntax_cap {
            cache.write(Layer::Syntax, key, bytes)?;
        }
    }
    cache.evict(Layer::Syntax, syntax_cap, None)?;
    if encoded.len() as u64 > index_cap {
        return Err(format!(
            "navigation index of {} bytes exceeds the index cache cap of {index_cap} bytes ({})",
            encoded.len(),
            cache::INDEX_CAP_ENV
        )
        .into());
    }
    cache.write(Layer::Index, &index.index_identity, &encoded)?;
    cache.evict(Layer::Index, index_cap, Some(index.index_identity.as_str()))
}
