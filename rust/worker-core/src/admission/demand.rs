use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunClass {
    SessionOrchestrate,
    SessionAttended,
    Writer,
    Reviewer,
    ReviewerBuild,
    Research,
    PythonTask,
    CargoCheck,
    CargoTest,
    ReleaseBuild,
    PytestShard,
}

impl RunClass {
    /// Classify direct command invocations at the hand-run boundary.
    pub fn heavy_command(command: &[String]) -> bool {
        let Some((program, args)) = command.split_first() else {
            return false;
        };
        let name = std::path::Path::new(program)
            .file_name()
            .and_then(|name| name.to_str());
        let args = if args.first().is_some_and(|arg| arg.starts_with('+')) {
            &args[1..]
        } else {
            args
        };
        if matches!(args, [arg] if matches!(arg.as_str(), "--version" | "-V" | "--help" | "-h")) {
            return false;
        }
        match name {
            // An unrecognized Cargo alias can invoke a build.
            Some("cargo") => !matches!(
                args.first().map(String::as_str),
                Some("metadata" | "tree" | "help")
            ),
            Some("rustc" | "cargo-nextest" | "pytest") => true,
            Some("python" | "python3") => {
                matches!(args, [module, pytest, ..] if module == "-m" && pytest == "pytest")
            }
            _ => false,
        }
    }

    pub(crate) fn builds(self) -> bool {
        matches!(
            self,
            Self::ReviewerBuild | Self::CargoCheck | Self::CargoTest | Self::ReleaseBuild
        )
    }

    pub(crate) fn session(self) -> bool {
        matches!(self, Self::SessionOrchestrate | Self::SessionAttended)
    }

    pub(crate) fn heavy(self) -> bool {
        self.builds() || self == Self::PytestShard
    }

    pub(crate) fn uses_harness(self) -> bool {
        self.session()
            || matches!(
                self,
                Self::Writer | Self::Reviewer | Self::ReviewerBuild | Self::Research
            )
    }

    pub(crate) fn needs_trust(self) -> bool {
        self.session() || self == Self::Writer
    }

    pub(crate) fn needs_keeper(self) -> bool {
        self.session() || self == Self::Writer
    }

    /// Seed memory from the existing role ramp. Cores are supplied by policy.
    pub fn seed(self, warmup: &crate::hosts::Warmup, cores: f64) -> Option<Demand> {
        let role = match self {
            Self::SessionOrchestrate | Self::SessionAttended => "session",
            Self::Writer => "implement",
            Self::Reviewer | Self::ReviewerBuild => "review",
            Self::Research => "research",
            _ => return None,
        };
        let demand = Demand {
            mem_mb: *warmup.ramp_mb.get(role)?,
            cores,
        };
        demand.valid().then_some(demand)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Demand {
    pub mem_mb: u64,
    pub cores: f64,
}

impl Demand {
    pub(crate) fn valid(self) -> bool {
        self.mem_mb > 0 && self.cores.is_finite() && self.cores > 0.0
    }
}
