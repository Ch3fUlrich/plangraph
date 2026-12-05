//! Configured HTTP host; startup failures never expose credential values.
use og_memory::{adapters, commands, io::Memory};
use std::io::{self, BufRead, Read};
const MAX_INPUT: u64 = 1024 * 1024;
fn configured_transport() -> Result<og_memory::http::Http, &'static str> {
    let base = std::env::var("OG_MEMORY_BASE_URL").map_err(|_| "HttpUnconfigured")?;
    let token = std::env::var_os("OG_MEMORY_TOKEN_FILE").ok_or("HttpUnconfigured")?;
    if base.is_empty() || token.is_empty() {
        return Err("HttpUnconfigured");
    }
    og_memory::http::Http::new(
        &base,
        std::path::Path::new(&token),
        std::time::Duration::from_secs(10),
    )
    .map_err(|_| "HttpConfigurationUnavailable")
}
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["check-mcp-url"] {
        if std::env::var("OMNIGRAPH_BASE_URL")
            .is_ok_and(|base| og_memory::http::retired_mcp_url(&base))
        {
            eprintln!("RetiredOmnigraphMcpUrl");
            std::process::exit(1);
        }
        return;
    }
    let env = commands::Env::from_process();
    if let Some(needs_transport) = commands::wants_transport(&args, &env) {
        let caps = og_memory::http::capabilities();
        let output = if needs_transport {
            let transport = configured_transport().unwrap_or_else(|reason| {
                eprintln!("{reason}");
                std::process::exit(1);
            });
            commands::run(Some(&mut Memory::new(transport)), &caps, &args, &env)
        } else {
            commands::run::<og_memory::http::Http>(None, &caps, &args, &env)
        };
        print!("{}", output.stdout);
        if !output.stderr.is_empty() {
            eprintln!("{}", output.stderr);
        }
        std::process::exit(output.code);
    }
    let transport = configured_transport().unwrap_or_else(|reason| {
        eprintln!("{reason}");
        std::process::exit(1);
    });
    if args == ["probe-access"] {
        match transport.probe_access() {
            Ok(()) => println!("HealthOk AuthenticatedReadOk plangraph HTTP 0.13"),
            Err(reason) => {
                eprintln!("{reason:?}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args == ["schema"] {
        match transport.schema_source() {
            Ok(source) => print!("{source}"),
            Err(reason) => {
                eprintln!("{reason:?}");
                std::process::exit(1);
            }
        }
        return;
    }
    let mut m = Memory::new(transport);
    let c = og_memory::http::capabilities();
    if args == ["mcp"] {
        let mut stdin = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            let read = stdin
                .by_ref()
                .take(MAX_INPUT + 1)
                .read_until(b'\n', &mut line);
            match read {
                Ok(0) => break,
                Err(_) => {
                    eprintln!("StdinUnavailable");
                    std::process::exit(1);
                }
                _ => {}
            }
            if line.len() as u64 > MAX_INPUT {
                println!("{}", parse_error("InputTooLarge"));
                if line.last() != Some(&b'\n') && drain_line(&mut stdin).is_err() {
                    eprintln!("StdinUnavailable");
                    std::process::exit(1);
                }
                continue;
            }
            match serde_json::from_slice(&line) {
                Ok(request) => {
                    if let Some(response) = adapters::mcp(&mut m, &c, request) {
                        println!("{response}");
                    }
                }
                Err(_) => println!("{}", parse_error("InvalidJsonRpc")),
            }
        }
        return;
    }
    let mut bytes = Vec::new();
    if args.first().is_some_and(|s| s == "remember") {
        if io::stdin()
            .take(MAX_INPUT + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            eprintln!("StdinUnavailable");
            std::process::exit(1);
        }
        if bytes.len() as u64 > MAX_INPUT {
            eprintln!("InputTooLarge");
            std::process::exit(1);
        }
    }
    let Ok(body) = String::from_utf8(bytes) else {
        eprintln!("InvalidEnvelope");
        std::process::exit(1);
    };
    let result = adapters::cli(&mut m, &c, &args, &body);
    let code = adapters::exit_code(&result);
    match result {
        Err(reason) => eprintln!("{reason}"),
        Ok(value) if args.first().is_some_and(|s| s == "recall") => {
            println!(
                "saved\n{}\n\nretained-blocked\n{}",
                value["saved"], value["retained_blocked"]
            );
            if let Some(history) = value.get("superseded") {
                println!("\nsuperseded\n{history}");
            }
            let files = recall_project(&args)
                .map(|p| commands::retained_files(p, &env))
                .unwrap_or_default();
            if !files.is_empty() {
                println!("\nretained-blocked-files\n{}", serde_json::json!(files));
            }
        }
        Ok(value) => println!("{value}"),
    }
    std::process::exit(code);
}
/// The scope a recall named: `global`, or the value of `--project`.
fn recall_project(args: &[String]) -> Option<&str> {
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(String::as_str)
    };
    match value("--scope") {
        Some("global") => Some("global"),
        _ => value("--project"),
    }
}
fn parse_error(message: &str) -> serde_json::Value {
    serde_json::json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":message}})
}

fn drain_line(input: &mut impl BufRead) -> io::Result<()> {
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            return Ok(());
        }
        let end = chunk.iter().position(|b| *b == b'\n');
        let consumed = end.map_or(chunk.len(), |i| i + 1);
        input.consume(consumed);
        if end.is_some() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct InterruptedLine {
        remaining: usize,
    }
    impl Read for InterruptedLine {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let chunk = self.fill_buf()?;
            let count = output.len().min(chunk.len());
            output[..count].copy_from_slice(&chunk[..count]);
            self.consume(count);
            Ok(count)
        }
    }
    impl BufRead for InterruptedLine {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            if self.remaining == 0 {
                Err(io::Error::other("injected stdin failure"))
            } else {
                Ok(b"x")
            }
        }
        fn consume(&mut self, count: usize) {
            self.remaining -= count;
        }
    }
    #[test]
    fn oversized_line_drain_propagates_read_error() {
        let mut input = InterruptedLine {
            remaining: MAX_INPUT as usize + 4,
        };
        let mut line = Vec::new();
        (&mut input)
            .take(MAX_INPUT + 1)
            .read_until(b'\n', &mut line)
            .unwrap();
        assert!(line.len() as u64 > MAX_INPUT);
        assert_eq!(
            drain_line(&mut input).unwrap_err().kind(),
            io::ErrorKind::Other
        );
    }
}
