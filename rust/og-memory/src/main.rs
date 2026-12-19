//! Configured HTTP host; startup failures never expose credential values.
use og_memory::{adapters, commands, io::Memory, local_copy};
use std::io::{self, BufRead, Read};
mod transport_config;
use transport_config::configured_transport;

const MAX_INPUT: u64 = 1024 * 1024;
/// Give the bounded baseline export time to stream a full copy over a slow link.
fn transport_timeout(args: &[String]) -> std::time::Duration {
    std::time::Duration::from_secs(if args == ["snapshot-pull"] { 180 } else { 10 })
}

#[test]
fn snapshots_have_a_streaming_budget_without_increasing_interactive_deadlines() {
    for args in [["snapshot-pull"], ["recall"], ["probe-access"]] {
        let args = args.map(str::to_owned);
        let seconds = transport_timeout(&args).as_secs();
        if args == ["snapshot-pull"] {
            assert!((120..900).contains(&seconds));
        } else {
            assert_eq!(seconds, 10);
        }
    }
}

/// Dispatch host commands, central operations, and CLI-only outage reads.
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
    let timeout = transport_timeout(&args);
    let env = commands::Env::from_process();
    let state = env.default_state();
    if args == ["snapshot-pull", "--dry-run"] {
        println!("og-memory snapshot-pull dry-run graph=plangraph");
        return;
    }
    if args == ["doctor"] {
        match local_copy::doctor(&state) {
            Ok(Some(info)) => println!(
                "og-memory copy commit={} age_seconds={}",
                info.commit,
                info.age((env.now)())
            ),
            Ok(None) => println!("og-memory copy missing"),
            Err(reason) => {
                eprintln!("og-memory copy unavailable: {reason}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(needs_transport) = commands::wants_transport(&args, &env) {
        let caps = og_memory::http::capabilities();
        let output = if needs_transport {
            let writer = matches!(args.first().map(String::as_str), Some("brief" | "submit"));
            let transport = configured_transport(writer, timeout).unwrap_or_else(|reason| {
                eprintln!("{reason}");
                std::process::exit(1);
            });
            if args.first().is_some_and(|arg| arg == "brief") {
                if let Err(reason) = transport.check_health() {
                    report_contract(&transport, &env);
                    eprintln!("{reason:?}");
                    std::process::exit(1);
                }
            }
            let mut memory = Memory::new(transport);
            let output = commands::run(Some(&mut memory), &caps, &args, &env);
            report_contract(&memory.transport, &env);
            output
        } else {
            commands::run::<og_memory::http::Http>(None, &caps, &args, &env)
        };
        print!("{}", output.stdout);
        if !output.stderr.is_empty() {
            eprintln!("{}", output.stderr);
        }
        std::process::exit(output.code);
    }
    let transport = configured_transport(false, timeout).unwrap_or_else(|reason| {
        eprintln!("{reason}");
        std::process::exit(1);
    });
    if args == ["snapshot-pull"] {
        let started = std::time::Instant::now();
        let result = local_copy::refresh(&transport, &state, env.now);
        report_contract(&transport, &env);
        match result {
            Ok(info) => println!(
                "og-memory snapshot-pull saved commit={} duration_ms={}",
                info.commit,
                started.elapsed().as_millis()
            ),
            Err(reason) => {
                eprintln!(
                    "og-memory snapshot-pull failed reason={reason} duration_ms={}",
                    started.elapsed().as_millis()
                );
                std::process::exit(1);
            }
        }
        return;
    }
    if args == ["probe-access"] {
        let result = transport.probe_access();
        report_contract(&transport, &env);
        match result {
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
    let copy_enabled = m.transport.is_plangraph();
    if copy_enabled && args.first().is_some_and(|s| s == "recall") {
        m.set_local_copy(state.clone(), (env.now)());
    }
    let result = adapters::cli(&mut m, &c, &args, &body);
    report_contract(&m.transport, &env);
    let code = adapters::exit_code(&result);
    match result {
        Err(reason)
            if reason == "Outage"
                && copy_enabled
                && args.first().is_some_and(|op| op == "remember") =>
        {
            if local_copy::retain_unsynced(&state, body.as_bytes()).is_ok() {
                eprintln!("Outage: unsynced input retained");
            } else {
                eprintln!("Outage: unable to retain unsynced input");
            }
        }
        Err(reason) => eprintln!("{reason}"),
        Ok(value) if args.first().is_some_and(|s| s == "recall") => {
            if let Some(age) = value["stale_age_seconds"].as_u64() {
                println!(
                    "stale commit={} age_seconds={age}",
                    value["graph_commit"].as_str().unwrap_or_default()
                );
            }
            let files = recall_project(&args)
                .map(|p| commands::retained_files(p, &env))
                .unwrap_or_default();
            let full = args[1..]
                .as_chunks::<2>()
                .0
                .iter()
                .any(|[key, val]| key == "--full" && val == "true");
            print!("{}", recall_output(&value, &files, full));
        }
        Ok(value) => println!("{value}"),
    }
    std::process::exit(code);
}
/// Forward explicit compatibility failures through the host routing outbox.
fn report_contract(transport: &og_memory::http::Http, env: &commands::Env) {
    if !transport.contract_mismatch() {
        return;
    }
    let host = std::env::var("HOST_LINK_ID")
        .ok()
        .filter(|host| pg_worker_core::fleet_series::valid_host(host))
        .unwrap_or_else(|| "local".into());
    let state = env.state_root().join("plangraph");
    if let Err(error) =
        pg_worker_core::host_link::enqueue_omnigraph_contract_mismatch(&state, &host, (env.now)())
    {
        eprintln!("OmnigraphContractAlertUnavailable ({})", error.kind());
    }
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

#[cfg(test)]
mod recall_output_tests {
    #[test]
    fn default_recall_is_bounded_and_reports_omissions() {
        let content = "é".repeat(100_000);
        let result = serde_json::json!({
            "saved": [{"content": content}],
            "retained_blocked": [{"envelope": {"content": content}}],
            "superseded": [{"content": content}]
        });
        let output = super::recall_output(&result, &[], false);
        assert!(output.len() <= 24_000);
        assert_eq!(output.matches("omitted").count(), 3);
        assert!(super::recall_output(&result, &[], true).contains(&content));
    }
}

/// Print complete records under an independent budget for each recall section.
fn recall_output(value: &serde_json::Value, files: &[(String, String)], full: bool) -> String {
    let mut output = String::new();
    let file_values = serde_json::json!(files);
    for (heading, rows) in [
        ("saved", &value["saved"]),
        ("retained-blocked", &value["retained_blocked"]),
        ("superseded", &value["superseded"]),
        ("retained-blocked-files", &file_values),
    ] {
        let Some(rows) = rows.as_array() else {
            continue;
        };
        if heading == "retained-blocked-files" && rows.is_empty() {
            continue;
        }
        use std::fmt::Write as _;
        let _ = writeln!(output, "{heading}");
        let start = output.len();
        let mut omitted = 0;
        output.push('[');
        let mut shown = false;
        for row in rows {
            let row = row.to_string();
            if !full && output.len() - start + row.len() + 2 > 5900 {
                omitted += 1;
                continue;
            }
            if shown {
                output.push(',');
            }
            output.push_str(&row);
            shown = true;
        }
        output.push_str("]\n");
        if omitted > 0 {
            let _ = writeln!(output, "{omitted} omitted (use --full true)");
        }
        output.push('\n');
    }
    output
}
