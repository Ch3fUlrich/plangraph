//! Resolve writer and review placement from the adapter's admitted checkout routes.
use pg_worker_core::{
    host_probe::{self, CpuHeadroom, DEFAULT_CPU_LOAD_THRESHOLD},
    host_profile::HostProfile,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[path = "overflow_readiness.rs"]
mod readiness;

#[derive(Deserialize)]
struct Request {
    local_mem_mb: u64,
    role_mb: u64,
    floor_mb: u64,
    #[serde(default)]
    ready_records: BTreeMap<String, Value>,
    #[serde(default)]
    host_order: Vec<String>,
    #[serde(default)]
    public: bool,
    #[serde(default)]
    remote_first: bool,
    #[serde(default, deserialize_with = "flag")]
    compare_local: bool,
    #[serde(default)]
    local_fallback: bool,
    #[serde(default)]
    last_resort: bool,
    #[serde(default)]
    remote_required: bool,
    local_refusal: Option<String>,
    leg: Option<String>,
    now: Option<f64>,
    local_host: Option<String>,
    explicit_host: Option<String>,
    profile_checkout: Option<PathBuf>,
    readiness_dir: Option<PathBuf>,
}

/// Older adapter routing flags may be null when their registry is absent.
fn flag<'de, D: serde::Deserializer<'de>>(source: D) -> Result<bool, D::Error> {
    Option::<bool>::deserialize(source).map(Option::unwrap_or_default)
}

#[derive(Serialize)]
struct Decision<'a> {
    host: Option<&'a str>,
    reason: String,
}

struct Fit<'a> {
    host: Option<&'a str>,
    cpu: Option<CpuHeadroom>,
    free_mb: u64,
    floor_mb: u64,
    fallback: bool,
    explicit: bool,
}

/// Read one bounded adapter request and return one placement decision.
pub(crate) fn execute(input: impl Read, out: &mut dyn Write) -> Result<(), String> {
    let mut request: Request = read_request(input)?;
    readiness::complete(request.readiness_dir.as_deref(), &mut request.ready_records);
    let result = select(&request);
    serde_json::to_writer(&mut *out, &result).map_err(|error| error.to_string())?;
    writeln!(out).map_err(|error| error.to_string())
}

#[derive(Deserialize)]
struct Comparison {
    role: String,
    #[serde(default)]
    native: bool,
    #[serde(default)]
    explicit_cwd: bool,
    #[serde(default)]
    review_diff: bool,
    #[serde(default)]
    explicit_host: bool,
}

/// Decide when a registered, movable checkout compares local and remote workers.
pub(crate) fn compare(input: impl Read, out: &mut dyn Write) -> Result<(), String> {
    let policy: Comparison = read_request(input)?;
    let compare = policy.native
        || policy.explicit_host
        || (matches!(policy.role.as_str(), "implement" | "check") && !policy.explicit_cwd)
        || (policy.role == "review" && policy.review_diff);
    writeln!(out, "{compare}").map_err(|error| error.to_string())
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct LocalQueue {
    remote_first: bool,
    preview: bool,
    sandbox_blocked: bool,
    retry_native_disk: bool,
    placed: bool,
    compare_local: bool,
    public: bool,
}

/// Keep a bounded local queue when a repository cannot use remote workers.
pub(crate) fn local_queue(input: impl Read, out: &mut dyn Write) -> Result<(), String> {
    let queue: LocalQueue = read_request(input)?;
    let wait = !(queue.remote_first || queue.preview || queue.sandbox_blocked)
        && (queue.retry_native_disk || !(queue.placed || queue.compare_local && queue.public));
    writeln!(out, "{wait}").map_err(|error| error.to_string())
}

/// Read an adapter message without allowing unbounded allocation.
fn read_request<T: serde::de::DeserializeOwned>(input: impl Read) -> Result<T, String> {
    let mut bytes = Vec::new();
    input
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "could not read overflow placement request")?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("overflow placement request exceeds 4 MiB".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "invalid overflow placement request".into())
}

/// Apply the floor after reserving enough memory for the role.
fn memory_refusal(free_mb: u64, role_mb: u64, floor_mb: u64) -> Option<String> {
    (free_mb
        .checked_sub(role_mb)
        .is_none_or(|left| left < floor_mb))
    .then(|| format!("memory: free {free_mb} MB, floor {floor_mb} MB, role {role_mb} MB"))
}

/// Reject unready routes before their CPU measurements enter the ranking.
fn free_memory(row: &Value, leg: Option<&str>, now: f64) -> Result<u64, String> {
    if let Some(reason) = row["refusal"].as_str().filter(|reason| !reason.is_empty()) {
        return Err(reason.into());
    }
    if let Some(leg) = leg {
        let service = &row["served_legs"][leg];
        if service["served"] == false
            && row["served_legs_checked_at"]
                .as_f64()
                .is_some_and(|checked| (0.0..3600.0).contains(&(now - checked)))
        {
            let reason = service["reason"]
                .as_str()
                .filter(|reason| !reason.is_empty())
                .unwrap_or("unknown");
            return Err(format!("leg_not_served: {leg} ({reason})"));
        }
    }
    if row["ssh"].as_str().is_none_or(str::is_empty) && row["ssh"] != true {
        return Err("no_route".into());
    }
    if row["ok"] != true {
        return Err("failed readiness".into());
    }
    if row["fresh"] != true {
        return Err("stale readiness".into());
    }
    if let Some(reason) = readiness::disk_refusal(row) {
        return Err(reason);
    }
    let free = row["mem_available_mb"]
        .as_u64()
        .filter(|_| row["live_runs"].is_u64())
        .ok_or("malformed readiness")?;
    let role = row["role_mb"].as_u64().filter(|role| *role > 0);
    let (role, floor) = role
        .zip(row["floor_mb"].as_u64())
        .ok_or("missing or malformed registry caps")?;
    memory_refusal(free, role, floor).map_or(Ok(free), Err)
}

/// Use the product host profile when it exists and the supplied config for older fleets.
fn threshold(checkout: Option<&Path>, host: &str, config: &Value) -> f64 {
    HostProfile::placement_cpu_threshold(
        checkout.unwrap_or_else(|| Path::new(".")),
        host,
        config["cpu_load_threshold"].as_f64(),
    )
}

/// Evaluate the legacy routing modes over admitted hosts using one CPU comparison.
fn select(request: &Request) -> Decision<'_> {
    let local_reason = request
        .local_refusal
        .clone()
        .or_else(|| memory_refusal(request.local_mem_mb, request.role_mb, request.floor_mb));
    let local_explicit =
        request.local_host.is_some() && request.local_host == request.explicit_host;
    let measured = request
        .ready_records
        .values()
        .any(|row| row["load1"].is_number());
    let local_cpu = request
        .local_host
        .as_deref()
        .filter(|_| measured || local_explicit)
        .and_then(|host| {
            let sample = host_probe::probe(host).ok()?;
            CpuHeadroom::new(sample.load1, sample.cpus as u64, sample.psi_cpu_avg10)
        });
    let local = || Fit {
        host: None,
        cpu: local_cpu,
        free_mb: request.local_mem_mb,
        floor_mb: request.floor_mb,
        fallback: request.local_fallback,
        explicit: local_explicit,
    };
    if !request.public {
        let reason = match local_reason {
            None if !request.remote_first => return local().decision(request, None),
            None => "local_fallback_no_remote".into(),
            Some(reason) if request.remote_first => reason,
            Some(reason) => {
                format!("{reason}; queue: repo is not public (absent or unknown allowlist)")
            }
        };
        return Decision { host: None, reason };
    }
    if local_reason.is_none()
        && !request.remote_first
        && !request.compare_local
        && request.explicit_host.is_none()
    {
        return local().decision(request, None);
    }

    let mut fits = Vec::new();
    let mut refused = Vec::new();
    let mut names: Vec<_> = request.ready_records.keys().map(String::as_str).collect();
    names.sort_by_key(|host| {
        request
            .host_order
            .iter()
            .position(|name| name == host)
            .unwrap_or(usize::MAX)
    });
    let now = request
        .now
        .unwrap_or_else(pg_worker_core::run::finalize::now);
    for name in names {
        let row = &request.ready_records[name];
        let free_mb = match free_memory(row, request.leg.as_deref(), now) {
            Ok(value) => value,
            Err(reason) => {
                refused.push(format!("{name}: {reason}"));
                continue;
            }
        };
        let cpu = CpuHeadroom::new(
            row["load1"].as_f64(),
            row["writer_cores"].as_u64().unwrap_or_default(),
            row["psi_cpu_avg10"].as_f64(),
        );
        let limit = threshold(request.profile_checkout.as_deref(), name, row);
        if let Some(cpu) = cpu.filter(|cpu| cpu.load_per_core >= limit) {
            refused.push(format!(
                "{name}: cpu_busy threshold={limit:.2}, {}",
                cpu.reason(free_mb)
            ));
            continue;
        }
        if cpu.is_some() && row["disk_free_gb"].is_null() && row["work_drives"].is_null() {
            refused.push(format!("{name}: disk reading unavailable"));
            continue;
        }
        fits.push(Fit {
            host: Some(name),
            cpu,
            free_mb,
            floor_mb: row["floor_mb"].as_u64().unwrap_or_default(),
            fallback: row["placement_fallback"] == true,
            explicit: request.explicit_host.as_deref() == Some(name),
        });
    }
    if local_reason.is_none()
        && !request.remote_required
        && (request.compare_local || local_explicit || !request.remote_first)
    {
        let limit = request
            .local_host
            .as_deref()
            .map_or(DEFAULT_CPU_LOAD_THRESHOLD, |name| {
                threshold(request.profile_checkout.as_deref(), name, &Value::Null)
            });
        if fits.is_empty() || local_cpu.is_none_or(|cpu| cpu.load_per_core < limit) {
            fits.push(local());
        } else if let Some((name, cpu)) = request.local_host.as_deref().zip(local_cpu) {
            refused.push(format!(
                "{name}: cpu_busy threshold={limit:.2}, {}",
                cpu.reason(request.local_mem_mb)
            ));
        }
    }

    if let Some(fit) = fits.into_iter().min_by(|left, right| {
        (!left.explicit, left.fallback, left.cpu.is_none())
            .cmp(&(!right.explicit, right.fallback, right.cpu.is_none()))
            .then_with(|| match (left.cpu, right.cpu) {
                (Some(left), Some(right)) => left.compare(right),
                // A rollout can temporarily contain readiness records from before CPU probes.
                (None, None) => right
                    .free_mb
                    .saturating_sub(right.floor_mb)
                    .cmp(&left.free_mb.saturating_sub(left.floor_mb))
                    .then(left.host.is_some().cmp(&right.host.is_some())),
                _ => std::cmp::Ordering::Equal,
            })
    }) {
        let explicit = fit.explicit;
        let mut decision = fit.decision(request, local_reason.as_deref());
        if let Some(name) = request.explicit_host.as_deref().filter(|_| !explicit) {
            let reason = refused
                .iter()
                .find_map(|reason| {
                    reason
                        .strip_prefix(name)
                        .and_then(|reason| reason.strip_prefix(": "))
                })
                .unwrap_or("unavailable for this checkout");
            decision
                .reason
                .push_str(&format!("; explicit host {name} refused: {reason}"));
        }
        return decision;
    }
    let named = if refused.is_empty() {
        "no overflow hosts configured".into()
    } else {
        refused.join("; ")
    };
    let reason = match (
        request.remote_required,
        request.remote_first,
        request.last_resort,
    ) {
        (true, _, _) => format!(
            "{}; refused: {named}",
            local_reason.as_deref().unwrap_or("no_ready_host")
        ),
        (_, true, false) => local_reason.unwrap_or_else(|| "local_fallback_no_remote".into()),
        (_, true, true) => format!(
            "{}local_fallback_no_remote; refused: {named}",
            local_reason.map_or_else(String::new, |reason| format!("{reason}; "))
        ),
        _ => format!(
            "{}; queue: {named}",
            local_reason.as_deref().unwrap_or("no_ready_host")
        ),
    };
    Decision { host: None, reason }
}

impl<'a> Fit<'a> {
    /// Preserve the local-host sentinel and emit a reason fit for a run record.
    fn decision(self, request: &Request, local_refusal: Option<&str>) -> Decision<'a> {
        // The legacy caller uses the leading local-room reason to dispatch locally.
        let (prefix, suffix) = match (self.explicit, self.host.is_none() && !request.compare_local)
        {
            (true, true) => ("", "; explicit host"),
            (true, false) => ("explicit host; ", ""),
            (false, _) => ("", ""),
        };
        let legacy_comparison = self.cpu.is_none() && request.compare_local && request.public;
        let fallback = if self.fallback && (self.host.is_some() || legacy_comparison) {
            "fallback: "
        } else {
            ""
        };
        let local = if self.host.is_none() {
            "local room"
        } else {
            ""
        };
        let reason = self.cpu.map_or_else(
            || {
                if legacy_comparison {
                    format!(
                        "{} MB above memory floor",
                        self.free_mb.saturating_sub(self.floor_mb)
                    )
                } else if self.host.is_none() {
                    local.into()
                } else if request.remote_first {
                    // Preserve the original reason for pre-CPU readiness records during rollout.
                    "remote_most_free_ram".into()
                } else {
                    local_refusal.unwrap_or("local room").into()
                }
            },
            |cpu| {
                let headroom = cpu.reason(self.free_mb);
                if local.is_empty() {
                    headroom
                } else {
                    format!("{local}; {headroom}")
                }
            },
        );
        Decision {
            host: self.host,
            reason: format!("{prefix}{fallback}{reason}{suffix}"),
        }
    }
}
