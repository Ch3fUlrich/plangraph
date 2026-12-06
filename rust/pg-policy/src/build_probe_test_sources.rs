//! Build-probe assertion lint for Python tests.
//!
//! The autouse `fixed_build_placement` fixture answers `pg-spawnd host build-target` itself, so a
//! test that asserts a value derived from that probe (`build_target`, `shared_cargo_target`, or a
//! placement field of `cargo_child_env`) compares the fixture with itself unless it carries
//! `@pytest.mark.real_build_probe` (on the test, its class or the module) or asserts the command
//! the fixture recorded in `build_probe_argv`: the words `host`, `build-target` at positions 1 and
//! 2. Same-file helpers a test calls are followed one call deep at a time; a helper's finding is
//! reported once per source line with every test that reaches it.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tree_sitter::{Node, Parser};

const PROBES: [&str; 2] = ["build_target", "shared_cargo_target"];
const ENV: &str = "cargo_child_env";
const PLACEMENT_KEYS: [&str; 4] = [
    "CARGO_TARGET_DIR",
    "CARGO_BUILD_BUILD_DIR",
    "PLANGRAPH_ADMITTED_CARGO_TARGET",
    "BUILD_PIN",
];
/// Conversions that keep the probe's value: `str(target)`, `Path(env[...])` and the like.
const CASTS: [&str; 12] = [
    "str",
    "Path",
    "PurePath",
    "PosixPath",
    "fspath",
    "repr",
    "bytes",
    "list",
    "tuple",
    "sorted",
    "set",
    "dict",
];
const MARKER: &str = "real_build_probe";
const CAPTURE: &str = "build_probe_argv";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Taint {
    Clean,
    Probe,
    Env,
}

fn text<'a>(node: Node, src: &'a str) -> &'a str {
    node.utf8_text(src.as_bytes()).unwrap_or("")
}

fn children<'a>(node: Node<'a>) -> Vec<Node<'a>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

/// Every identifier in a binding pattern, e.g. the target of a comprehension clause.
fn identifiers(node: Node, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![node];
    while let Some(node) = stack.pop() {
        if node.kind() == "identifier" {
            out.push(text(node, src).to_owned());
        } else {
            stack.extend(children(node));
        }
    }
    out
}

/// The literal content of a string node (no prefix or quotes), or `None` for an f-string.
fn string_value(node: Node, src: &str) -> Option<String> {
    if node.kind() != "string" || children(node).iter().any(|c| c.kind() == "interpolation") {
        return None;
    }
    Some(
        children(node)
            .into_iter()
            .filter(|c| c.kind() == "string_content")
            .map(|c| text(c, src))
            .collect(),
    )
}

struct Module<'a> {
    src: &'a str,
    aliases: HashMap<String, String>,
    helpers: HashMap<String, Node<'a>>,
}

#[derive(Default)]
struct Facts {
    tainted: BTreeSet<usize>,
    qualified: bool,
    /// Same-file helper calls: helper name and the capture names it receives.
    calls: Vec<(String, HashSet<String>)>,
}

impl<'a> Module<'a> {
    fn callee(&self, func: Node) -> Option<String> {
        let name = match func.kind() {
            "identifier" => text(func, self.src),
            "attribute" => text(func.child_by_field_name("attribute")?, self.src),
            _ => return None,
        };
        Some(
            self.aliases
                .get(name)
                .cloned()
                .unwrap_or_else(|| name.to_owned()),
        )
    }

    fn eval(&self, node: Node, env: &HashMap<String, Taint>) -> Taint {
        let any = |nodes: Vec<Node>| nodes.into_iter().any(|n| self.eval(n, env) == Taint::Probe);
        match node.kind() {
            "identifier" => env
                .get(text(node, self.src))
                .copied()
                .unwrap_or(Taint::Clean),
            "parenthesized_expression"
            | "await"
            | "conditional_expression"
            | "binary_operator"
            | "interpolation"
            | "string" => {
                if any(children(node)) {
                    Taint::Probe
                } else {
                    Taint::Clean
                }
            }
            "attribute" => match node.child_by_field_name("object") {
                Some(object) if self.eval(object, env) == Taint::Probe => Taint::Probe,
                _ => Taint::Clean,
            },
            "subscript" => {
                let Some(value) = node.child_by_field_name("value") else {
                    return Taint::Clean;
                };
                match self.eval(value, env) {
                    Taint::Probe => Taint::Probe,
                    Taint::Env
                        if node
                            .child_by_field_name("subscript")
                            .is_some_and(|key| self.placement_key(key)) =>
                    {
                        Taint::Probe
                    }
                    _ => Taint::Clean,
                }
            }
            "call" => self.eval_call(node, env),
            _ => Taint::Clean,
        }
    }

    fn placement_key(&self, key: Node) -> bool {
        let value = string_value(key, self.src).unwrap_or_else(|| text(key, self.src).to_owned());
        PLACEMENT_KEYS.contains(&value.as_str())
    }

    fn eval_call(&self, node: Node, env: &HashMap<String, Taint>) -> Taint {
        let Some(func) = node.child_by_field_name("function") else {
            return Taint::Clean;
        };
        let args = node
            .child_by_field_name("arguments")
            .map(children)
            .unwrap_or_default();
        let name = self.callee(func).unwrap_or_default();
        if PROBES.contains(&name.as_str()) {
            return Taint::Probe;
        }
        if name == ENV {
            return Taint::Env;
        }
        if func.kind() == "attribute" {
            let receiver = func
                .child_by_field_name("object")
                .map_or(Taint::Clean, |object| self.eval(object, env));
            match receiver {
                Taint::Probe => return Taint::Probe,
                Taint::Env
                    if name == "get" && args.first().is_some_and(|k| self.placement_key(*k)) =>
                {
                    return Taint::Probe
                }
                Taint::Env if name == "copy" => return Taint::Env,
                _ => {}
            }
        }
        if CASTS.contains(&name.as_str()) {
            let kinds: Vec<Taint> = args.iter().map(|arg| self.eval(*arg, env)).collect();
            if kinds.contains(&Taint::Probe) {
                return Taint::Probe;
            }
            if name == "dict" && kinds.contains(&Taint::Env) {
                return Taint::Env;
            }
        }
        Taint::Clean
    }

    /// Any expression inside `node` evaluates to a probe value.
    fn mentions_probe(&self, node: Node, env: &HashMap<String, Taint>) -> bool {
        self.eval(node, env) == Taint::Probe
            || children(node)
                .into_iter()
                .any(|c| self.mentions_probe(c, env))
    }

    /// Whether `node` reads a value bound to the capture: the capture itself, a comprehension
    /// variable over it, or a subscript/attribute of either.
    fn derives(&self, node: Node, bound: &HashSet<String>) -> bool {
        match node.kind() {
            "identifier" => bound.contains(text(node, self.src)),
            "attribute" => node
                .child_by_field_name("object")
                .is_some_and(|object| self.derives(object, bound)),
            "subscript" => node
                .child_by_field_name("value")
                .is_some_and(|value| self.derives(value, bound)),
            "parenthesized_expression" => children(node)
                .first()
                .is_some_and(|first| self.derives(*first, bound)),
            _ => false,
        }
    }

    /// The capture names in `assert`: the capture arguments and every comprehension variable
    /// bound over one of them.
    fn capture_names(&self, assert: Node, captures: &HashSet<String>) -> HashSet<String> {
        let mut bound = captures.clone();
        loop {
            let mut added = false;
            let mut stack = vec![assert];
            while let Some(node) = stack.pop() {
                if node.kind() == "for_in_clause" {
                    if let (Some(left), Some(right)) = (
                        node.child_by_field_name("left"),
                        node.child_by_field_name("right"),
                    ) {
                        if self.derives(right, &bound) {
                            for name in identifiers(left, self.src) {
                                added |= bound.insert(name);
                            }
                        }
                    }
                }
                stack.extend(children(node));
            }
            if !added {
                return bound;
            }
        }
    }

    /// An assertion on a capture's command words: `host`, `build-target` at positions 1 and 2.
    /// The slice or subscripts must read the capture, not a literal near it.
    fn qualifies(&self, assert: Node, captures: &HashSet<String>) -> bool {
        let bound = self.capture_names(assert, captures);
        let (mut capture, mut words, mut slice, mut indexes) =
            (false, Vec::new(), false, BTreeSet::new());
        let mut stack = vec![assert];
        while let Some(node) = stack.pop() {
            match node.kind() {
                "identifier" if bound.contains(text(node, self.src)) => capture = true,
                "string" => words.extend(string_value(node, self.src)),
                "subscript" => {
                    if let (Some(value), Some(key)) = (
                        node.child_by_field_name("value"),
                        node.child_by_field_name("subscript"),
                    ) {
                        if self.derives(value, &bound) {
                            let key = text(key, self.src);
                            slice |= key.replace(' ', "") == "1:3";
                            if key == "1" || key == "2" {
                                indexes.insert(key.to_owned());
                            }
                        }
                    }
                }
                _ => {}
            }
            stack.extend(children(node).into_iter().rev());
        }
        let ordered = words
            .iter()
            .position(|w| w == "host")
            .is_some_and(|at| words[at + 1..].iter().any(|w| w == "build-target"));
        let positions = slice || (indexes.contains("1") && indexes.contains("2"));
        capture && ordered && positions
    }

    fn bind(&self, target: Node, value: Taint, env: &mut HashMap<String, Taint>) {
        match target.kind() {
            "identifier" => {
                env.insert(text(target, self.src).to_owned(), value);
            }
            "pattern_list" | "tuple_pattern" | "list_pattern" | "as_pattern_target" => {
                for child in children(target) {
                    self.bind(child, value, env);
                }
            }
            _ => {}
        }
    }

    fn walk(
        &self,
        node: Node,
        env: &mut HashMap<String, Taint>,
        captures: &HashSet<String>,
        facts: &mut Facts,
    ) {
        match node.kind() {
            "assignment" | "augmented_assignment" => {
                if let Some(right) = node.child_by_field_name("right") {
                    self.walk(right, env, captures, facts);
                    let value = self.eval(right, env);
                    if let Some(left) = node.child_by_field_name("left") {
                        self.bind(left, value, env);
                    }
                }
                return;
            }
            "as_pattern" => {
                let parts = children(node);
                if let (Some(value), Some(alias)) =
                    (parts.first(), node.child_by_field_name("alias"))
                {
                    self.walk(*value, env, captures, facts);
                    let taint = self.eval(*value, env);
                    self.bind(alias, taint, env);
                }
                return;
            }
            "for_statement" => {
                if let (Some(left), Some(right)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("right"),
                ) {
                    let taint = self.eval(right, env);
                    self.bind(left, taint, env);
                }
            }
            "assert_statement" => {
                if self.qualifies(node, captures) {
                    facts.qualified = true;
                } else if self.mentions_probe(node, env) {
                    facts.tainted.insert(node.start_position().row + 1);
                }
            }
            "call" => {
                if let Some(func) = node
                    .child_by_field_name("function")
                    .filter(|f| f.kind() == "identifier")
                {
                    let name = text(func, self.src);
                    if let Some(helper) = self.helpers.get(name) {
                        facts.calls.push((
                            name.to_owned(),
                            self.passed_captures(node, *helper, captures),
                        ));
                    }
                }
            }
            _ => {}
        }
        for child in children(node) {
            self.walk(child, env, captures, facts);
        }
    }

    /// The helper's parameter names that receive one of the caller's capture names.
    fn passed_captures(
        &self,
        call: Node,
        helper: Node,
        captures: &HashSet<String>,
    ) -> HashSet<String> {
        let params = parameters(helper, self.src);
        let mut passed = HashSet::new();
        let args = call
            .child_by_field_name("arguments")
            .map(children)
            .unwrap_or_default();
        let mut position = 0;
        for arg in args {
            if arg.kind() == "keyword_argument" {
                let name = arg.child_by_field_name("name").map(|n| text(n, self.src));
                let value = arg.child_by_field_name("value").map(|n| text(n, self.src));
                if let (Some(name), Some(value)) = (name, value) {
                    if captures.contains(value) && params.iter().any(|p| p.0 == name) {
                        passed.insert(name.to_owned());
                    }
                }
            } else {
                if captures.contains(text(arg, self.src)) {
                    if let Some((name, _)) = params.iter().filter(|p| p.1).nth(position) {
                        passed.insert(name.clone());
                    }
                }
                position += 1;
            }
        }
        passed
    }

    fn facts(&self, function: Node, captures: &HashSet<String>) -> Facts {
        let mut facts = Facts::default();
        let mut env = HashMap::new();
        if let Some(body) = function.child_by_field_name("body") {
            self.walk(body, &mut env, captures, &mut facts);
        }
        facts
    }
}

/// Parameter names in order, each with whether it can be passed by position.
fn parameters(function: Node, src: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut positional = true;
    for param in function
        .child_by_field_name("parameters")
        .map(children)
        .unwrap_or_default()
    {
        let name = match param.kind() {
            "identifier" => Some(param),
            "typed_parameter" => children(param)
                .into_iter()
                .find(|c| c.kind() == "identifier"),
            "default_parameter" | "typed_default_parameter" => param.child_by_field_name("name"),
            "keyword_separator" | "list_splat_pattern" => {
                positional = false;
                None
            }
            _ => None,
        };
        if let Some(name) = name {
            out.push((text(name, src).to_owned(), positional));
        }
    }
    out
}

fn decorated<'a>(node: Node<'a>, src: &str) -> (Node<'a>, bool) {
    if node.kind() != "decorated_definition" {
        return (node, false);
    }
    let marked = children(node)
        .iter()
        .any(|c| c.kind() == "decorator" && text(*c, src).contains(MARKER));
    (
        node.child_by_field_name("definition").unwrap_or(node),
        marked,
    )
}

/// Diagnostics for one Python test module, sorted by line.
pub(crate) fn check(name: &str, src: &str) -> Result<Vec<String>, String> {
    if ![PROBES[0], PROBES[1], ENV]
        .iter()
        .any(|name| src.contains(name))
    {
        return Ok(Vec::new());
    }
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .map_err(|e| format!("{name}: {e}"))?;
    let tree = parser
        .parse(src, None)
        .ok_or_else(|| format!("{name}: parse failed"))?;
    let root = tree.root_node();
    let mut module = Module {
        src,
        aliases: HashMap::new(),
        helpers: HashMap::new(),
    };
    let mut module_marked = false;
    // (test name, definition, marked) for module functions and class methods.
    let mut tests = Vec::new();
    for item in children(root) {
        match item.kind() {
            "import_from_statement" => {
                for imported in children(item).into_iter().skip(1) {
                    let (original, alias) = match imported.kind() {
                        "aliased_import" => (
                            imported.child_by_field_name("name"),
                            imported.child_by_field_name("alias"),
                        ),
                        _ => (Some(imported), Some(imported)),
                    };
                    if let (Some(original), Some(alias)) = (original, alias) {
                        let original = text(original, src).rsplit('.').next().unwrap_or("");
                        if PROBES.contains(&original) || original == ENV {
                            module
                                .aliases
                                .insert(text(alias, src).to_owned(), original.to_owned());
                        }
                    }
                }
            }
            "expression_statement" => {
                let line = text(item, src);
                module_marked |=
                    line.trim_start().starts_with("pytestmark") && line.contains(MARKER);
            }
            _ => {
                let (definition, marked) = decorated(item, src);
                match definition.kind() {
                    "function_definition" => {
                        let function = text(definition.child_by_field_name("name").unwrap(), src);
                        if function.starts_with("test") {
                            tests.push((function.to_owned(), definition, marked));
                        } else {
                            module.helpers.insert(function.to_owned(), definition);
                        }
                    }
                    "class_definition" => {
                        let body = definition
                            .child_by_field_name("body")
                            .map(children)
                            .unwrap_or_default();
                        for member in body {
                            let (method, method_marked) = decorated(member, src);
                            let Some(method_name) = method.child_by_field_name("name") else {
                                continue;
                            };
                            let method_name = text(method_name, src);
                            if method.kind() == "function_definition"
                                && method_name.starts_with("test")
                            {
                                tests.push((
                                    method_name.to_owned(),
                                    method,
                                    marked || method_marked,
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let mut findings: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    for (test, definition, marked) in tests {
        if marked || module_marked {
            continue;
        }
        let captures: HashSet<String> = parameters(definition, src)
            .into_iter()
            .filter(|(name, _)| name == CAPTURE)
            .map(|(name, _)| name)
            .collect();
        let mut pending = vec![(test.clone(), definition, captures)];
        let (mut tainted, mut qualified, mut seen) = (BTreeSet::new(), false, HashSet::new());
        while let Some((function, node, captures)) = pending.pop() {
            let mut key: Vec<String> = captures.iter().cloned().collect();
            key.sort();
            if !seen.insert((function, key)) {
                continue;
            }
            let facts = module.facts(node, &captures);
            tainted.extend(facts.tainted);
            qualified |= facts.qualified;
            for (helper, passed) in facts.calls {
                pending.push((helper.clone(), module.helpers[&helper], passed));
            }
        }
        if !qualified {
            for line in tainted {
                findings.entry(line).or_default().insert(test.clone());
            }
        }
    }
    Ok(findings
        .into_iter()
        .map(|(line, tests)| {
            let tests: Vec<String> = tests.into_iter().collect();
            format!(
                "{name}:{line}: {} asserts a build-target probe value; mark it real_build_probe or assert the build_probe_argv command",
                tests.join(", ")
            )
        })
        .collect())
}
