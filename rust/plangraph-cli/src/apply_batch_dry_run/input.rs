use std::path::PathBuf;

const USAGE: &str = "usage: plangraph apply-batch-dry-run BATCH.yaml --token-file PATH [--checkout PATH] [--from N] [--per-op] [--allow-stale] [--preview] [--url URL]";

const FLAGS: &[&str] = &[
    "--token-file",
    "--checkout",
    "--from",
    "--per-op",
    "--dry-run",
    "--preview",
    "--allow-stale",
    "--allow-no-whoami",
    "--url",
    "--timeout",
    "--queue-line",
    "--queue-file",
];

/// Preserve argparse's unique option abbreviations for compatibility invocations.
fn flag_name(arg: &str) -> &str {
    if !arg.starts_with("--") || FLAGS.contains(&arg) {
        return arg;
    }
    let mut matches = FLAGS.iter().copied().filter(|flag| flag.starts_with(arg));
    match (matches.next(), matches.next()) {
        (Some(one), None) => one,
        _ => arg,
    }
}

/// A dash-prefixed value needs an inline assignment unless argparse treats it as numeric.
fn positional_value(value: &str) -> bool {
    let Some(tail) = value.strip_prefix('-') else {
        return true;
    };
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    digits(tail)
        || tail.split_once('.').is_some_and(|(whole, fractional)| {
            digits(whole) && !fractional.is_empty() && digits(fractional)
        })
}

/// A caller consuming queue diagnostics expects an actionable line on stdout.
pub(super) fn queue_attempt(args: &[String]) -> bool {
    args.iter().take_while(|arg| *arg != "--").any(|arg| {
        matches!(
            flag_name(arg.split('=').next().unwrap_or_default()),
            "--queue-file" | "--queue-line"
        )
    })
}

pub(super) struct Options {
    pub batch_file: PathBuf,
    pub token_file: PathBuf,
    checkout: Option<PathBuf>,
    pub from: usize,
    pub per_op: bool,
    pub allow_stale: bool,
    pub preview: bool,
    pub allow_no_whoami: bool,
    pub url: String,
    pub timeout: String,
}

impl Options {
    /// Read the dry-run switches. Outer apply switches are accepted by the compatibility entry point.
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut batch_file = None;
        let mut token_file = None;
        let mut checkout = None;
        let mut from = 1;
        let mut per_op = false;
        let mut allow_stale = false;
        let mut preview = false;
        let mut allow_no_whoami = false;
        let mut url = None;
        let mut timeout = "180".to_owned();
        let mut queue_line = None;
        let mut queue_file = None;
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            if arg == "--" {
                if batch_file.is_none() {
                    batch_file = Some(PathBuf::from(args.next().ok_or(USAGE)?));
                }
                if args.next().is_some() {
                    return Err(USAGE.into());
                }
                break;
            }
            let (flag, inline) = arg.split_once('=').unwrap_or((arg, ""));
            let mut value = || {
                if inline.is_empty() && flag == arg {
                    args.next()
                        .filter(|next| positional_value(next))
                        .ok_or(USAGE)
                } else {
                    Ok(inline)
                }
            };
            match flag_name(flag) {
                "--token-file" => token_file = Some(PathBuf::from(value()?)),
                "--checkout" => checkout = Some(PathBuf::from(value()?)),
                "--from" => from = value()?.parse().map_err(|_| "--from must be an integer")?,
                "--per-op" if arg == flag => per_op = true,
                "--dry-run" if arg == flag => {}
                "--preview" if arg == flag => preview = true,
                "--allow-stale" if arg == flag => allow_stale = true,
                "--allow-no-whoami" if arg == flag => allow_no_whoami = true,
                "--url" => url = Some(value()?.to_owned()),
                "--timeout" => timeout = value()?.to_owned(),
                "--queue-line" => queue_line = Some(value()?),
                "--queue-file" => queue_file = Some(value()?),
                _ if !arg.starts_with('-') && batch_file.is_none() => {
                    batch_file = Some(PathBuf::from(arg));
                }
                _ => return Err(USAGE.into()),
            }
        }
        if queue_line.is_some() != queue_file.is_some() {
            return Err("--queue-line and --queue-file must be given together".into());
        }
        if queue_line.is_some_and(|line| line.contains(['\n', '\r'])) {
            return Err("--queue-line must be a single line".into());
        }
        if preview && per_op {
            return Err("--preview needs the atomic mode (drop --per-op)".into());
        }
        let url = url
            .or_else(|| std::env::var("PG_URL").ok())
            .filter(|value| !value.is_empty())
            .ok_or("no keeper URL: pass --url or set PG_URL")?;
        Ok(Self {
            batch_file: batch_file.ok_or(USAGE)?,
            token_file: token_file.ok_or(USAGE)?,
            checkout,
            from,
            per_op,
            allow_stale,
            preview,
            allow_no_whoami,
            url,
            timeout,
        })
    }

    /// Resolve the source checkout independently of the input batch location.
    pub fn checkout(&self) -> Result<PathBuf, String> {
        let start = match &self.checkout {
            Some(root) => root.clone(),
            None => match std::env::var_os("PLANGRAPH_BATCH_DEFAULT_CHECKOUT") {
                Some(root) => PathBuf::from(root),
                None => std::env::current_dir().map_err(|err| err.to_string())?,
            },
        };
        start
            .ancestors()
            .find(|dir| dir.join("src/plangraph/keeper/api.py").is_file())
            .map(PathBuf::from)
            .ok_or_else(|| "Keeper checkout unavailable; pass --checkout PATH".into())
    }
}

pub(super) struct Batch {
    pub ops: Vec<PlanOp>,
}

pub(super) struct PlanOp {
    pub verb: String,
    pub key: String,
    pub replaces_dependencies: bool,
    pub edits_criteria: bool,
}

impl Batch {
    /// Return the requested slice while preserving file-relative operation indexes.
    pub fn selected(&self, from: usize) -> Result<&[PlanOp], String> {
        if !(1..=self.ops.len()).contains(&from) {
            return Err(format!("--from must be between 1 and {}", self.ops.len()));
        }
        Ok(&self.ops[from - 1..])
    }
}

/// Boolean flags take no assignment and the separator protects the batch path.
#[test]
fn parse_compatibility_flags_and_separator() {
    let args = [
        "--token-file",
        "token",
        "--url",
        "https://keeper.invalid",
        "--",
        "-batch",
    ]
    .map(str::to_owned);
    assert_eq!(
        Options::parse(&args).unwrap().batch_file,
        PathBuf::from("-batch")
    );
    assert!(!queue_attempt(&["--".into(), "--queue-line".into()]));
    for flag in ["--per-op=x", "--preview=", "--allow-stale=no"] {
        let args = [
            flag,
            "--token-file",
            "token",
            "--url",
            "https://keeper.invalid",
            "batch",
        ]
        .map(str::to_owned);
        assert!(Options::parse(&args).is_err(), "{flag}");
    }
}

/// Options and the separator cannot supply another option's missing value.
#[test]
fn value_flags_refuse_following_options() {
    for flag in [
        "--token-file",
        "--checkout",
        "--from",
        "--url",
        "--timeout",
        "--queue-line",
        "--queue-file",
    ] {
        for next in ["--preview", "--unknown", "--", "-inf"] {
            let args = [
                "batch",
                "--token-file=token",
                "--url=https://keeper.invalid",
                flag,
                next,
            ]
            .map(str::to_owned);
            assert!(Options::parse(&args).is_err(), "{flag} {next}");
        }
    }
}
