//! Read-only process evidence available to the calling user.

/// Print the inventory for the requested path scope.
fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(target_os = "linux")]
    if args == ["--hygiene-references"] {
        return print_rows(pg_worker_core::disk_runtime::hygiene_references_direct());
    }
    match args.as_slice() {
        [] => print_rows(pg_worker_core::disk_runtime::processes_direct()),
        [arg] if arg == "--references" => {
            print_rows(pg_worker_core::disk_runtime::process_references_direct())
        }
        _ => {
            eprintln!("usage: pg-process-cwds [--references|--hygiene-references]");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Write the protocol to stdout and report inventory failures on stderr.
fn print_rows(rows: std::io::Result<impl serde::Serialize>) -> std::process::ExitCode {
    match rows {
        Ok(rows) => match serde_json::to_string(&rows) {
            Ok(json) => {
                println!("{json}");
                std::process::ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("process inventory: {e}");
                std::process::ExitCode::FAILURE
            }
        },
        Err(e) => {
            eprintln!("process inventory: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
