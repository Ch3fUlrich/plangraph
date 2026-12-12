use pg_ctx::nav::{self, BuildOptions, NavResult, Pin, ScipInput};
use std::path::PathBuf;

const USAGE: &str = "usage: pg-ctx nav [--commit REV --index IDENTITY] <symbol|path|key> | nav-build [--commit REV] [--default] [--scip FILE | --scip-at PREFIX FILE]... [--links FILE] [--rules FILE]";

fn navigate(cwd: &std::path::Path, mut args: impl Iterator<Item = String>) -> NavResult<String> {
    let (mut commit, mut index, mut key) = (None, None, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--commit" if commit.is_none() => commit = Some(args.next().ok_or(USAGE)?),
            "--index" if index.is_none() => index = Some(args.next().ok_or(USAGE)?),
            _ if key.is_none() && !arg.is_empty() && !arg.starts_with("--") => key = Some(arg),
            _ => return Err(USAGE.into()),
        }
    }
    let key = key.ok_or(USAGE)?;
    // A pinned query names both the identity and the commit it expects, or neither.
    let pin = match (commit, index) {
        (Some(commit), Some(index_identity)) => Some(Pin {
            commit,
            index_identity,
        }),
        (None, None) => None,
        _ => return Err(USAGE.into()),
    };
    Ok(serde_json::to_string_pretty(&nav::navigate(
        cwd,
        &key,
        pin.as_ref(),
    )?)?)
}

fn run() -> NavResult<()> {
    let cwd = std::env::current_dir()?;
    let mut args = std::env::args().skip(1);
    let output = match args.next().as_deref() {
        Some("nav") => navigate(&cwd, args)?,
        Some("nav-build") => {
            let mut options = BuildOptions::default();
            while let Some(flag) = args.next() {
                if flag == "--default" && !options.publish_default {
                    options.publish_default = true;
                    continue;
                }
                let value = args.next().ok_or(USAGE)?;
                match flag.as_str() {
                    "--commit" if options.commit.is_none() => options.commit = Some(value),
                    "--scip" => options.scip.push(ScipInput {
                        file: PathBuf::from(value),
                        prefix: String::new(),
                    }),
                    "--scip-at" => options.scip.push(ScipInput {
                        file: PathBuf::from(args.next().ok_or(USAGE)?),
                        prefix: value,
                    }),
                    "--links" if options.links.is_none() => options.links = Some(value.into()),
                    "--rules" if options.rules.is_none() => options.rules = Some(value.into()),
                    _ => return Err(USAGE.into()),
                }
            }
            serde_json::to_string_pretty(&nav::build(&cwd, &options)?)?
        }
        Some("--help" | "-h") | None => USAGE.to_owned(),
        _ => return Err(USAGE.into()),
    };
    println!("{output}");
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("pg-ctx: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
