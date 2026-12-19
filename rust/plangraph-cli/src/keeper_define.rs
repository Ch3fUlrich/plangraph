//! Read-only validation of a JSON definition batch by Keeper.

use crate::ci_watch::keeper;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const USAGE: &str =
    "usage: plangraph keeper define --check --file FILE [--tier standard|high|none] [--url URL] [--json]";

const PREVIEW_FLAGS: &[&str] = &["--file", "--tier", "--url", "--json", "--check", "--edit"];
const PREVIEW_DEADLINE: Duration = Duration::from_secs(30);

/// Supervise the native preview requested by the legacy pg entry point.
pub fn run_compat(args: &[String]) -> i32 {
    let result = (|| {
        let parser =
            match std::env::var_os("PLANGRAPH_KEEPER_PARSER").filter(|path| !path.is_empty()) {
                Some(path) => PathBuf::from(path),
                None => std::env::current_exe()?,
            };
        if !parser.is_absolute() {
            return Err(io::Error::other("requires an absolute native binary"));
        }
        let mut command = Command::new(parser);
        command
            .args(["keeper", "define", "--check"])
            .args(args)
            .env(
                "PLANGRAPH_ENV_FILE",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            );
        run_parser(&mut command, PREVIEW_DEADLINE)
    })();
    result.unwrap_or_else(|error| {
        eprintln!("keeper preview: {error}");
        2
    })
}

/// Preserve the parser's exit and streams, with a refusal on process errors or timeout.
fn run_parser(command: &mut Command, deadline: Duration) -> io::Result<i32> {
    pg_worker_core::stall::status_until_with(
        command,
        Instant::now() + deadline,
        Instant::now,
        std::thread::sleep,
    )?
    .code()
    .ok_or_else(|| io::Error::other("native binary terminated"))
}

/// Resolve exact and uniquely abbreviated options recognized by the Keeper client.
pub(crate) fn preview_flag(flag: &str) -> &str {
    if !flag.starts_with("--") || flag.len() <= 2 || PREVIEW_FLAGS.contains(&flag) {
        return flag;
    }
    let mut matches = PREVIEW_FLAGS
        .iter()
        .copied()
        .filter(|option| option.starts_with(flag));
    match (matches.next(), matches.next()) {
        (Some(option), None) => option,
        _ => flag,
    }
}

struct Preview<'a> {
    path: &'a Path,
    tier: Option<&'a str>,
    url: Option<&'a str>,
    json: bool,
}

impl<'a> Preview<'a> {
    /// Parse the same preview options for the native command and the pg bridge.
    fn parse(args: &'a [String]) -> Result<Self, String> {
        let mut path = None;
        let mut tier = None;
        let mut url = None;
        let mut json = false;
        let mut check = false;
        let mut key = None;
        let mut positional = false;
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            if !positional && arg == "--" {
                positional = true;
                continue;
            }
            if positional || !arg.starts_with('-') || arg == "-" {
                if key.replace(arg).is_some() {
                    return Err(USAGE.into());
                }
                continue;
            }
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg, None), |(flag, value)| (flag, Some(value)));
            let mut value = || {
                inline
                    .or_else(|| {
                        args.next()
                            .filter(|value| *value == "-" || !value.starts_with('-'))
                    })
                    .ok_or(USAGE)
            };
            match preview_flag(flag) {
                "--file" => path = Some(Path::new(value()?)),
                "--tier" => {
                    let value = value()?;
                    if !matches!(value, "standard" | "high" | "none") {
                        return Err(USAGE.into());
                    }
                    tier = Some(value);
                }
                "--url" => url = Some(value()?),
                "--json" if inline.is_none() => json = true,
                "--check" if inline.is_none() => check = true,
                "--edit" => {
                    return Err(
                        "--check validates creates and cannot be combined with --edit".into(),
                    )
                }
                _ => return Err(USAGE.into()),
            }
        }
        let path = path.filter(|_| check).ok_or(USAGE)?;
        Ok(Self {
            path,
            tier,
            url,
            json,
        })
    }

    /// Read the definition envelope and send the normalized create batch to Keeper.
    fn validate(&self, env: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
        let input = if self.path == Path::new("-") {
            std::io::read_to_string(std::io::stdin())
        } else {
            std::fs::read_to_string(self.path)
        }
        .map_err(|error| format!("read definitions: {error}"))?;
        let mut payload: Value =
            serde_json::from_str(&input).map_err(|error| format!("parse definitions: {error}"))?;
        let parent = payload
            .get("parent")
            .filter(|value| !value.is_null())
            .cloned();
        if let Some(envelope) = payload.as_object_mut() {
            payload = envelope.remove("items").unwrap_or(Value::Null);
        }
        let items = payload
            .as_array_mut()
            .ok_or("definitions must be an array or an object containing an items array")?;
        let slices = self
            .path
            .file_name()
            .is_some_and(|name| name == "slices.json");
        for (index, item) in items.iter_mut().enumerate() {
            normalize(item, parent.as_ref(), self.tier, slices)
                .map_err(|error| format!("item {}: {error}", index + 1))?;
        }
        let mut env = env.clone();
        if let Some(url) = self.url {
            env.insert("PG_URL".into(), url.into());
        }
        keeper::http(&env)?.check_items(items)
    }
}

/// Apply the same attachment and review-tier fields the create client submits.
fn normalize(
    item: &mut Value,
    parent: Option<&Value>,
    tier: Option<&str>,
    slices: bool,
) -> Result<(), &'static str> {
    let Some(fields) = item.as_object_mut() else {
        return Ok(());
    };
    if let Some(parent) = fields.remove("parent") {
        if fields.get("under").is_some_and(|under| under != &parent) {
            return Err("parent and under disagree");
        }
        fields.insert("under".into(), parent);
    } else if let Some(parent) = parent {
        fields.entry("under").or_insert_with(|| parent.clone());
    }
    if slices && fields.get("slice_parent").is_none_or(Value::is_null) {
        return Err("slices.json entries require slice_parent");
    }
    if let Some(tier) = tier {
        fields.insert("review_tier".into(), tier.into());
    }
    Ok(())
}

/// Validate a create batch and render the Keeper's checked keys or their count.
pub fn run(env: &BTreeMap<String, String>, args: &[String]) -> i32 {
    let result = Preview::parse(args).and_then(|preview| {
        let keys = preview.validate(env)?;
        Ok((keys, preview.json))
    });
    match result {
        Ok((keys, true)) => {
            println!("{}", serde_json::json!({"checked": keys}));
            0
        }
        Ok((keys, false)) => {
            println!("checked {} item(s)", keys.len());
            0
        }
        Err(error) => {
            eprintln!("{error}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A parser that outlives its deadline returns a timeout error to the compatibility entry.
    #[cfg(unix)]
    #[test]
    fn compatibility_parser_has_a_deadline() {
        let mut command = Command::new("sleep");
        command.arg("30");
        assert_eq!(PREVIEW_DEADLINE, Duration::from_secs(30));
        let error = run_parser(&mut command, Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    /// The compatibility preview keeps the last option values and ignores the optional key.
    #[test]
    fn preview_accepts_keeper_argparse_options() {
        let args = [
            "demo:key",
            "--ch",
            "--check",
            "--fi",
            "old.json",
            "--file=new.json",
            "--ti=high",
            "--u",
            "https://keeper.invalid",
            "--j",
            "--json",
        ]
        .map(str::to_owned);
        let parsed = Preview::parse(&args).unwrap();
        assert_eq!(parsed.path, Path::new("new.json"));
        assert_eq!(parsed.tier, Some("high"));
        assert_eq!(parsed.url, Some("https://keeper.invalid"));
        assert!(parsed.json);
        let edit = ["--ch", "--fi", "new.json", "--ed"].map(str::to_owned);
        assert_eq!(
            Preview::parse(&edit).err().unwrap(),
            "--check validates creates and cannot be combined with --edit"
        );
    }

    /// An explicitly null item parent overrides the envelope and must agree with under.
    #[test]
    fn null_parent_is_an_explicit_attachment_choice() {
        let envelope = json!("demo:envelope");
        let mut conflict = json!({"parent": null, "under": "demo:explicit"});
        assert_eq!(
            normalize(&mut conflict, Some(&envelope), None, false),
            Err("parent and under disagree")
        );
        for (mut item, want) in [
            (json!({"parent": null}), Value::Null),
            (json!({}), envelope.clone()),
        ] {
            normalize(&mut item, Some(&envelope), None, false).unwrap();
            assert_eq!(item.get("under"), Some(&want));
            assert!(item.get("parent").is_none());
        }
    }
}
