//! Python inputs run by the spawnd Rust tests select Rust CI, and the scan stays inside the checkout.
#[path = "../../../test_support/python.rs"]
mod test_python;

/// Run the scanner against the policy binary Cargo or nextest built for this test.
fn python(source: &str) {
    let output = test_python::command()
        .env("PLANGRAPH_CI_BIN", env!("CARGO_BIN_EXE_plangraph"))
        .args(["-c", source])
        .current_dir(super::root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Collect a Python input only when it lies inside the checkout, by its name and by its
/// resolved target. A path such as `../../../tools/x.py` (an include_str! of a sibling
/// file) is a real file only in a worktree nested under another checkout, and a symlink can
/// lead out of the checkout; neither may change the result by location.
const MAKE_ADD: &str = r####"
import os, pathlib
def make_add(root, inputs):
    def add(path):
        # Containment by name first, so an outside path is never touched. Then is_file() before
        # resolve(): a dangling or cyclic symlink is no file and must not reach resolve().
        try:
            rel = pathlib.Path(os.path.normpath(path)).relative_to(os.path.normpath(root))
            if not path.is_file(): return
            pathlib.Path(path).resolve().relative_to(pathlib.Path(root).resolve())
        except (ValueError, RuntimeError, OSError): return
        inputs.add(rel.as_posix())
    return add
"####;

#[test]
fn python_input_scan_ignores_paths_outside_the_checkout() {
    python(&format!(
        "{MAKE_ADD}{}",
        r####"
import tempfile
with tempfile.TemporaryDirectory() as tmp:
    base = pathlib.Path(tmp)
    (base / 'checkout/tools').mkdir(parents=True)
    (base / 'checkout/tools/in.py').write_text('')
    (base / 'tools').mkdir()
    (base / 'tools/out.py').write_text('')
    root = base / 'checkout'
    inputs = set()
    add = make_add(root, inputs)
    add(root / '../tools/out.py')
    add(root / 'tools/in.py')
    add(root / 'tools/../tools/in.py')
    add(root / 'tools/missing.py')
    if hasattr(os, 'geteuid') and os.geteuid() != 0:
        # An outside path in a directory this user cannot search must be skipped, not raise.
        (base / 'locked').mkdir()
        (base / 'locked/x.py').write_text('')
        os.chmod(base / 'locked', 0)
        try:
            add(root / '../locked/x.py')
        finally:
            os.chmod(base / 'locked', 0o700)
    try:
        os.symlink(base / 'tools/out.py', root / 'tools/escape.py')
        os.symlink(root / 'tools/in.py', root / 'tools/inside.py')
    except (OSError, NotImplementedError):
        pass
    else:
        os.symlink(root / 'tools/loop_b.py', root / 'tools/loop_a.py')
        os.symlink(root / 'tools/loop_a.py', root / 'tools/loop_b.py')
        os.symlink(root / 'tools/gone.py', root / 'tools/dangling.py')
        for name in ('escape', 'inside', 'loop_a', 'loop_b', 'dangling'):
            add(root / f'tools/{name}.py')
        assert inputs == {'tools/in.py', 'tools/inside.py'}, inputs
        inputs.discard('tools/inside.py')
    assert inputs == {'tools/in.py'}, inputs
"####
    ));
}

#[test]
fn python_inputs_executed_by_spawnd_tests_select_rust_ci() {
    python(&format!(
        "{MAKE_ADD}{}",
        r####"
import ast, pathlib, re, sys
sys.path.insert(0, 'tools')
from preflight import ci_data
root = pathlib.Path.cwd()
inputs = set()
add = make_add(root, inputs)
def module(name):
    for base in (root / 'src', root / 'tools'):
        path = base.joinpath(*name.split('.'))
        add(path.with_suffix('.py'))
        add(path / '__init__.py')
# Rust embeds Python with raw strings; inspect their AST rather than matching
# just literal .join paths, which cannot see imports or runpy.run_path calls.
for source in (root / 'rust/pg-spawnd').rglob('*.rs'):
    text = source.read_text(encoding="utf-8")
    for match in re.finditer(r'r(#+)"(.*?)"\1', text, re.S):
        if 'ast.parse(match[2])' in match[2]: continue  # exclude this scanner's own program
        try: tree = ast.parse(match[2])
        except SyntaxError: continue
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names: module(alias.name)
            elif isinstance(node, ast.ImportFrom) and node.module:
                module(node.module)
                for alias in node.names: module(node.module + '.' + alias.name)
            elif (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                  and node.func.attr == 'run_path' and node.args
                  and isinstance(node.args[0], ast.Constant)):
                add(root / node.args[0].value)
    # Direct script arguments and the native writer's tools/<gate> loop.
    for path in re.findall(r'"([^"\n]+\.py)"', text):
        add(root / path.lstrip('/'))
        add(root / 'tools' / path)
required = {'src/plangraph/spawner/overflow.py', 'src/plangraph/keeper/evidence_spawner.py',
            'src/plangraph/routing_support/leg_state.py', 'tools/hooks/pre-push',
            'tools/merge_batch_land.py', 'tools/preflight.py', 'tools/check_file_size.py',
            'tools/check_new_code_lang.py'}
assert required <= inputs, required - inputs
missing = ci_data("unlisted-rust-inputs", sorted(inputs))
assert not missing, 'Unlisted Rust Python inputs: ' + repr(missing)
assert not missing
"####
    ));
}

/// Select Rust CI when a Python input to apply-batch, GO verification, or review routing changes.
#[test]
fn review_and_landing_python_inputs_select_rust_ci() {
    use std::process::{Command, Stdio};

    let inputs = [
        "src/plangraph/keeper/api.py",
        "src/plangraph/keeper/store_create.py",
        "src/plangraph/keeper/store_input.py",
        "src/plangraph/keeper/store_runs.py",
        "src/plangraph/keeper/store_tiers.py",
        "src/plangraph/keeper/store_waiver.py",
        "src/plangraph/planner/seats.py",
        "tools/apply_batch.py",
        "tools/apply_batch_atomic.py",
        "tools/apply_batch_transport.py",
    ];
    let mut policy = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["ci", "data", "unlisted-rust-inputs"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(policy.stdin.take().unwrap(), &inputs).unwrap();
    let output = policy.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let missing: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        missing.is_empty(),
        "Unlisted Rust Python inputs: {missing:?}"
    );
}
