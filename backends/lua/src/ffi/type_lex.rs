//! Balanced delimiter scanning and token splitting helpers for Luau and `LuaLS`
//! type expressions.

pub(crate) fn is_valid_type_ref(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

pub(crate) fn unquote_string_literal(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && (bytes[0] == b'"' || bytes[0] == b'\'')
        && bytes[bytes.len() - 1] == bytes[0]
    {
        let inner = &s[1..s.len() - 1];
        if !inner.contains(bytes[0] as char) {
            return Some(inner.to_owned());
        }
    }
    None
}

pub(crate) fn split_generic_app(s: &str) -> Option<(&str, &str)> {
    let open = s.find('<')?;
    if !s.ends_with('>') {
        return None;
    }
    let base = &s[..open];
    if !is_valid_type_ref(base.trim()) {
        return None;
    }
    let close = matching_close(&s[open..], '<', '>')?;
    (open + close == s.len() - 1).then_some((base, &s[open + 1..s.len() - 1]))
}

pub(crate) fn strip_param_label(part: &str) -> &str {
    let trimmed = part.trim();
    if let Some((lhs, rhs)) = split_top_level_colon(trimmed) {
        let lhs_clean = lhs.trim().trim_end_matches('?');
        if is_valid_type_ref(lhs_clean) || lhs_clean == "..." {
            return rhs.trim();
        }
    }
    trimmed
}

pub(crate) fn split_optional_label(part: &str, idx: usize) -> (String, &str) {
    let trimmed = part.trim();
    if let Some((lhs, rhs)) = split_top_level_colon(trimmed) {
        let lhs_clean = lhs.trim().trim_end_matches('?');
        if is_valid_type_ref(lhs_clean) {
            return (lhs_clean.to_owned(), rhs.trim());
        }
    }
    (format!("arg{idx}"), trimmed)
}

pub(crate) fn trim_wrapping_parens(mut s: &str) -> &str {
    loop {
        if s.starts_with('(') && matching_close(s, '(', ')') == Some(s.len() - 1) {
            let inner = s[1..s.len() - 1].trim();
            if split_top_level(inner, ',').len() == 1 && split_top_level_arrow(s).is_none() {
                s = inner;
                continue;
            }
        }
        return s;
    }
}

/// Splits `s` on `sep` only at top-level delimiter depth 0.
pub(crate) fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth_paren = 0usize;
    let mut depth_angle = 0usize;
    let mut depth_brace = 0usize;
    let mut depth_bracket = 0usize;
    let mut quote = None;
    let mut start = 0usize;
    let bytes = s.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let ch = s[i..].chars().next().expect("char boundary");
        let ch_len = ch.len_utf8();
        if let Some(q) = quote {
            if ch == '\\' {
                i += ch_len;
                if i < bytes.len() {
                    i += s[i..].chars().next().map_or(1, char::len_utf8);
                }
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += ch_len;
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '<' => depth_angle += 1,
            '>' if i == 0 || bytes[i - 1] != b'-' => depth_angle = depth_angle.saturating_sub(1),
            '{' => depth_brace += 1,
            '}' => depth_brace = depth_brace.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            c if c == sep
                && depth_paren == 0
                && depth_angle == 0
                && depth_brace == 0
                && depth_bracket == 0 =>
            {
                parts.push(&s[start..i]);
                start = i + ch_len;
            }
            _ => {}
        }
        i += ch_len;
    }
    parts.push(&s[start..]);
    parts
}

/// Splits `s` at the first top-level `->`.
pub(crate) fn split_top_level_arrow(s: &str) -> Option<(&str, &str)> {
    let mut depth_paren = 0usize;
    let mut depth_angle = 0usize;
    let mut depth_brace = 0usize;
    let mut quote = None;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = s[i..].chars().next().expect("char");
        let len = ch.len_utf8();
        if let Some(q) = quote {
            if ch == '\\' {
                i += len + 1;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += len;
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '<' => depth_angle += 1,
            '>' if i == 0 || bytes[i - 1] != b'-' => depth_angle = depth_angle.saturating_sub(1),
            '{' => depth_brace += 1,
            '}' => depth_brace = depth_brace.saturating_sub(1),
            '-' if depth_paren == 0
                && depth_angle == 0
                && depth_brace == 0
                && bytes.get(i + 1) == Some(&b'>') =>
            {
                return Some((&s[..i], &s[i + 2..]));
            }
            _ => {}
        }
        i += len;
    }
    None
}

/// Splits `s` at the first top-level single `:`.
pub(crate) fn split_top_level_colon(s: &str) -> Option<(&str, &str)> {
    let mut depth_paren = 0usize;
    let mut depth_angle = 0usize;
    let mut depth_brace = 0usize;
    let mut depth_bracket = 0usize;
    let mut quote = None;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = s[i..].chars().next().expect("char");
        let len = ch.len_utf8();
        if let Some(q) = quote {
            if ch == '\\' {
                i += len + 1;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += len;
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '<' => depth_angle += 1,
            '>' if i == 0 || bytes[i - 1] != b'-' => depth_angle = depth_angle.saturating_sub(1),
            '{' => depth_brace += 1,
            '}' => depth_brace = depth_brace.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            ':' if depth_paren == 0
                && depth_angle == 0
                && depth_brace == 0
                && depth_bracket == 0
                && bytes.get(i + 1) != Some(&b':') =>
            {
                return Some((&s[..i], &s[i + 1..]));
            }
            _ => {}
        }
        i += len;
    }
    None
}

pub(crate) fn matching_close(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote = None;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = s[i..].chars().next().expect("char");
        let len = ch.len_utf8();
        if let Some(q) = quote {
            if ch == '\\' {
                i += len + 1;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += len;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == open {
            depth += 1;
        } else if ch == close && !(close == '>' && i > 0 && bytes[i - 1] == b'-') {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(i);
            }
        }
        i += len;
    }
    None
}
