//! Native argument and required-seat policy for the legacy planner transport.

use pg_worker_core::writer_families::{keeper_families, python_command};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashSet, io, process::Command};

const PLAN_REVIEW_MODELS: &[&str] = &[
    "gemini-4-hydrogen-",
    "gemini-4-neon-",
    "gemini-4-argon-low",
    "gemini-4-argon-medium",
    "claude-sonnet-5-5-high",
];

/// Match the bare Antigravity model across provider prefixes and effort variants.
fn review_plan_mode(model: Option<&str>) -> bool {
    let model = model.unwrap_or_default().to_ascii_lowercase();
    let bare = model.strip_prefix("agy/").unwrap_or(&model);
    PLAN_REVIEW_MODELS
        .iter()
        .any(|prefix| bare.starts_with(prefix))
}

#[derive(Deserialize)]
struct Agy {
    role: String,
    tool_mode: String,
    model: Option<String>,
    review_settings: String,
}

impl Agy {
    /// Build the headless argument list from the admitted role and model profile.
    fn argv(self) -> Result<Vec<String>, String> {
        let mut argv = vec!["agy".into()];
        if self.role == "review" {
            if review_plan_mode(self.model.as_deref()) {
                argv.extend(["--mode".into(), "plan".into()]);
            }
            argv.extend(["--settings".into(), self.review_settings]);
        } else if self.tool_mode == "tools"
            && matches!(self.role.as_str(), "implement" | "research" | "orchestrate")
        {
            let mut settings: Value =
                serde_json::from_str(&self.review_settings).map_err(|error| error.to_string())?;
            let allow = settings
                .get_mut("permissions")
                .and_then(|permissions| permissions.get_mut("allow"))
                .and_then(Value::as_array_mut)
                .ok_or("review settings have no permission list")?;
            if self.role != "research" {
                allow.extend([
                    json!("write_to_file(*)"),
                    json!("replace_file_content(*)"),
                    json!("multi_replace_file_content(*)"),
                ]);
            }
            settings["toolPermission"] = json!("proceed-in-sandbox");
            argv.extend([
                "--mode".into(),
                "accept-edits".into(),
                "--sandbox".into(),
                "--settings".into(),
                settings.to_string(),
            ]);
        }
        if let Some(model) = self.model.filter(|model| !model.is_empty()) {
            argv.extend(["--model".into(), model]);
        }
        argv.extend(
            [
                "-p",
                "",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ]
            .map(str::to_owned),
        );
        Ok(argv)
    }
}

#[derive(Deserialize)]
struct RequiredSeats {
    families: Vec<String>,
    writers: Vec<String>,
}

/// Select two distinct canonical families from the admitted list, or return no seats.
pub(crate) fn selected_seats(
    families: &[String],
    excluded: &[String],
    python: &dyn Fn() -> Command,
) -> Result<Vec<usize>, String> {
    let names = [families, excluded].concat();
    let canonical = keeper_families(&names, python)?;
    if names.iter().any(|name| !canonical.contains_key(name)) {
        return Err("refused: incomplete keeper family table".into());
    }
    let mut seen: HashSet<&str> = excluded
        .iter()
        .map(|name| canonical[name].as_str())
        .collect();
    let mut selected = Vec::new();
    for (index, name) in families.iter().enumerate() {
        let family = canonical[name].as_str();
        if !matches!(family, "" | "unknown") && seen.insert(family) {
            selected.push(index);
            if selected.len() == 2 {
                return Ok(selected);
            }
        }
    }
    Ok(Vec::new())
}

#[derive(Deserialize)]
struct QuotaLeg {
    leg: String,
    models: Vec<String>,
}

impl QuotaLeg {
    /// Identify a bare native model or one of its effort variants.
    fn is_agy(&self) -> bool {
        self.models.iter().any(|model| {
            self.leg
                .strip_prefix(model)
                .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('-'))
        })
    }
}

/// Read admitted routing facts from stdin and return the selected JSON argv or seat indexes.
pub fn run(args: &[String]) -> i32 {
    let input = io::stdin().lock();
    let result = match args.first().map(String::as_str).filter(|_| args.len() == 1) {
        Some("agy-argv") => serde_json::from_reader::<_, Agy>(input)
            .map_err(|error| error.to_string())
            .and_then(Agy::argv)
            .map(|argv| json!(argv)),
        Some("required-seats") => serde_json::from_reader::<_, RequiredSeats>(input)
            .map_err(|error| error.to_string())
            .and_then(|request| {
                selected_seats(&request.families, &request.writers, &|| {
                    python_command(None)
                })
            })
            .map(|indices| json!(indices)),
        Some("agy-quota-leg") => serde_json::from_reader::<_, QuotaLeg>(input)
            .map(|request| json!(request.is_agy()))
            .map_err(|error| error.to_string()),
        _ => {
            eprintln!("usage: plangraph routing-policy agy-argv|required-seats|agy-quota-leg");
            return 2;
        }
    };
    match result {
        Ok(answer) => {
            println!("{answer}");
            0
        }
        Err(error) => {
            eprintln!("routing-policy: invalid input ({error})");
            2
        }
    }
}
