//! Find simple shell command words and input redirects without executing the shell.

use std::collections::VecDeque;

struct Heredoc {
    end: String,
    strip_tabs: bool,
    expand: bool,
}

/// Read a here-document delimiter with shell quote removal.
fn heredoc(chars: &[char], index: &mut usize) -> Option<Heredoc> {
    let mut at = *index + 1;
    let strip_tabs = chars.get(at) == Some(&'-');
    at += usize::from(strip_tabs);
    while matches!(chars.get(at), Some(' ' | '\t')) {
        at += 1;
    }
    let (mut end, mut quote, mut expand) = (String::new(), None, true);
    let start = at;
    while let Some(&c) = chars.get(at) {
        match (quote, c) {
            (Some(open), c) if open == c => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                expand = false;
            }
            (None | Some('"'), '\\') => {
                at += 1;
                end.push(*chars.get(at)?);
                expand = false;
            }
            (None, ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')') => break,
            _ => end.push(c),
        }
        at += 1;
    }
    if at == start || quote.is_some() {
        return None;
    }
    *index = at;
    Some(Heredoc {
        end,
        strip_tabs,
        expand,
    })
}

/// Visit only executable substitutions in an expandable here-document body.
fn heredoc_substitutions(body: &[char], commands: &mut Vec<Vec<String>>) {
    let mut at = 0;
    while at < body.len() {
        let c = body[at];
        at += 1;
        let (start, end) = match c {
            '\\' => {
                at += 1;
                continue;
            }
            '`' => (at, '`'),
            '$' if body.get(at) == Some(&'(') => (at + 1, ')'),
            _ => continue,
        };
        at = start;
        let (mut nesting, mut quote) = (1, None);
        while let Some(&c) = body.get(at) {
            match (quote, c) {
                (None, c) if c == end => {
                    nesting -= 1;
                    if nesting == 0 {
                        break;
                    }
                }
                (None, '(') if end == ')' => nesting += 1,
                (Some(open), c) if open == c => quote = None,
                (None, '\'' | '"') => quote = Some(c),
                (None | Some('"'), '\\') => at += 1,
                _ => {}
            }
            at += 1;
        }
        let script: String = body[start..at.min(body.len())].iter().collect();
        commands.push(vec!["sh".into(), "-c".into(), script]);
        at += 1;
    }
}

/// Skip here-document input lines until each delimiter, scanning only expansions.
fn skip_heredocs(
    chars: &[char],
    index: &mut usize,
    pending: &mut VecDeque<Heredoc>,
    commands: &mut Vec<Vec<String>>,
) {
    while let Some(doc) = pending.pop_front() {
        let body_start = *index;
        let mut body_end = *index;
        while *index < chars.len() {
            let start = *index;
            while *index < chars.len() && chars[*index] != '\n' {
                *index += 1;
            }
            let line = &chars[start..*index];
            *index += usize::from(*index < chars.len());
            let mut content = line.iter().copied().peekable();
            if doc.strip_tabs {
                while content.peek() == Some(&'\t') {
                    content.next();
                }
            }
            if content.eq(doc.end.chars()) {
                break;
            }
            body_end = *index;
        }
        if doc.expand {
            let mut substitutions = Vec::new();
            heredoc_substitutions(&chars[body_start..body_end], &mut substitutions);
            let empty = commands.pop().unwrap_or_default();
            debug_assert!(empty.is_empty());
            commands.extend(substitutions);
            commands.push(Vec::new());
        }
    }
}

/// Split a command into simple commands of words. Operators and substitutions start a new
/// command; a bare `<` is kept as its own word so the redirect target can be checked.
pub(super) fn simple_commands(text: &str) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = vec![Vec::new()];
    let (mut word, mut in_word) = (String::new(), false);
    let (mut single, mut double, mut escaped) = (false, false, false);
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    let mut pending = VecDeque::new();
    macro_rules! flush {
        () => {
            if in_word {
                commands.last_mut().unwrap().push(std::mem::take(&mut word));
            }
            in_word = false;
        };
    }
    macro_rules! boundary {
        () => {{
            flush!();
            if !commands.last().unwrap().is_empty() {
                commands.push(Vec::new());
            }
        }};
    }
    while index < chars.len() {
        let c = chars[index];
        let next = chars.get(index + 1).copied();
        index += 1;
        if escaped {
            if c != '\n' {
                word.push(c);
                in_word = true;
            }
            escaped = false;
        } else if single {
            if c == '\'' {
                single = false;
            } else {
                word.push(c);
            }
        } else if c == '\\' {
            escaped = true;
        } else if c == '`' || (c == '$' && next == Some('(')) {
            boundary!();
            if c == '$' {
                index += 1;
                commands.last_mut().unwrap().push("(".into());
                boundary!();
            }
        } else if double {
            if c == '"' {
                double = false;
            } else {
                word.push(c);
            }
        } else if c == '\'' {
            single = true;
            in_word = true;
        } else if c == '"' {
            double = true;
            in_word = true;
        } else if c == '#' && !in_word {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
        } else if matches!(c, ';' | '&' | '|' | '\n' | '(' | ')' | '{' | '}')
            && (c != '{' && c != '}' || !in_word)
        {
            if c == '&' && next == Some('>') {
                continue;
            }
            boundary!();
            if matches!(c, '(' | ')') {
                commands.last_mut().unwrap().push(c.to_string());
                boundary!();
            }
            if c == '\n' {
                skip_heredocs(&chars, &mut index, &mut pending, &mut commands);
            }
        } else if c == '<' && next == Some('<') {
            if chars.get(index + 1) == Some(&'<') {
                flush!();
                commands.last_mut().unwrap().push(">".into());
                index += 2;
            } else if let Some(doc) = heredoc(&chars, &mut index) {
                if word.bytes().all(|byte| byte.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                }
                flush!();
                pending.push_back(doc);
            }
        } else if c == '<' && next != Some('<') && next != Some('(') {
            flush!();
            commands.last_mut().unwrap().push("<".into());
        } else if c == '>' {
            if word.bytes().all(|byte| byte.is_ascii_digit()) {
                word.clear();
                in_word = false;
            }
            flush!();
            // `>>` is one redirect; `>&N` and `>&-` duplicate or close a descriptor and name no
            // file, so they must neither start a new command nor take the next word as target.
            let mut at = index;
            if chars.get(at) == Some(&'>') {
                at += 1;
            }
            let duplicate = chars.get(at) == Some(&'&')
                && chars
                    .get(at + 1)
                    .is_some_and(|d| d.is_ascii_digit() || *d == '-');
            if chars.get(at) == Some(&'&') {
                at += 1;
            }
            index = at;
            if duplicate {
                while chars
                    .get(index)
                    .is_some_and(|d| d.is_ascii_digit() || *d == '-')
                {
                    index += 1;
                }
            } else {
                commands.last_mut().unwrap().push(">".into());
            }
        } else if c.is_whitespace() {
            flush!();
        } else {
            word.push(c);
            in_word = true;
        }
    }
    if in_word {
        commands.last_mut().unwrap().push(word);
    }
    commands.retain(|command| !command.is_empty());
    commands
}

pub(super) fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit())
    })
}

pub(super) fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}
