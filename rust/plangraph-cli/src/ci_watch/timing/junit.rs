//! Duration advisories from the JUnit report and nextest's CI timeout configuration.
use quick_xml::{
    events::{BytesStart, Event},
    Reader,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

const JUNIT_CAP: u64 = 16 * 1024 * 1024;
pub(super) const THRESHOLD: f64 = 0.6;

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SlowTest {
    pub(super) name: String,
    pub(super) elapsed_secs: f64,
    pub(super) limit_secs: f64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Timing {
    Missing,
    Unavailable {
        reason: String,
    },
    Measured {
        test_count: usize,
        slow: Vec<SlowTest>,
    },
}

/// Read the configured nextest CI limit, refusing configurations with test-specific overrides.
pub(super) fn nextest_limit(config: &str) -> Result<f64, String> {
    let config: toml::Value =
        toml::from_str(config).map_err(|_| "invalid nextest configuration")?;
    let profiles = config.get("profile").ok_or("nextest profiles absent")?;
    let default = profiles
        .get("default")
        .ok_or("nextest default profile absent")?;
    let ci = profiles.get("ci").ok_or("nextest CI profile absent")?;
    if [ci, default]
        .iter()
        .any(|profile| profile.get("overrides").is_some())
        || ci.get("inherits").is_some()
    {
        return Err("nextest uses test-specific or inherited limits".into());
    }
    let settings = ci
        .get("slow-timeout")
        .or_else(|| default.get("slow-timeout"))
        .ok_or("nextest test limit absent")?;
    let period = settings
        .get("period")
        .and_then(toml::Value::as_str)
        .ok_or("nextest test period absent")?;
    let repetitions = settings
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .filter(|count| *count > 0)
        .ok_or("nextest termination count absent")?;
    let (value, scale) = [("ms", 0.001), ("s", 1.0), ("m", 60.0), ("h", 3600.0)]
        .into_iter()
        .find_map(|(unit, scale)| period.strip_suffix(unit).map(|value| (value, scale)))
        .ok_or("unsupported nextest period")?;
    value
        .parse::<f64>()
        .ok()
        .map(|value| value * scale * repetitions as f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or("invalid nextest test limit".into())
}

/// Read the testcase identity and elapsed seconds from one nextest JUnit row.
fn case(reader: &Reader<&[u8]>, event: &BytesStart<'_>) -> Result<(String, f64), &'static str> {
    let mut name = None;
    let mut class = None;
    let mut seconds = None;
    for attribute in event.attributes() {
        let attribute = attribute.map_err(|_| "invalid JUnit attribute")?;
        let value = attribute
            .decode_and_unescape_value(reader.decoder())
            .map_err(|_| "invalid JUnit value")?;
        match attribute.key.as_ref() {
            b"name" => name = Some(value.into_owned()),
            b"classname" => class = Some(value.into_owned()),
            b"time" => {
                seconds = value
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v >= 0.0)
            }
            _ => (),
        }
    }
    let name = name
        .filter(|v| !v.is_empty())
        .ok_or("JUnit testcase missing name")?;
    let full = match class.filter(|v| !v.is_empty()) {
        Some(class) => format!("{class}::{name}"),
        None => name,
    };
    Ok((full, seconds.ok_or("JUnit testcase missing valid time")?))
}

/// Report test cases strictly above the threshold. Missing files carry their own status.
pub(super) fn inspect(path: &Path, limit: f64) -> Timing {
    match File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            match file.take(JUNIT_CAP + 1).read_to_end(&mut bytes) {
                Ok(size) if size as u64 <= JUNIT_CAP => {
                    parse(&bytes, limit).unwrap_or_else(|reason| Timing::Unavailable {
                        reason: reason.into(),
                    })
                }
                Ok(_) => Timing::Unavailable {
                    reason: "JUnit file exceeds size limit".into(),
                },
                Err(_) => Timing::Unavailable {
                    reason: "cannot read JUnit file".into(),
                },
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Timing::Missing,
        Err(_) => Timing::Unavailable {
            reason: "cannot open JUnit file".into(),
        },
    }
}

/// Read a JUnit document and retain the longest successful timing for each test identity.
fn parse(xml: &[u8], limit: f64) -> Result<Timing, &'static str> {
    let mut reader = Reader::from_reader(xml);
    let mut depth = 0usize;
    let mut root = false;
    let mut current = None;
    let mut test_count = 0;
    let mut slow = std::collections::BTreeMap::<String, f64>::new();
    let mut observe = |name: String, elapsed: f64| {
        test_count += 1;
        if elapsed > limit * THRESHOLD {
            slow.entry(super::logs::scrub(&name))
                .and_modify(|value| *value = value.max(elapsed))
                .or_insert(elapsed);
        }
    };
    loop {
        match reader.read_event().map_err(|_| "invalid JUnit XML")? {
            Event::Start(element) => {
                if depth == 0 {
                    if root || !matches!(element.name().as_ref(), b"testsuites" | b"testsuite") {
                        return Err("invalid JUnit root");
                    }
                    root = true;
                }
                depth += 1;
                match element.name().as_ref() {
                    b"testcase" if current.is_none() => {
                        current = Some((depth, case(&reader, &element), true))
                    }
                    b"failure" | b"error" | b"skipped" if current.is_some() => {
                        if let Some((_, _, passed)) = &mut current {
                            *passed = false;
                        }
                    }
                    _ => (),
                }
            }
            Event::Empty(element) => match element.name().as_ref() {
                b"testsuite" | b"testsuites" if depth == 0 && !root => root = true,
                b"testcase" if depth > 0 && current.is_none() => {
                    let (name, elapsed) = case(&reader, &element)?;
                    observe(name, elapsed);
                }
                b"failure" | b"error" | b"skipped" => {
                    if let Some((_, _, passed)) = &mut current {
                        *passed = false;
                    }
                }
                _ if depth == 0 => return Err("invalid JUnit root"),
                _ => (),
            },
            Event::End(_) => {
                if current
                    .as_ref()
                    .is_some_and(|(level, _, _)| *level == depth)
                {
                    if let Some((_, result, true)) = current.take() {
                        let (name, elapsed) = result?;
                        observe(name, elapsed);
                    }
                }
                depth = depth.checked_sub(1).ok_or("invalid JUnit XML")?;
            }
            Event::DocType(_) => return Err("DTD is not supported in JUnit"),
            Event::Eof if root && depth == 0 => break,
            Event::Eof => return Err("incomplete JUnit XML"),
            _ => (),
        }
    }
    let mut slow: Vec<_> = slow
        .into_iter()
        .map(|(name, elapsed_secs)| SlowTest {
            name,
            elapsed_secs,
            limit_secs: limit,
        })
        .collect();
    slow.sort_by(|a, b| {
        b.elapsed_secs
            .total_cmp(&a.elapsed_secs)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(Timing::Measured { test_count, slow })
}
