//! Dispatch-side cache of probe replies. The caller supplies local or remote transport.
use super::reading::MAX_AGE_S;
use crate::host_probe::HostProbe;
use std::collections::BTreeMap;

const CACHE_MS: u64 = 30_000;

#[derive(Clone, Debug)]
pub struct Measurement {
    pub probe: HostProbe,
    pub swap_in_pages_per_s: Option<f64>,
}

#[derive(Default)]
pub struct ProbeCache {
    latest: BTreeMap<String, (u64, Measurement)>,
}

impl ProbeCache {
    /// Cache an eligible sample for at most 30 s. Transport failures are unknown.
    /// Two observations of a nondecreasing vmstat counter are needed for a rate.
    pub fn read(
        &mut self,
        host: &str,
        now_ms: u64,
        probe: impl FnOnce() -> Option<HostProbe>,
    ) -> Option<Measurement> {
        let previous = self.latest.get(host);
        let current = |probe: &HostProbe| {
            let age = now_ms.checked_sub(probe.ts_ms)?;
            (probe.host_id == host && age <= MAX_AGE_S * 1000).then_some(())
        };
        if let Some((received, measurement)) = previous {
            if now_ms
                .checked_sub(*received)
                .is_some_and(|age| age < CACHE_MS)
                && current(&measurement.probe).is_some()
            {
                return Some(measurement.clone());
            }
        }
        let probe = probe()?;
        current(&probe)?;
        let swap_in_pages_per_s = previous.and_then(|(_, prior)| {
            let elapsed = probe.ts_ms.checked_sub(prior.probe.ts_ms)?;
            if elapsed == 0 || elapsed > MAX_AGE_S * 1000 {
                return None;
            }
            let pages = probe
                .swap_in_pages?
                .checked_sub(prior.probe.swap_in_pages?)?;
            Some(pages as f64 * 1000.0 / elapsed as f64)
        });
        let result = Measurement {
            probe,
            swap_in_pages_per_s,
        };
        self.latest.insert(host.into(), (now_ms, result.clone()));
        Some(result)
    }
}
