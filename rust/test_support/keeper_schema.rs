//! Executable registry fixtures for Keeper schema gates.

/// Build a fixture with the production registry's frozen dataclass and tuple shape.
pub fn registry(versions: impl IntoIterator<Item = u32>) -> String {
    let entries: String = versions
        .into_iter()
        .map(|version| format!("    Migration({version}, 'fixture', 'select 1'),\n"))
        .collect();
    format!(
        "from dataclasses import dataclass

@dataclass(frozen=True)
class Migration:
    version: int
    name: str
    sql: str

MIGRATIONS = (
{entries})
LATEST = MIGRATIONS[-1].version
"
    )
}
