use super::live::{binary_live, read_live, unit_live, unit_revision, HostFacts, Live, UnitProof};
use super::stamp::ArtifactRecord;
use super::systemd::Systemctl;
use super::{Manifest, Scope};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Facts {
    files: BTreeMap<PathBuf, Vec<u8>>,
    proof: Option<UnitProof>,
    artifacts: BTreeMap<String, ArtifactRecord>,
    executable: BTreeSet<PathBuf>,
}

impl HostFacts for Facts {
    fn read_file(&self, path: &Path) -> Result<Vec<u8>, String> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| format!("unreadable {}", path.display()))
    }

    fn unit_proof(&self, _: Scope, _: &str) -> Result<Option<UnitProof>, String> {
        Ok(self.proof.clone())
    }

    fn home(&self) -> &Path {
        Path::new("/fixture-home")
    }

    fn release_stamp(&self) -> Option<&str> {
        Some("current")
    }

    fn artifact_record(&self, name: &str) -> Option<&ArtifactRecord> {
        self.artifacts.get(name)
    }

    fn executable_hash(&self, path: &Path) -> Result<String, String> {
        if !self.executable.contains(path) {
            return Err(format!("{} is missing or not executable", path.display()));
        }
        self.read_file(path).map(|bytes| hash(&bytes))
    }
}

#[derive(Default)]
struct Manager {
    user: BTreeMap<String, String>,
    system: BTreeMap<String, String>,
}

impl Systemctl for Manager {
    fn show(&self, scope: Scope, unit: &str) -> Result<String, String> {
        let rows = match scope {
            Scope::User => &self.user,
            Scope::System => &self.system,
        };
        rows.get(unit)
            .cloned()
            .ok_or_else(|| "systemd unavailable".into())
    }
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn file(facts: &mut Facts, name: &str, content: &[u8]) {
    facts.files.insert(name.into(), content.into());
}

fn shown(name: &str, active: &str) -> String {
    format!("LoadState=loaded\nNeedDaemonReload=no\nFragmentPath=/units/{name}\nActiveState={active}\nInvocationID=f17e\n")
}

fn manifest(scope: &str, files: &str, installer: &str) -> Manifest {
    Manifest::parse(&format!(
        "[[unit]]\nname='sample'\nscope='{scope}'\nfiles={files}\nhosts=['all']\nfirst_run='sample'\n{installer}"
    )).unwrap()
}

fn observe(manifest: &Manifest, facts: &Facts, manager: &Manager) -> Live {
    unit_live(&manifest.unit[0], Path::new("checkout"), manager, facts)
        .map_or_else(|issue| issue.0, |()| Live::Live)
}

#[test]
fn loaded_fragment_hash_mismatch_is_stale_in_both_scopes() {
    for (scope, manager_scope) in [("user", Scope::User), ("system", Scope::System)] {
        let manifest = manifest(scope, "['sample.service']", "");
        let mut facts = Facts::default();
        let mut manager = Manager::default();
        let show = shown("sample.service", "active");
        let output = match manager_scope {
            Scope::User => &mut manager.user,
            Scope::System => &mut manager.system,
        };
        output.insert("sample.service".into(), show.clone());
        file(
            &mut facts,
            "checkout/deploy/systemd/sample.service",
            b"current",
        );
        file(&mut facts, "/units/sample.service", b"old");
        assert_eq!(observe(&manifest, &facts, &manager), Live::Stale);

        file(&mut facts, "/units/sample.service", b"current");
        assert_eq!(observe(&manifest, &facts, &manager), Live::Unknown);
        let members = BTreeMap::from([("sample.service".into(), hash(b"current"))]);
        facts.proof = Some(UnitProof {
            sources: members.clone(),
            installed: members,
            invocation: "f17e".into(),
        });
        assert_eq!(observe(&manifest, &facts, &manager), Live::Live);
        let output = match manager_scope {
            Scope::User => &mut manager.user,
            Scope::System => &mut manager.system,
        };
        output.insert(
            "sample.service".into(),
            show.replace("Reload=no", "Reload=yes"),
        );
        assert_eq!(observe(&manifest, &facts, &manager), Live::Stale);
    }
}

#[test]
fn active_timer_requires_a_completed_successful_service_run() {
    let manifest = manifest("user", "['sample.timer', 'sample.service']", "");
    let mut manager = Manager::default();
    let mut facts = Facts::default();
    let mut hashes = BTreeMap::new();
    for name in ["sample.timer", "sample.service"] {
        file(
            &mut facts,
            &format!("checkout/deploy/systemd/{name}"),
            name.as_bytes(),
        );
        file(&mut facts, &format!("/units/{name}"), name.as_bytes());
        hashes.insert(name.to_string(), hash(name.as_bytes()));
    }
    facts.proof = Some(UnitProof {
        sources: hashes.clone(),
        installed: hashes,
        invocation: "f17e".into(),
    });
    manager
        .user
        .insert("sample.timer".into(), shown("sample.timer", "active"));
    for (activity, result, status, start, exit, invocation, expected) in [
        ("activating", "success", "0", 12, 12, "f17e", Live::Inactive),
        ("active", "success", "0", 12, 12, "f17e", Live::Inactive),
        ("inactive", "success", "0", 12, 12, "f17e", Live::Live),
        ("inactive", "exit-code", "0", 12, 12, "f17e", Live::Inactive),
        ("inactive", "success", "1", 12, 12, "f17e", Live::Inactive),
        ("inactive", "success", "0", 12, 11, "f17e", Live::Inactive),
        ("inactive", "success", "", 12, 12, "f17e", Live::Inactive),
        ("inactive", "success", "0", 0, 0, "f17e", Live::Inactive),
        ("inactive", "success", "0", 12, 0, "f17e", Live::Inactive),
        ("inactive", "success", "0", 12, 12, "bad1", Live::Stale),
    ] {
        let service = shown("sample.service", activity).replace("f17e", invocation);
        manager.user.insert("sample.service".into(), format!(
            "{service}Result={result}\nExecMainStatus={status}\nExecMainStartTimestampMonotonic={start}\nExecMainExitTimestampMonotonic={exit}\n"
        ));
        assert_eq!(
            observe(&manifest, &facts, &manager),
            expected,
            "{activity} {result} {status} {start} {exit} {invocation}"
        );
    }
}

#[test]
fn unreadable_systemd_is_counted_as_not_live() {
    let manifest = manifest("user", "['sample.service']", "");
    let mut facts = Facts::default();
    file(
        &mut facts,
        "checkout/deploy/systemd/sample.service",
        b"current",
    );
    assert_eq!(
        observe(&manifest, &facts, &Manager::default()),
        Live::Unknown
    );
}

#[test]
fn rendered_family_requires_matching_source_and_output_proof() {
    let manifest = manifest("user", "['sample.service.in']", "[unit.installer]\nvia='deploy/bootstrap.sh'\nstep='render sample'\nrenders=['rendered.service']\nenable='rendered.service'\n");
    let mut facts = Facts::default();
    let mut manager = Manager::default();
    manager.user.insert(
        "rendered.service".into(),
        shown("rendered.service", "active"),
    );
    let source = "checkout/deploy/systemd/sample.service.in";
    let output = "/units/rendered.service";
    file(&mut facts, source, b"template");
    file(&mut facts, output, b"rendered");
    let checkout = Path::new("checkout");
    let family = &manifest.unit[0];
    assert!(unit_revision(family, checkout, &manager, &facts).is_err());
    facts.proof = Some(UnitProof {
        sources: BTreeMap::from([("sample.service.in".into(), hash(b"template"))]),
        installed: BTreeMap::from([("rendered.service".into(), hash(b"rendered"))]),
        invocation: "f17e".into(),
    });
    assert!(unit_revision(family, checkout, &manager, &facts).is_ok());
    file(&mut facts, source, b"new template");
    assert_eq!(observe(&manifest, &facts, &manager), Live::Stale);
    file(&mut facts, source, b"template");
    file(&mut facts, output, b"wrong rendered content");
    assert_eq!(observe(&manifest, &facts, &manager), Live::Stale);
}

fn binary_status(paths: &str, roles: &[&str], facts: &Facts) -> Live {
    let manifest = Manifest::parse(&format!(
        "[[binary]]\npackage='sample'\nbin='sample'\nhosts=['all']\nfirst_run='sample'\n{paths}"
    ))
    .unwrap();
    let roles = roles.iter().map(|role| role.to_string()).collect();
    binary_live(&manifest.binary[0], &roles, facts).map_or_else(|issue| issue.0, |()| Live::Live)
}

fn installed_sample() -> (Facts, PathBuf) {
    let artifact = crate::host_sync::release::executable("sample");
    let path = Path::new("/fixture-home/.local/bin").join(&artifact);
    let mut facts = Facts::default();
    facts.files.insert(path.clone(), b"current binary".to_vec());
    facts.executable.insert(path.clone());
    facts.artifacts.insert(
        artifact,
        ArtifactRecord {
            sha256: hash(b"current binary"),
            release_stamp: "current".into(),
        },
    );
    (facts, path)
}

#[test]
fn binary_without_explicit_paths_checks_the_release_user_copy() {
    let (mut facts, path) = installed_sample();
    assert_eq!(binary_status("", &[], &facts), Live::Live);
    assert_eq!(
        binary_status(
            "install_paths=[{path='/fixture/bin/sample',hosts=['wsl']}]",
            &["worker"],
            &facts
        ),
        Live::Unknown
    );
    facts.files.insert(path.clone(), b"changed".to_vec());
    assert_eq!(binary_status("", &[], &facts), Live::Stale);
    facts.files.remove(&path);
    assert_eq!(binary_status("", &[], &facts), Live::Stale);
    facts.files.insert(path.clone(), b"current binary".to_vec());
    facts.executable.remove(&path);
    assert_eq!(binary_status("", &[], &facts), Live::Stale);
}

#[test]
fn current_user_copy_and_stale_system_copy_are_stale() {
    let (mut facts, path) = installed_sample();
    let system = PathBuf::from("/fixture/bin/sample");
    let paths = format!(
        "install_paths=[{{path='~/.local/bin/{}',hosts=['all']}},{{path='/fixture/bin/sample',hosts=['wsl']}}]",
        path.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(binary_status(&paths, &["worker"], &facts), Live::Live);
    assert_eq!(binary_status(&paths, &["wsl"], &facts), Live::Stale);
    facts
        .files
        .insert(system.clone(), b"current binary".to_vec());
    assert_eq!(binary_status(&paths, &["wsl"], &facts), Live::Stale);
    facts.executable.insert(system.clone());
    assert_eq!(binary_status(&paths, &["wsl"], &facts), Live::Live);
    facts.files.insert(system, b"old binary".to_vec());
    assert_eq!(binary_status(&paths, &["wsl"], &facts), Live::Stale);
}

#[test]
fn missing_artifact_record_is_stale() {
    let (mut facts, _) = installed_sample();
    let name = crate::host_sync::release::executable("sample");
    let mut record = facts.artifacts.remove(&name).unwrap();
    facts.artifacts.insert("unrelated".into(), record.clone());
    assert_eq!(binary_status("", &[], &facts), Live::Stale);
    record.release_stamp = "old".into();
    facts.artifacts.insert(name, record);
    assert_eq!(binary_status("", &[], &facts), Live::Stale);
}

#[test]
fn read_live_excludes_role_applicable_families_the_deploy_plan_skips() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = Manifest::load_from_repo(&repo).unwrap();
    let marked = crate::land::deploy_derive::Index::at(&repo, "HEAD")
        .unwrap()
        .crates
        .marked;
    let roles = BTreeSet::from(["keeper".into()]);
    let entries = read_live(
        &manifest,
        &marked,
        &repo,
        &roles,
        &Manager::default(),
        &Facts::default(),
    );
    let applicable_units = manifest.units_for(&roles);
    for name in ["liveness-watchdog", "pganchor", "stall-watchdog"] {
        assert!(applicable_units.iter().any(|entry| entry.name == name));
        assert!(
            !entries
                .iter()
                .any(|entry| entry.key == format!("unit:{name}")),
            "{name} unexpectedly produced evidence"
        );
    }
    let applicable_binaries = manifest.binaries_for(&roles);
    assert!(applicable_binaries.contains(&("plangraph-cli", "host-sync")));
    assert!(!entries
        .iter()
        .any(|entry| entry.key == "binary:plangraph-cli/host-sync"));
    assert!(applicable_binaries.contains(&("pg-worker-core", "pg-live-probe")));
    assert!(!entries
        .iter()
        .any(|entry| entry.key == "binary:pg-worker-core/pg-live-probe"));
    assert!(entries.iter().any(|entry| entry.key == "unit:pg-feeder"));
    assert!(!entries
        .iter()
        .any(|entry| entry.key == "unit:pg-snapshot-pull"));
    assert!(entries
        .iter()
        .any(|entry| entry.key == "binary:plangraph-cli/plangraph"));
    assert!(entries
        .iter()
        .any(|entry| entry.key == "binary:pg-keeper-backup/pg-keeper-backup"));
}
