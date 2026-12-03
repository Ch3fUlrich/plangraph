use super::{Bundle, Result};
use std::collections::BTreeMap;
use std::io::{Cursor, Read};

pub(in crate::ci_watch) const ZIP_CAP: usize = 16 * 1024 * 1024;
const LOG_CAP: usize = 8 * 1024 * 1024;
const JSON_CAP: usize = 256 * 1024;
const FILES: [(&str, usize); 4] = [
    ("flake-record.json", JSON_CAP),
    ("flake-items.json", JSON_CAP),
    ("first.log", LOG_CAP),
    ("second.log", LOG_CAP),
];

/// Read the fixed upload layout in memory. An artifact never chooses a filesystem destination.
pub(super) fn read(bytes: Vec<u8>, directories: &[&str]) -> Result<Vec<(usize, Bundle)>> {
    if bytes.len() > ZIP_CAP {
        return Err("flake archive exceeds compressed size limit".into());
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "invalid flake ZIP")?;
    if archive.len() > directories.len() * (FILES.len() + 1) {
        return Err("unexpected flake archive entry count".into());
    }
    let mut files = BTreeMap::new();
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|_| "unreadable flake ZIP entry")?;
        if entry.is_dir()
            && directories
                .iter()
                .any(|dir| !dir.is_empty() && entry.name() == *dir)
        {
            continue;
        }
        let (directory, field, cap) = directories
            .iter()
            .enumerate()
            .find_map(|(i, dir)| {
                let name = entry.name().strip_prefix(dir)?;
                FILES
                    .iter()
                    .position(|(field, _)| *field == name)
                    .map(|field| (i, field, FILES[field].1))
            })
            .ok_or("unexpected flake archive entry")?;
        if !entry.is_file() || entry.size() > cap as u64 || files.contains_key(&(directory, field))
        {
            return Err("invalid or duplicate flake archive entry".into());
        }
        let mut text = String::new();
        entry
            .take(cap as u64 + 1)
            .read_to_string(&mut text)
            .map_err(|_| "unreadable flake archive text")?;
        if text.len() > cap {
            return Err("flake archive entry exceeds expanded size limit".into());
        }
        files.insert((directory, field), text);
    }
    let mut bundles = Vec::new();
    for directory in 0..directories.len() {
        let [record, items, first, second] =
            std::array::from_fn(|field| files.remove(&(directory, field)));
        match (record, items, first, second) {
            (Some(record), Some(items), Some(first), Some(second)) => {
                bundles.push((
                    directory,
                    Bundle {
                        record,
                        items,
                        first,
                        second,
                    },
                ));
            }
            (None, None, None, None) => (),
            _ => return Err("incomplete flake artifact suite".into()),
        }
    }
    if bundles.is_empty() {
        return Err("flake archive contains no suite".into());
    }
    Ok(bundles)
}
