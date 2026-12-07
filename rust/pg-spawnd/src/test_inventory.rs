//! `pg-spawnd test-inventory`: read one Rust source from stdin and print the sorted JSON array of
//! the module-qualified names of its test functions (a function whose attribute path ends in
//! `test`, so `#[test]` and `#[tokio::test]` alike), as the cargo test harness lists them.
//! Read-only; the commit gate owns the Git history and the test-difference policy.
use std::io::{Read, Write};
use syn::{Attribute, Item};

fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "test")
    })
}

fn collect(items: &[Item], path: &mut Vec<String>, names: &mut Vec<String>) {
    for item in items {
        match item {
            Item::Fn(function) if is_test(&function.attrs) => {
                path.push(function.sig.ident.to_string());
                names.push(path.join("::"));
                path.pop();
            }
            Item::Mod(module) => {
                if let Some((_, inner)) = &module.content {
                    path.push(module.ident.to_string());
                    collect(inner, path, names);
                    path.pop();
                }
            }
            _ => {}
        }
    }
}

/// The sorted, deduplicated test names of one Rust source file.
pub(crate) fn names(source: &str) -> Result<Vec<String>, String> {
    let file =
        syn::parse_file(source).map_err(|e| format!("test-inventory: not Rust source: {e}"))?;
    let mut names = Vec::new();
    collect(&file.items, &mut Vec::new(), &mut names);
    names.sort();
    names.dedup();
    Ok(names)
}

pub(crate) fn execute(
    args: &[String],
    mut input: impl Read,
    out: &mut dyn Write,
) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: pg-spawnd test-inventory < SOURCE.rs".into());
    }
    let mut source = String::new();
    input
        .read_to_string(&mut source)
        .map_err(|e| format!("test-inventory: cannot read stdin: {e}"))?;
    let json = serde_json::to_string(&names(&source)?).map_err(|e| e.to_string())?;
    writeln!(out, "{json}").map_err(|_| "test-inventory: output failed".into())
}
