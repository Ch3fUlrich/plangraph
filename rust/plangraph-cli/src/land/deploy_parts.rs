//! Attribute a rebuilt train's landed deployment families to its manifest parts.

use super::build::part_base;
use super::deploy::PartDeploy;
use super::deploy_derive::{derive_range, trailers};
use super::{git, train::Manifest};
use std::{collections::BTreeSet, path::Path};

/// Assign train-wide family changes to the parts that shipped them. A replayed part's
/// accepted source commits supply its declarations and its replayed commits supply its paths.
pub fn derive(repo: &Path, manifest: &Manifest) -> Result<Vec<PartDeploy>, String> {
    let derived = derive_range(repo, &manifest.base, &manifest.train_sha)?;
    let mut claimed = BTreeSet::new();
    let mut out = Vec::new();
    let mut prefix = &manifest.base;
    for (i, part) in manifest.parts.iter().enumerate() {
        let from = part
            .own_base
            .as_deref()
            .unwrap_or_else(|| part_base(repo, &manifest.base, part.parent.as_ref()));
        let source = format!("{from}..{}", part.head);
        let log = git::bytes(repo, &["log", "--no-merges", "--format=%B%x00", &source])?;
        let mut pd = PartDeploy {
            pr: part.pr,
            ..PartDeploy::default()
        };
        for message in String::from_utf8_lossy(&log).split('\0') {
            pd.items.extend(trailers(message, "Plan-Item"));
            pd.trailer_hosts.extend(trailers(message, "Deploy"));
        }
        let landed = match &part.replayed {
            Some(replayed) => format!("{prefix}..{replayed}"),
            None => source,
        };
        let mut own: BTreeSet<String> = git::commits(repo, &landed)?.into_iter().collect();
        if let Some(merge) = manifest.merges.get(i) {
            own.insert(merge.clone());
            prefix = merge;
        }
        let last = i + 1 == manifest.parts.len();
        for touch in &derived.touches {
            if own.contains(&touch.sha) || (last && !claimed.contains(&touch.sha)) {
                claimed.insert(touch.sha.clone());
                for family in touch
                    .families
                    .iter()
                    .filter_map(|f| derived.families.get(f))
                {
                    pd.add(family);
                }
            }
        }
        out.push(pd);
    }
    Ok(out)
}
