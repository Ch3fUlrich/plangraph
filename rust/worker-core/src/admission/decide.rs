use super::{
    reading::{age, nonnegative, MAX_AGE_S},
    Demand, HostReading, RunClass,
};
use crate::{fleet_series::valid_host, slots::effective_free_mb_from_promises};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub controller_mem_mb: u64,
    pub controller_cores: f64,
    pub strict_load: f64,
    pub loose_load: f64,
    pub max_psi_cpu: f64,
    pub max_psi_mem: f64,
    pub max_swap_in: f64,
    pub work_floor_bytes: u64,
    pub cargo_floor_bytes: u64,
    pub require_cargo_slot: bool,
    pub tie_order: Vec<String>,
    pub cpu_watermarks: super::Watermarks,
}

impl Default for Policy {
    fn default() -> Self {
        let disk = crate::disk_hygiene::Thresholds::default().alarm_free_bytes;
        Self {
            controller_mem_mb: 6144,
            controller_cores: 2.0,
            strict_load: 0.85,
            loose_load: 2.0,
            max_psi_cpu: 40.0,
            max_psi_mem: 10.0,
            max_swap_in: 200.0,
            work_floor_bytes: disk,
            cargo_floor_bytes: disk,
            require_cargo_slot: false,
            tie_order: Vec::new(),
            cpu_watermarks: super::Watermarks::default(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Reservation {
    pub host: String,
    pub created_at: u64,
    pub demand: Demand,
    #[serde(default)]
    pub rss_mb: u64,
}

#[derive(Debug, Deserialize)]
pub struct Request {
    pub now: u64,
    pub class: RunClass,
    pub demand: Demand,
    pub hosts: Vec<HostReading>,
    #[serde(default)]
    pub reservations: Vec<Reservation>,
    #[serde(default)]
    pub policy: Policy,
    #[serde(default)]
    pub last_host: Option<String>,
    #[serde(default)]
    pub cpu_closed_hosts: BTreeSet<String>,
    #[serde(default)]
    pub completed_runs: Vec<super::learn::CompletedRun>,
    #[serde(default)]
    pub oom_runs: Vec<super::learn::OomRun>,
}

impl Request {
    pub(crate) fn demand_on(&self, host: &HostReading) -> Demand {
        let learned = super::learn::demand(
            self.demand,
            &self.completed_runs,
            self.class,
            host.host_class,
            self.now,
        );
        super::learn::apply_recent_oom(
            learned,
            &self.oom_runs,
            self.class,
            host.host_class,
            self.now,
        )
    }
}

#[derive(Debug, Serialize)]
pub struct Refusal {
    pub host: String,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct Choice {
    pub host: Option<String>,
    pub reason: String,
    pub free_mb: Option<u64>,
    pub refusals: Vec<Refusal>,
    pub observations: BTreeMap<String, String>,
    /// The readings every host was judged on, refused hosts included.
    pub inputs: BTreeMap<String, String>,
    pub cpu_closed_hosts: BTreeSet<String>,
}

struct Fit {
    score: f64,
    free_mb: u64,
    detail: String,
}

fn resources(
    host: &HostReading,
    request: &Request,
    cpu_closed: &mut BTreeSet<String>,
) -> Result<Fit, String> {
    let policy = &request.policy;
    let class = request.class;
    let demand = request.demand_on(host);
    if !host.placement_open {
        return Err("placement closed".into());
    }
    if host.controller && class.heavy() {
        return Err("heavy command refused on controller".into());
    }
    if !host.reachable {
        return Err("unknown: host unreachable".into());
    }
    age(request.now, host.ts, "reading")?;
    host.capabilities
        .as_ref()
        .ok_or("unknown: readiness")?
        .require(class, request.now)?;

    let total = host
        .mem_total_mb
        .filter(|&n| n > 0)
        .ok_or("unknown: total memory")?;
    let available = host
        .mem_available_mb
        .filter(|&n| n <= total)
        .ok_or("unknown: available memory")?;
    let live: Vec<_> = request
        .reservations
        .iter()
        .filter(|r| {
            r.host == host.host
                && r.rss_mb < r.demand.mem_mb
                && request
                    .now
                    .checked_sub(r.created_at)
                    .is_some_and(|age| age < MAX_AGE_S)
        })
        .collect();
    let reserved = host.controller && !class.session();
    let mem_reserve = if reserved {
        policy.controller_mem_mb
    } else {
        0
    };
    let effective = effective_free_mb_from_promises(
        available,
        live.iter().map(|r| (r.demand.mem_mb, r.rss_mb)),
    );
    let need = host
        .mem_floor_mb
        .saturating_add(mem_reserve)
        .saturating_add(demand.mem_mb);
    let headroom = effective
        .checked_sub(need)
        .ok_or_else(|| format!("mem {effective} MiB < need {need} MiB"))?;

    let load = nonnegative(host.load1, "load1")?;
    let cpu = host
        .cpus
        .filter(|&cores| cores > 0)
        .ok_or("unknown: cores")? as f64;
    let reserve = if reserved {
        policy.controller_cores
    } else {
        0.0
    };
    let promised = live.iter().map(|r| r.demand.cores).sum::<f64>();
    let projected = (load + promised + demand.cores + reserve) / cpu;
    let ceiling = if class.heavy() {
        policy.strict_load
    } else {
        policy.loose_load
    };
    if policy
        .cpu_watermarks
        .closed(request.cpu_closed_hosts.contains(&host.host), load / cpu)
    {
        cpu_closed.insert(host.host.clone());
        return Err(format!("CPU closed at load/core {:.2}", load / cpu));
    }
    cpu_closed.remove(&host.host);
    if projected >= ceiling {
        return Err(format!("load/core {projected:.2} >= {ceiling:.2}"));
    }
    if class.heavy() {
        let psi_cpu = nonnegative(host.psi_cpu_avg10, "CPU pressure")?;
        if psi_cpu >= policy.max_psi_cpu {
            return Err(format!(
                "CPU pressure {psi_cpu:.2} >= {:.2}",
                policy.max_psi_cpu
            ));
        }
    }
    let swap_in = nonnegative(host.swap_in_pages_per_s, "swap-in rate")?;
    let psi_mem = nonnegative(host.psi_mem_avg10, "memory pressure")?;
    if swap_in > policy.max_swap_in || psi_mem > policy.max_psi_mem {
        return Err(format!(
            "swap-in {swap_in:.2} pages/s, memory pressure {psi_mem:.2}"
        ));
    }
    let work = disk_fraction(host.work_free_bytes, policy.work_floor_bytes, "work")?;
    let disk = if class.builds() {
        if host.cargo_slots_free == Some(0)
            || (policy.require_cargo_slot && host.cargo_slots_free.is_none())
        {
            return Err("cargo slot unavailable".into());
        }
        work.min(disk_fraction(
            host.cargo_free_bytes,
            policy.cargo_floor_bytes,
            "cargo",
        )?)
    } else {
        work
    };
    Ok(Fit {
        score: (headroom as f64 / total as f64)
            .min(ceiling - projected)
            .min(disk),
        free_mb: available,
        detail: format!(
            "admitted: {headroom} MiB after demand; load/core {projected:.2}; work free {} bytes",
            host.work_free_bytes.unwrap()
        ),
    })
}

fn disk_fraction(free: Option<u64>, floor: u64, kind: &str) -> Result<f64, String> {
    let free = free.ok_or_else(|| format!("unknown: {kind} disk free bytes"))?;
    let remaining = free
        .checked_sub(floor)
        .ok_or_else(|| format!("{kind} disk {free} bytes < floor {floor} bytes"))?;
    Ok(remaining as f64 / free.max(1) as f64)
}

/// Evaluate a frozen reading and already committed reservations. This call performs no I/O.
pub fn decide(request: &Request) -> Result<Choice, &'static str> {
    let p = &request.policy;
    if !p.cpu_watermarks.valid()
        || !request.demand.valid()
        || request.reservations.iter().any(|r| !r.demand.valid())
        || ![
            p.controller_cores,
            p.strict_load,
            p.loose_load,
            p.max_psi_cpu,
            p.max_psi_mem,
            p.max_swap_in,
        ]
        .into_iter()
        .all(|n| n.is_finite() && n > 0.0)
    {
        return Err("invalid placement demand or policy");
    }
    let mut seen = BTreeSet::new();
    let mut observations = BTreeMap::new();
    let mut inputs = BTreeMap::new();
    let mut cpu_closed_hosts = request.cpu_closed_hosts.clone();
    let mut refusals = Vec::new();
    let mut fits = Vec::new();
    for host in &request.hosts {
        if !valid_host(&host.host) || !seen.insert(&host.host) {
            return Err("invalid or duplicate placement host");
        }
        inputs.insert(host.host.clone(), host.inputs());
        match resources(host, request, &mut cpu_closed_hosts) {
            Ok(fit) => {
                observations.insert(host.host.clone(), fit.detail.clone());
                fits.push((host, fit));
            }
            Err(reason) => refusals.push(Refusal {
                host: host.host.clone(),
                reason,
            }),
        }
    }
    let tier = |host: &HostReading| {
        if request.class.session() {
            (!host.controller, host.placement_fallback)
        } else {
            (host.controller, host.placement_fallback)
        }
    };
    let order = |host: &HostReading| {
        p.tie_order
            .iter()
            .position(|id| id == &host.host)
            .unwrap_or(usize::MAX)
    };
    fits.sort_by(|(a, left), (b, right)| {
        tier(a)
            .cmp(&tier(b))
            .then_with(|| right.score.total_cmp(&left.score))
            .then_with(|| order(a).cmp(&order(b)))
            .then_with(|| a.host.cmp(&b.host))
    });
    refusals.sort_by(|a, b| a.host.cmp(&b.host));
    let best = fits.first().map(|(host, fit)| {
        fits.iter()
            .find(|(other, alt)| {
                tier(host) == tier(other)
                    && alt.score >= fit.score * 0.9
                    && request.last_host.as_deref() == Some(other.host.as_str())
            })
            .unwrap_or_else(|| &fits[0])
    });
    Ok(Choice {
        host: best.map(|(host, _)| host.host.clone()),
        reason: best.map_or_else(
            || "queue: no host admits".into(),
            |(_, fit)| fit.detail.clone(),
        ),
        free_mb: best.map(|(_, fit)| fit.free_mb),
        refusals,
        observations,
        inputs,
        cpu_closed_hosts,
    })
}
