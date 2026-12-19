//! Resolve a job's display names from literal matrix axes.

use saphyr::YamlOwned as Yaml;
use std::collections::{BTreeMap, BTreeSet};

/// Read the exact display name pattern. A job without a name uses its key.
fn pattern<'a>(key: &'a str, job: &'a Yaml) -> Result<&'a str, String> {
    match job.as_mapping_get("name") {
        None => Ok(key),
        Some(name) => name
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| "invalid_job_name".into()),
    }
}

/// Read the literal axis values in workflow order.
fn values(matrix: &Yaml, axis: &str) -> Result<Vec<String>, String> {
    let values = matrix
        .as_mapping_get(axis)
        .and_then(Yaml::as_sequence)
        .filter(|rows| !rows.is_empty())
        .ok_or("dynamic_matrix_axis")?;
    values
        .iter()
        .map(|value| match value {
            Yaml::Value(scalar) => match scalar {
                saphyr::ScalarOwned::String(text) if !text.contains("${{") => Ok(text.clone()),
                saphyr::ScalarOwned::Integer(value) => Ok(value.to_string()),
                saphyr::ScalarOwned::Boolean(value) => Ok(value.to_string()),
                saphyr::ScalarOwned::FloatingPoint(value) => Ok(value.to_string()),
                _ => Err("dynamic_matrix_axis".into()),
            },
            _ => Err("dynamic_matrix_axis".into()),
        })
        .collect()
}

/// Expand literal names and direct matrix references into all expected job instances.
pub(super) fn names(key: &str, job: &Yaml) -> Result<BTreeSet<String>, String> {
    let label = pattern(key, job)?;
    let matrix = job
        .as_mapping_get("strategy")
        .and_then(|strategy| strategy.as_mapping_get("matrix"));
    let mut fragments = label.split("${{");
    let mut templates = vec![(fragments.next().unwrap_or_default(), None)];
    let mut axes = BTreeMap::new();
    for fragment in fragments {
        let (expr, suffix) = fragment.split_once("}}").ok_or("dynamic_job_name")?;
        let axis = expr
            .trim()
            .strip_prefix("matrix.")
            .filter(|axis| {
                !axis.is_empty()
                    && axis
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            })
            .ok_or("dynamic_job_name")?;
        templates.push((suffix, Some(axis)));
    }
    if let Some(matrix) = matrix {
        let keys = matrix.as_mapping().ok_or("dynamic_matrix_axis")?;
        if keys
            .keys()
            .any(|key| matches!(key.as_str(), Some("include" | "exclude")))
        {
            return Err("dynamic_matrix_override".into());
        }
        for axis in keys.keys() {
            let axis = axis.as_str().ok_or("dynamic_matrix_axis")?;
            axes.insert(axis, values(matrix, axis)?);
        }
    }
    if templates
        .iter()
        .filter_map(|(_, axis)| *axis)
        .any(|axis| !axes.contains_key(axis))
    {
        return Err("dynamic_matrix_axis".into());
    }
    let mut combinations = vec![BTreeMap::new()];
    for (axis, values) in &axes {
        if combinations.len().saturating_mul(values.len()) > 256 {
            return Err("matrix_size_limit".into());
        }
        combinations = combinations
            .iter()
            .flat_map(|existing| {
                values.iter().map(move |value| {
                    let mut binding = existing.clone();
                    binding.insert(*axis, value);
                    binding
                })
            })
            .collect();
    }
    let mut names = BTreeSet::new();
    for binding in combinations {
        let mut display = String::new();
        for (literal, axis) in &templates {
            if let Some(axis) = axis {
                display.push_str(binding[axis]);
            }
            display.push_str(literal);
        }
        if !names.insert(display) {
            return Err("ambiguous_job_identity".into());
        }
    }
    Ok(names)
}

/// Refuse another job that could use the same display name, including opaque expressions.
pub(super) fn can_collide(key: &str, job: &Yaml, proposed: &BTreeSet<String>) -> bool {
    if let Ok(others) = names(key, job) {
        return !proposed.is_disjoint(&others);
    }
    let Ok(label) = pattern(key, job) else {
        return true;
    };
    let mut literals = label.split("${{");
    let prefix = literals.next().unwrap_or_default();
    let suffix = label.rsplit_once("}}").map_or("", |(_, suffix)| suffix);
    proposed
        .iter()
        .any(|name| name.starts_with(prefix) && name.ends_with(suffix))
}
