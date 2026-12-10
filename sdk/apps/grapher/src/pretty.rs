use crate::expr::{Name, split_letters};

#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub text: String,
    pub level: u8,
}

fn push(out: &mut Vec<Piece>, text: &str, level: u8) {
    if text.is_empty() {
        return;
    }
    match out.last_mut() {
        Some(p) if p.level == level => p.text.push_str(text),
        _ => out.push(Piece { text: text.to_string(), level }),
    }
}

fn letters(chars: &[char], i: usize) -> usize {
    let mut j = i;
    while j < chars.len() && chars[j].is_alphabetic() {
        j += 1;
    }
    j
}

fn group_end(chars: &[char], open: usize) -> usize {
    let mut depth = 0;
    for (k, c) in chars.iter().enumerate().skip(open) {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return k;
                }
            }
            _ => {}
        }
    }
    chars.len()
}

fn atom(chars: &[char], start: usize) -> Option<(usize, usize, usize)> {
    let mut i = start;
    while i < chars.len() && chars[i] == ' ' {
        i += 1;
    }
    let from = i;
    let signed = i < chars.len() && matches!(chars[i], '-' | '−' | '+');
    if signed {
        i += 1;
    }
    let c = *chars.get(i)?;
    if c == '(' && !signed {
        let close = group_end(chars, i);
        return Some((i + 1, close.min(chars.len()), (close + 1).min(chars.len())));
    }
    if c == '(' {
        let close = group_end(chars, i);
        let end = (close + 1).min(chars.len());
        return Some((from, end, end));
    }
    if c.is_ascii_digit() || c == '.' {
        let mut j = i;
        while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '.') {
            j += 1;
        }
        return Some((from, j, j));
    }
    if c.is_alphabetic() {
        let run_end = letters(chars, i);
        let run: String = chars[i..run_end].iter().collect();
        let Ok(names) = split_letters(&run) else { return Some((from, run_end, run_end)) };
        let (first, name) = &names[0];
        let mut j = i + first.chars().count();
        if matches!(name, Name::Func(_)) {
            if j < run_end {
                let (n2, _) = &names[1];
                j += n2.chars().count();
            } else if j < chars.len() && chars[j] == '(' {
                j = (group_end(chars, j) + 1).min(chars.len());
            }
        }
        return Some((from, j, j));
    }
    None
}

fn trim_end(out: &mut [Piece], level: u8) {
    if let Some(p) = out.last_mut()
        && p.level == level
    {
        while p.text.ends_with(' ') {
            p.text.pop();
        }
    }
}

fn emit(chars: &[char], level: u8, out: &mut Vec<Piece>) {
    let mut i = 0;
    let mut operand = false;
    while i < chars.len() {
        let c = chars[i];
        if c.is_alphabetic() {
            let end = letters(chars, i);
            let run: String = chars[i..end].iter().collect();
            match split_letters(&run) {
                Ok(names) => {
                    for (text, _) in names {
                        let shown = match text.as_str() {
                            "theta" => "θ",
                            "pi" => "π",
                            t => t,
                        };
                        push(out, shown, level);
                    }
                }
                Err(_) => push(out, &run, level),
            }
            i = end;
            operand = true;
            continue;
        }
        if c == '^' {
            if let Some((a, b, next)) = atom(chars, i + 1)
                && b > a
            {
                emit(&chars[a..b], level.saturating_add(1).min(3), out);
                i = next;
                operand = true;
                continue;
            }
            push(out, "^", level);
            i += 1;
            operand = false;
            continue;
        }
        if c == ' ' {
            if out.last().is_some_and(|p| p.level != level || !p.text.ends_with(' ')) {
                push(out, " ", level);
            }
            i += 1;
            continue;
        }
        let spaced = level == 0 && (c == '=' || (operand && matches!(c, '+' | '-' | '−')));
        if spaced || c == ',' {
            trim_end(out, level);
            let s = match c {
                '=' => " = ",
                '+' => " + ",
                ',' => ", ",
                _ => " − ",
            };
            push(out, if out.is_empty() { s.trim_start() } else { s }, level);
            i += 1;
            while i < chars.len() && chars[i] == ' ' {
                i += 1;
            }
            operand = false;
            continue;
        }
        let s = match c {
            '*' => "·".to_string(),
            '-' => "−".to_string(),
            c => c.to_string(),
        };
        push(out, &s, level);
        operand = c.is_ascii_digit() || matches!(c, ')' | ']' | '}' | '.' | '²' | '³');
        i += 1;
    }
}

pub fn pretty(src: &str) -> Vec<Piece> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    emit(&chars, 0, &mut out);
    out
}
