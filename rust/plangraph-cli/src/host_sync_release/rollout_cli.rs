//! Host rollout command dispatch and per-cycle output.
use super::{oversight, Cycle};
use std::{ffi::OsString, fs::File, io, path::PathBuf};

/// Run one timer cycle with the local rollout policy or an explicit fixture config.
pub(in crate::host_sync) fn run(args: &[OsString]) -> i32 {
    let env = super::super::Env::from_process();
    let Some(home) = env.home else {
        eprintln!("FAIL host-sync configuration: HOME is not set");
        return 2;
    };
    let path = match args {
        [] => env
            .xdg_config_home
            .unwrap_or_else(|| home.join(".config"))
            .join("plangraph/host-sync.json"),
        [path] => PathBuf::from(path),
        _ => {
            eprintln!("usage: host-sync run [CONFIG]");
            return 2;
        }
    };
    let config =
        File::open(path).and_then(|file| serde_json::from_reader(file).map_err(io::Error::other));
    let config = match config {
        Ok(config) => config,
        Err(error) => {
            let error = error.to_string();
            eprintln!("FAIL host-sync configuration: {error}");
            if let Err(error) = oversight::release_failure(
                &home,
                env.host_name.as_deref().unwrap_or("local"),
                "unknown",
                "configuration",
                &error,
            ) {
                eprintln!("FAIL host-sync inbox: {error}");
            }
            return 1;
        }
    };
    let mut cycle = Cycle {
        config: &config,
        home: &home,
        sha: "unknown".into(),
        step: "configuration",
    };
    match cycle.run() {
        Ok(Some(release)) => {
            println!("at {} installed {release}", cycle.sha);
            0
        }
        Ok(None) => 0,
        Err(error) => {
            cycle.finding(cycle.step, &error);
            1
        }
    }
}
