#[path = "../../test_support/python.rs"]
mod test_python;

#[test]
fn resolver_reports_the_seed_loaded_by_each_process() {
    let output = test_python::command()
        .args([
            "-P",
            "-c",
            r#"
import os
import subprocess
import sys
import tempfile
from pathlib import Path

home = tempfile.TemporaryDirectory()
os.environ["HOME"] = home.name
for suffix in ("CONFIG", "STATE", "CACHE"):
    os.environ[f"XDG_{suffix}_HOME"] = str(Path(home.name) / suffix.lower())
from plangraph.planner.legs import DEFAULT_LEGS, LEAD_WRITER
from plangraph.planner.routing import plan_spawn
from plangraph.routing_support import catalog_db, resolver

lead = next(leg for leg in DEFAULT_LEGS if leg.id == LEAD_WRITER)

def successful_plan(**kwargs):
    plan = plan_spawn(
        {"estimate_tokens": 1000}, role="implement", legs=(lead,),
        leg_reader=lambda *_args, **_kwargs: {"state": "available"}, **kwargs,
    )
    assert plan.error is None and plan.first_leg.id == lead.id, plan
    return plan.to_dict()

def fresh_digest(change_seed=False):
    return subprocess.check_output([
        sys.executable, "-P", "-c",
        'import sys; '
        'from plangraph.routing_support import catalog_db, resolver; '
        'catalog_db.SEED_MODELS[0]["context_tokens"] += int(sys.argv[1]); '
        'resolver.get_catalog_models(); '
        'print(resolver.loaded_catalog_seed_sha(), end="")',
        "317" if change_seed else "0",
    ])

assert resolver.loaded_catalog_seed_sha() is None
plan = successful_plan()
loaded = resolver.loaded_catalog_seed_sha()
assert len(loaded) == 64, loaded
assert int(loaded, 16)
assert plan["catalog_seed_sha"] == loaded
assert "catalog_seed_sha" not in successful_plan(catalog_rows=())
assert fresh_digest() == fresh_digest() == loaded.encode("ascii")
catalog_db.SEED_MODELS[0]["context_tokens"] += 317
assert resolver.loaded_catalog_seed_sha() == loaded
changed = fresh_digest(change_seed=True)
assert len(changed) == 64 and int(changed, 16) and loaded.encode("ascii") != changed, changed
"#,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
