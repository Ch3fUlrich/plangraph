use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

const USAGE: &str = "usage: plangraph skill <fit|check> SOURCE PROJECT NAME";
const GENERAL_END: &str = "\n<!-- end general skill -->\n";
const VERSION_FIELD: &str = "General version: ";

/// Create a project reference or check it for drift against the supplied source checkout.
pub(crate) fn run(args: &[String]) -> i32 {
    if args == ["--help"] {
        println!("{USAGE}");
        return 0;
    }
    let [action, source, project, name] = args else {
        eprintln!("{USAGE}");
        return 2;
    };
    if !matches!(action.as_str(), "fit" | "check") {
        eprintln!("{USAGE}");
        return 2;
    }
    if !valid_name(name) {
        eprintln!("plangraph skill: invalid skill name {name:?}");
        return 2;
    }
    match run_fit(action, Path::new(source), Path::new(project), name) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("plangraph skill {action} {name}: {error}");
            2
        }
    }
}

/// Require a skill identifier that can be used as a single portable path component.
fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// Read the marked general text and apply the requested operation to the project skill.
fn run_fit(action: &str, source: &Path, project: &Path, name: &str) -> Result<i32, String> {
    if !project.is_dir() {
        return Err(format!(
            "{}: expected a project directory",
            project.display()
        ));
    }
    let source_ref = format!("skills/{name}/SKILL.md");
    let source_file = source.join(&source_ref);
    let document = read(&source_file)?.replace("\r\n", "\n");
    let (general, _) = document
        .split_once(GENERAL_END)
        .ok_or_else(|| format!("{}: missing general skill marker", source_file.display()))?;
    let description = general_description(general, name).ok_or_else(|| {
        format!(
            "{}: expected matching name, description, and a Project fit section",
            source_file.display()
        )
    })?;
    let description = serde_json::to_string(&description).map_err(|error| error.to_string())?;
    let version = format!("sha256:{:x}", Sha256::digest(general.as_bytes()));
    let reference = format!("General skill: `{source_ref}`");
    let destination = project.join(".claude").join(&source_ref);
    if action == "check" {
        return check(&destination, name, &reference, &version);
    }

    let fitted = format!(
        "---\nname: {name}\ndescription: {description}\n---\n\n\
         # {name}\n\n{reference}\n\n{VERSION_FIELD}{version}\n\n\
         Load the named general skill from the project's Plangraph source checkout.\n\
         Read through its Project fit section up to the end general skill marker.\n\n\
         ## Project fit\n\n\
         Fill in the project settings requested by the general skill.\n"
    );
    create_fit(&destination, fitted.as_bytes())
        .map_err(|error| format!("{}: {error}", destination.display()))?;
    println!("FITTED {name} {version} {}", destination.display());
    Ok(0)
}

/// Extract the source trigger, requiring a matching name and a portable fit section.
fn general_description(general: &str, name: &str) -> Option<String> {
    let (header, body) = plangraph_cli::evidence::yaml_front_matter(general).ok()?;
    if header.as_mapping_get("name")?.as_str()? != name
        || !body.lines().any(|line| line == "## Project fit")
    {
        return None;
    }
    header
        .as_mapping_get("description")?
        .as_str()
        .filter(|description| !description.trim().is_empty())
        .map(str::to_owned)
}

/// Read a skill file with a diagnostic that identifies the failed input.
fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// Publish a complete new file while preserving any existing project skill.
fn create_fit(path: &Path, contents: &[u8]) -> io::Result<()> {
    let directory = path.parent().expect("skill path has a parent directory");
    fs::create_dir_all(directory)?;
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    staged.write_all(contents)?;
    staged.persist_noclobber(path)?;
    Ok(())
}

/// Compare the stored version with the current general text without writing the fit.
fn check(path: &Path, name: &str, reference: &str, current: &str) -> Result<i32, String> {
    let fitted = read(path)?;
    let mut versions = fitted
        .lines()
        .filter_map(|line| line.strip_prefix(VERSION_FIELD));
    let recorded = versions
        .next()
        .filter(|version| valid_version(version))
        .filter(|_| versions.next().is_none());
    let Some(recorded) = recorded.filter(|_| fitted.lines().any(|line| line == reference)) else {
        return Err(format!(
            "{}: expected {reference} and one {VERSION_FIELD}sha256 revision",
            path.display()
        ));
    };
    if recorded == current {
        println!("CURRENT {name} {current}");
        Ok(0)
    } else {
        println!("DRIFT {name} fitted={recorded} current={current}");
        Ok(1)
    }
}

/// Recognize the exact lowercase SHA-256 version syntax written by this command.
fn valid_version(version: &str) -> bool {
    version.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    })
}

/// Every advertised reusable skill can generate a project fit.
#[test]
fn advertised_skills_support_project_fit() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for name in [
        "coding-principles",
        "plangraph-planning",
        "test-coverage",
        "review",
        "parallel-work",
        "research",
    ] {
        let project = tempfile::tempdir().unwrap();
        assert_eq!(run_fit("fit", &root, project.path(), name), Ok(0), "{name}");
    }
}
