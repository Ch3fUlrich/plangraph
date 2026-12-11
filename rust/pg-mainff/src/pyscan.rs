//! Dependency-free scan of literal Python imports: `import`, `from ... import`,
//! and literal `import_module`/`__import__` calls. A source with an unterminated
//! string or unbalanced brackets is an error, so the caller holds.

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Name(String),
    Str(Option<String>),
    Dots(usize),
    Op(char),
    Newline,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut stack: Vec<char> = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        match ch {
            '#' => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '\n' => {
                if stack.is_empty() {
                    out.push(Tok::Newline);
                }
                i += 1;
            }
            '\\' if c.get(i + 1) == Some(&'\n') => i += 2,
            ' ' | '\t' | '\r' | '\x0c' => i += 1,
            '.' => {
                let start = i;
                while i < c.len() && c[i] == '.' {
                    i += 1;
                }
                out.push(Tok::Dots(i - start));
            }
            '"' | '\'' => i = string(&c, i, "", &mut out)?,
            '(' | '[' | '{' => {
                stack.push(ch);
                out.push(Tok::Op(ch));
                i += 1;
            }
            ')' | ']' | '}' => {
                let want = match ch {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if stack.pop() != Some(want) {
                    return Err("unbalanced bracket".into());
                }
                out.push(Tok::Op(ch));
                i += 1;
            }
            _ if ch.is_alphabetic() || ch == '_' => {
                let start = i;
                while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                    i += 1;
                }
                let word: String = c[start..i].iter().collect();
                let prefix = word.to_ascii_lowercase();
                let is_prefix = matches!(
                    prefix.as_str(),
                    "r" | "u" | "b" | "f" | "rb" | "br" | "fr" | "rf"
                );
                if is_prefix && matches!(c.get(i), Some('"') | Some('\'')) {
                    i = string(&c, i, &prefix, &mut out)?;
                } else {
                    out.push(Tok::Name(word));
                }
            }
            _ if ch.is_ascii_digit() => {
                while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_' || c[i] == '.') {
                    i += 1;
                }
                out.push(Tok::Op('0'));
            }
            _ => {
                out.push(Tok::Op(ch));
                i += 1;
            }
        }
    }
    if stack.is_empty() {
        Ok(out)
    } else {
        Err("unbalanced bracket".into())
    }
}

fn string(c: &[char], at: usize, prefix: &str, out: &mut Vec<Tok>) -> Result<usize, String> {
    let quote = c[at];
    let triple = c.get(at + 1) == Some(&quote) && c.get(at + 2) == Some(&quote);
    let mut i = at + if triple { 3 } else { 1 };
    let start = i;
    loop {
        match c.get(i) {
            None => return Err("unterminated string".into()),
            Some('\\') => i += 2,
            Some('\n') if !triple => return Err("unterminated string".into()),
            Some(&q) if q == quote => {
                if !triple {
                    break;
                }
                if c.get(i + 1) == Some(&quote) && c.get(i + 2) == Some(&quote) {
                    break;
                }
                i += 1;
            }
            Some(_) => i += 1,
        }
    }
    let text: String = c[start..i].iter().collect();
    let plain = !prefix.contains('f') && !prefix.contains('b');
    out.push(Tok::Str(plain.then_some(text)));
    Ok(i + if triple { 3 } else { 1 })
}

/// Resolve a relative module name against its package, as Python does.
pub fn relative(package: &str, level: usize, name: &str) -> String {
    if level == 0 {
        return name.into();
    }
    let parts: Vec<_> = package.split('.').collect();
    let base = parts[..parts.len().saturating_sub(level - 1)].join(".");
    if name.is_empty() {
        base
    } else {
        format!("{base}.{name}")
    }
}

fn dotted(t: &[Tok], i: &mut usize) -> Option<String> {
    let mut name = String::new();
    loop {
        let Some(Tok::Name(part)) = t.get(*i) else {
            return None;
        };
        name.push_str(part);
        *i += 1;
        if t.get(*i) == Some(&Tok::Dots(1)) && matches!(t.get(*i + 1), Some(Tok::Name(_))) {
            name.push('.');
            *i += 1;
        } else {
            return Some(name);
        }
    }
}

fn skip_alias(t: &[Tok], i: &mut usize) {
    if matches!(t.get(*i), Some(Tok::Name(n)) if n == "as") {
        *i += 2;
    }
}

fn import_statement(t: &[Tok], mut i: usize, names: &mut Vec<String>) {
    while let Some(name) = dotted(t, &mut i) {
        names.push(name);
        skip_alias(t, &mut i);
        if t.get(i) == Some(&Tok::Op(',')) {
            i += 1;
        } else {
            break;
        }
    }
}

fn from_statement(t: &[Tok], mut i: usize, package: &str, names: &mut Vec<String>) {
    let mut level = 0;
    if let Some(Tok::Dots(n)) = t.get(i) {
        level = *n;
        i += 1;
    }
    let module = if matches!(t.get(i), Some(Tok::Name(n)) if n == "import") {
        String::new()
    } else {
        dotted(t, &mut i).unwrap_or_default()
    };
    if !matches!(t.get(i), Some(Tok::Name(n)) if n == "import") {
        return;
    }
    i += 1;
    let base = relative(package, level, &module);
    names.push(base.clone());
    if t.get(i) == Some(&Tok::Op('(')) {
        i += 1;
    }
    while let Some(Tok::Name(name)) = t.get(i) {
        names.push(format!("{base}.{name}"));
        i += 1;
        skip_alias(t, &mut i);
        if t.get(i) == Some(&Tok::Op(',')) {
            i += 1;
        } else {
            break;
        }
    }
}

fn call(t: &[Tok], i: usize, package: &str, names: &mut Vec<String>) {
    // `i` indexes the callee name; recognize `__import__(..)`, `import_module(..)`
    // and `x.import_module(..)` with a literal first argument.
    let Some(Tok::Name(callee)) = t.get(i) else {
        return;
    };
    if !matches!(callee.as_str(), "__import__" | "import_module") {
        return;
    }
    let attribute = i > 0 && t[i - 1] == Tok::Dots(1);
    if attribute && callee != "import_module" {
        return;
    }
    if t.get(i + 1) != Some(&Tok::Op('(')) {
        return;
    }
    // The module is the first positional literal or the keyword `name="..."` in any
    // position; the package is the keyword `package="..."` or the second positional literal.
    let end = (i + 2..t.len())
        .find(|&j| matches!(t[j], Tok::Op(')') | Tok::Newline))
        .unwrap_or(t.len());
    let args = &t[i + 2..end];
    let keyword = |key: &str| {
        args.windows(3).find_map(|w| match w {
            [Tok::Name(k), Tok::Op('='), Tok::Str(Some(v))] if k == key => Some(v.as_str()),
            _ => None,
        })
    };
    let (name, second) = match args {
        [Tok::Str(Some(name)), Tok::Op(','), Tok::Str(Some(p)), ..] => {
            (name.as_str(), Some(p.as_str()))
        }
        [Tok::Str(Some(name)), ..] => (name.as_str(), None),
        _ => match keyword("name") {
            Some(name) => (name, None),
            None => return,
        },
    };
    let level = name.chars().take_while(|c| *c == '.').count();
    let base = keyword("package").or(second).unwrap_or(package);
    names.push(relative(base, level, &name[level..]));
}

/// Module names a source imports literally, resolved against `package`.
pub fn scan(source: &str, package: &str) -> Result<Vec<String>, String> {
    let t = lex(source)?;
    let mut names = Vec::new();
    for i in 0..t.len() {
        let starts = i == 0 || matches!(t[i - 1], Tok::Newline | Tok::Op(';') | Tok::Op(':'));
        match &t[i] {
            Tok::Name(k) if starts && k == "import" => import_statement(&t, i + 1, &mut names),
            Tok::Name(k) if starts && k == "from" => from_statement(&t, i + 1, package, &mut names),
            Tok::Name(_) => call(&t, i, package, &mut names),
            _ => {}
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::scan;

    #[test]
    fn imports_lazy_relative_and_literal_calls() {
        let src = "import a.b as c, d\nfrom . import nested\nfrom .. import (x,\n  y as z)\n\
def f():\n    import importlib\n    importlib.import_module('.n', package='p.q')\n    __import__('m.k')\n";
        let want = [
            "a.b",
            "d",
            "p.q",
            "p.q.nested",
            "p",
            "p.x",
            "p.y",
            "importlib",
            "p.q.n",
            "m.k",
        ];
        assert_eq!(scan(src, "p.q").unwrap(), want);
    }

    #[test]
    fn keyword_name_calls_are_imports() {
        let src = "import importlib\ndef f():\n    importlib.import_module(name='.n', package='p.q')\n    __import__(name=\"m.k\")\n";
        assert_eq!(scan(src, "p").unwrap(), ["importlib", "p.q.n", "m.k"]);
    }

    #[test]
    fn keyword_name_after_other_arguments_is_an_import() {
        let src = "import importlib\ndef f():\n    importlib.import_module(package='p.q', name='.n')\n    __import__(globals=None, name='m.k')\n";
        assert_eq!(scan(src, "p").unwrap(), ["importlib", "p.q.n", "m.k"]);
    }

    #[test]
    fn strings_and_comments_are_not_imports() {
        let src = "x = 'import fake'\n# import fake2\ny = \"\"\"\nimport fake3\n\"\"\"\nz = f(a.import_module(1))\n";
        assert!(scan(src, "p").unwrap().is_empty());
    }

    #[test]
    fn broken_source_is_an_error() {
        for src in [
            "def broken(:\n",
            "x = 'open\n",
            "x = )\n",
            "x = \"\"\"open\n",
        ] {
            assert!(scan(src, "p").is_err(), "{src}");
        }
    }
}
