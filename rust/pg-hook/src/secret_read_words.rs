//! Find simple shell command words and input redirects without executing the shell.

/// Split a command into simple commands of words. Operators and substitutions start a new
/// command; a bare `<` is kept as its own word so the redirect target can be checked.
pub(super) fn simple_commands(text: &str) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = vec![Vec::new()];
    let (mut word, mut in_word) = (String::new(), false);
    let (mut single, mut double, mut escaped) = (false, false, false);
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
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
            word.push(c);
            in_word = true;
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
        } else if matches!(c, ';' | '&' | '|' | '\n' | '(' | ')' | '{' | '}')
            && (c != '{' && c != '}' || !in_word)
        {
            if c == '&' && next == Some('>') {
                continue;
            }
            boundary!();
        } else if c == '<' && next != Some('<') && next != Some('(') {
            flush!();
            commands.last_mut().unwrap().push("<".into());
        } else if c == '>' {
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
