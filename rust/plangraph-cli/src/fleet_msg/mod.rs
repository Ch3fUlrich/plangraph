//! The acknowledgement, delivery status and unanswered commands of fleet-msg.
mod endpoint;
#[cfg(test)]
mod tests;

use serde_json::{json, Map, Value};

const ACK: &str = "usage: fleet-msg ack <seq>...";
const STATUS: &str = "usage: fleet-msg status <msg_id|seq> (--to AGENT | --local)";
const UNANSWERED: &str = "usage: fleet-msg unanswered [--older-than SECONDS]";
const HELP: &str = "usage: plangraph fleet-msg {ack,status,unanswered} ...";

#[derive(Debug, PartialEq)]
enum Failure {
    Refused(String),
    Transport(String),
}

enum Scope {
    Local,
    To(String),
}

enum Command {
    Ack(Vec<i64>),
    Status {
        reference: (String, String),
        scope: Scope,
    },
    Unanswered(i64),
}

enum Request {
    Ack(i64),
    Messages(Vec<(String, String)>),
}

pub fn run(args: &[String]) -> i32 {
    match run_command(args) {
        Ok(Some(body)) => println!("{body}"),
        Ok(None) => {}
        Err(Failure::Refused(message)) => {
            eprintln!("refused: {message}");
            return 2;
        }
        Err(Failure::Transport(message)) => {
            eprintln!("error: {message}");
            return 1;
        }
    }
    0
}

fn run_command(args: &[String]) -> Result<Option<Value>, Failure> {
    let Some(command) = parse(args)? else {
        return Ok(None);
    };
    let environment = endpoint::Environment::load()?;
    let keeper = environment.connect(command.identity(&environment.host))?;
    command.execute(|request| keeper.request(request)).map(Some)
}

fn parse(args: &[String]) -> Result<Option<Command>, Failure> {
    let Some((name, tail)) = args.split_first() else {
        return Err(Failure::Refused(HELP.into()));
    };
    let usage = match name.as_str() {
        "ack" => ACK,
        "status" => STATUS,
        "unanswered" => UNANSWERED,
        "-h" | "--help" => HELP,
        _ => return Err(Failure::Refused(HELP.into())),
    };
    if usage == HELP
        || tail
            .iter()
            .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        println!("{usage}");
        return Ok(None);
    }
    let invalid = || Failure::Refused(usage.into());
    let command = match name.as_str() {
        "ack" => {
            let tail = tail.strip_prefix(&["--".to_owned()]).unwrap_or(tail);
            let seqs: Vec<i64> = tail
                .iter()
                .map(|arg| arg.parse().map_err(|_| invalid()))
                .collect::<Result<_, _>>()?;
            if seqs.is_empty() {
                return Err(invalid());
            }
            Command::Ack(seqs)
        }
        "status" => parse_status(tail)?,
        "unanswered" => {
            let value = match tail {
                [] => "600",
                [flag, value] if flag == "--older-than" => value.as_str(),
                [flag] => flag.strip_prefix("--older-than=").ok_or_else(invalid)?,
                _ => return Err(invalid()),
            };
            Command::Unanswered(value.parse().map_err(|_| invalid())?)
        }
        _ => unreachable!(),
    };
    Ok(Some(command))
}

fn parse_status(args: &[String]) -> Result<Command, Failure> {
    let invalid = || Failure::Refused(STATUS.into());
    let mut args = args.iter().map(String::as_str);
    let (mut scope, mut reference) = (None, None);
    while let Some(arg) = args.next() {
        let address = match arg {
            "--local" if scope.is_none() => {
                scope = Some(Scope::Local);
                continue;
            }
            "--to" if scope.is_none() => args.next().filter(|value| !value.starts_with('-')),
            "--" if reference.is_none() => {
                reference = args.next();
                if args.next().is_some() {
                    return Err(invalid());
                }
                break;
            }
            _ if scope.is_none() && arg.starts_with("--to=") => arg.strip_prefix("--to="),
            _ if !arg.starts_with('-') && reference.is_none() => {
                reference = Some(arg);
                continue;
            }
            _ => return Err(invalid()),
        };
        let address = address
            .filter(|value| !value.is_empty())
            .ok_or_else(invalid)?;
        scope = Some(Scope::To(address.into()));
    }
    let scope = scope.ok_or_else(invalid)?;
    let reference = reference.ok_or_else(invalid)?;
    let key = if reference.len() == 32
        && reference
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        "msg_id"
    } else if (1..=18).contains(&reference.len()) && reference.bytes().all(|b| b.is_ascii_digit()) {
        "seq"
    } else {
        return Err(Failure::Refused(
            "ref must be a 32-hex msg_id or a sequence number".into(),
        ));
    };
    Ok(Command::Status {
        reference: (key.into(), reference.into()),
        scope,
    })
}

impl Command {
    fn identity<'a>(&'a self, local: &'a str) -> &'a str {
        match self {
            Self::Status {
                scope: Scope::To(address),
                ..
            } => address,
            _ => local,
        }
    }

    fn execute(
        self,
        mut request: impl FnMut(Request) -> Result<Value, Failure>,
    ) -> Result<Value, Failure> {
        match self {
            Self::Ack(seqs) => {
                let receipts = seqs
                    .into_iter()
                    .map(|seq| request(Request::Ack(seq)))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(json!({"acked": receipts}))
            }
            Self::Status { reference, scope } => {
                let response = request(Request::Messages(vec![reference]))?;
                let row = rows(&response)?.first().filter(|row| match &scope {
                    Scope::Local => true,
                    Scope::To(address) => row["to"].as_str() == Some(address.as_str()),
                });
                Ok(json!({"row": row}))
            }
            Self::Unanswered(age) => unanswered(age, request),
        }
    }
}

fn rows(response: &Value) -> Result<&[Value], Failure> {
    response["rows"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| Failure::Transport("keeper returned no message rows".into()))
}

fn unanswered(
    age: i64,
    mut request: impl FnMut(Request) -> Result<Value, Failure>,
) -> Result<Value, Failure> {
    let mut by_addressee = std::collections::BTreeMap::<String, Vec<Value>>::new();
    let mut since = 0;
    loop {
        let response = request(Request::Messages(vec![
            ("unanswered_s".into(), age.to_string()),
            ("since".into(), since.to_string()),
        ]))?;
        let page = rows(&response)?;
        if page.is_empty() {
            return Ok(json!({"unanswered": by_addressee}));
        }
        for row in page {
            since = row["seq"]
                .as_i64()
                .filter(|seq| *seq > since)
                .ok_or_else(|| {
                    Failure::Transport("keeper message cursor did not advance".into())
                })?;
            let to = row["to"]
                .as_str()
                .ok_or_else(|| Failure::Transport("keeper message has no addressee".into()))?;
            let summary: Map<String, Value> = ["seq", "from", "ts", "msg_id"]
                .into_iter()
                .filter_map(|key| row.get(key).map(|value| (key.into(), value.clone())))
                .collect();
            by_addressee
                .entry(to.into())
                .or_default()
                .push(Value::Object(summary));
        }
    }
}
