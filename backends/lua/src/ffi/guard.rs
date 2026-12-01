//! Static non-execution guards for Lua, Luau, JSON, and TOML FFI inputs.
//!
//! `lua:ffi` never evaluates host Lua or Luau code; any input containing
//! executable statements, non-empty function bodies, runtime module loaders,
//! or embedded script fields is rejected with `FLICK-F008` at its source span.

use std::iter;

use serde_json::Value as JsonValue;
use toml::Value as TomlValue;

use super::surface::FfiError;

const FORBIDDEN_SCRIPT_KEYS: &[&str] = &[
    "eval",
    "execute",
    "lua_code",
    "luau_code",
    "lua_chunk",
    "script",
    "init_script",
    "loader_script",
];

/// Replaces Lua/Luau comments (`--...` and `--[=[...]=]`) with spaces while
/// preserving newlines and exact byte lengths so spans stay byte-accurate.
pub(crate) fn strip_lua_comments_preserving_offsets(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            out.push(quote);
            i += 1;
            while i < bytes.len() {
                let b = bytes[i];
                out.push(b);
                i += 1;
                if b == b'\\' && i < bytes.len() {
                    out.push(bytes[i]);
                    i += 1;
                } else if b == quote {
                    break;
                }
            }
            continue;
        }
        if bytes[i] == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            if let Some(eq_len) = long_bracket_open(&bytes[i + 2..]) {
                let open_len = 2 + 2 + eq_len;
                out.extend(iter::repeat_n(b' ', open_len));
                i += open_len;
                while i < bytes.len() {
                    if let Some(close_len) = long_bracket_close(&bytes[i..], eq_len) {
                        out.extend(iter::repeat_n(b' ', close_len));
                        i += close_len;
                        break;
                    }
                    out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
                continue;
            }
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| src.to_owned())
}

fn long_bracket_open(slice: &[u8]) -> Option<usize> {
    if *slice.first()? != b'[' {
        return None;
    }
    let mut eq = 0;
    while slice.get(1 + eq) == Some(&b'=') {
        eq += 1;
    }
    (slice.get(1 + eq) == Some(&b'[')).then_some(eq)
}

fn long_bracket_close(slice: &[u8], eq_len: usize) -> Option<usize> {
    if *slice.first()? != b']' {
        return None;
    }
    for k in 0..eq_len {
        if slice.get(1 + k) != Some(&b'=') {
            return None;
        }
    }
    (slice.get(1 + eq_len) == Some(&b']')).then_some(2 + eq_len)
}

/// Checks whether non-JSON/TOML text looks like executable Lua/Luau script code.
pub(crate) fn reject_if_lua_script(path: &str, text: &str) -> Option<FfiError> {
    let trimmed = text.trim_start();
    if trimmed.starts_with("#!") {
        return Some(exec_err(
            path,
            0,
            trimmed.lines().next().map_or(2, str::len),
            "shebang script",
        ));
    }
    let stripped = strip_lua_comments_preserving_offsets(text);
    for (offset, line) in line_offsets(&stripped) {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        for kw in [
            "function ",
            "local ",
            "return ",
            "require(",
            "require ",
            "loadstring(",
            "dofile(",
            "for ",
            "while ",
            "if ",
            "do",
        ] {
            if t.starts_with(kw) {
                return Some(exec_err(path, offset, offset + line.len(), t));
            }
        }
        if let Some((callee, _)) = t.split_once('(')
            && !callee.is_empty()
            && callee
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == ':')
            && callee.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        {
            return Some(exec_err(path, offset, offset + line.len(), t));
        }
    }
    None
}

/// Enforces that a `.d.luau` file contains only static Luau `declare` and `type` items.
pub(crate) fn reject_executable_luau(path: &str, text: &str) -> Result<(), FfiError> {
    if text.trim_start().starts_with("#!") {
        return Err(exec_err(path, 0, 2, "shebang script header"));
    }
    let stripped = strip_lua_comments_preserving_offsets(text);
    let mut in_declare_class = false;
    let mut brace_depth: i32 = 0;
    let mut paren_depth: i32 = 0;

    for (offset, raw_line) in line_offsets(&stripped) {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let start = offset + raw_line.find(|c: char| !c.is_whitespace()).unwrap_or(0);
        let end = offset + raw_line.trim_end().len();

        if brace_depth > 0 || paren_depth > 0 {
            check_forbidden_calls(path, trimmed, start, end)?;
            update_delims(trimmed, &mut brace_depth, &mut paren_depth);
            continue;
        }

        if in_declare_class {
            if trimmed == "end" {
                in_declare_class = false;
                continue;
            }
            if trimmed.starts_with("function ") {
                if contains_end_keyword_after_sig(trimmed) {
                    return Err(exec_err(
                        path,
                        start,
                        end,
                        "executable `function ... end` body inside `declare class`",
                    ));
                }
                update_delims(trimmed, &mut brace_depth, &mut paren_depth);
                continue;
            }
            check_forbidden_calls(path, trimmed, start, end)?;
            if is_executable_statement_start(trimmed) {
                return Err(exec_err(path, start, end, trimmed));
            }
            update_delims(trimmed, &mut brace_depth, &mut paren_depth);
            continue;
        }

        if trimmed.starts_with("declare class ") {
            in_declare_class = true;
            continue;
        }
        if trimmed.starts_with("declare function ") {
            if contains_end_keyword_after_sig(trimmed) {
                return Err(exec_err(
                    path,
                    start,
                    end,
                    "`declare function` must not carry an executable `end` body",
                ));
            }
            update_delims(trimmed, &mut brace_depth, &mut paren_depth);
            continue;
        }
        if trimmed.starts_with("declare ")
            || trimmed.starts_with("export type ")
            || trimmed.starts_with("type ")
        {
            check_forbidden_calls(path, trimmed, start, end)?;
            update_delims(trimmed, &mut brace_depth, &mut paren_depth);
            continue;
        }

        return Err(exec_err(path, start, end, trimmed));
    }
    Ok(())
}

/// Enforces that a `LuaLS` file contains only `---@` annotations, empty table
/// namespace stubs (`M = {}`), empty `function ...() end` stubs, and `return M`.
pub(crate) fn reject_executable_luals(path: &str, text: &str) -> Result<(), FfiError> {
    if text.trim_start().starts_with("#!") {
        return Err(exec_err(path, 0, 2, "shebang script header"));
    }
    let stripped = strip_lua_comments_preserving_offsets(text);
    let bytes = stripped.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b';') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let stmt_start = i;
        let rest = &stripped[i..];

        if let Some(after_fn) = strip_function_stub_prefix(rest) {
            let fn_offset = stripped.len() - after_fn.len();
            let consumed = consume_empty_function_stub(path, &stripped, stmt_start, fn_offset)?;
            i = consumed;
            continue;
        }

        let line_end = rest.find('\n').map_or(stripped.len(), |n| i + n);
        let line = stripped[i..line_end].trim();
        let span_end = i + stripped[i..line_end].trim_end().len();

        if is_empty_table_stub(line) || is_bare_module_return(line) {
            i = line_end;
            continue;
        }

        return Err(exec_err(path, stmt_start, span_end, line));
    }
    Ok(())
}

fn strip_function_stub_prefix(rest: &str) -> Option<&str> {
    if let Some(after_local) = rest.strip_prefix("local")
        && after_local.starts_with(char::is_whitespace)
    {
        let trimmed = after_local.trim_start();
        if let Some(after_fn) = trimmed.strip_prefix("function")
            && after_fn.starts_with(char::is_whitespace)
        {
            return Some(after_fn.trim_start());
        }
    }
    let after_fn = rest.strip_prefix("function")?;
    after_fn
        .starts_with(char::is_whitespace)
        .then(|| after_fn.trim_start())
}

fn consume_empty_function_stub(
    path: &str,
    stripped: &str,
    stmt_start: usize,
    name_start: usize,
) -> Result<usize, FfiError> {
    let after_name = &stripped[name_start..];
    let Some(open_rel) = after_name.find('(') else {
        let end = after_name
            .find('\n')
            .map_or(stripped.len(), |n| name_start + n);
        return Err(exec_err(
            path,
            stmt_start,
            end,
            "malformed `function` stub without parameter list",
        ));
    };
    let name_part = after_name[..open_rel].trim();
    if name_part.is_empty() || !is_dotted_or_colon_ident(name_part) {
        return Err(exec_err(
            path,
            stmt_start,
            name_start + open_rel,
            "anonymous or computed `function` expression requires code execution",
        ));
    }
    let params_open = name_start + open_rel;
    let Some(close_rel) = stripped[params_open + 1..].find(')') else {
        return Err(
            FfiError::new(format!("unclosed parameter list in `function {name_part}`")).at(
                path,
                u32_pos(stmt_start),
                u32_pos(stripped.len()),
            ),
        );
    };
    let params_close = params_open + 1 + close_rel;
    let after_close = &stripped[params_close + 1..];
    let trimmed_body = after_close.trim_start();
    let ws_skipped = after_close.len() - trimmed_body.len();
    let body_pos = params_close + 1 + ws_skipped;

    let Some(after_end) = trimmed_body.strip_prefix("end") else {
        let err_end = trimmed_body
            .find('\n')
            .map_or(stripped.len(), |n| body_pos + n);
        return Err(exec_err(
            path,
            stmt_start,
            err_end.max(body_pos + 1),
            &format!("non-empty function body in `{name_part}`"),
        ));
    };
    if after_end
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(exec_err(
            path,
            stmt_start,
            body_pos + 4,
            &format!("non-empty function body in `{name_part}`"),
        ));
    }
    Ok(body_pos + 3)
}

fn is_empty_table_stub(line: &str) -> bool {
    let line = line.trim_end_matches(';').trim();
    let rest = match line.strip_prefix("local") {
        Some(after) if after.starts_with(char::is_whitespace) => after.trim_start(),
        Some(_) | None => line,
    };
    let Some((lhs, rhs)) = rest.split_once('=') else {
        return false;
    };
    if rhs.contains('=') {
        return false;
    }
    let lhs = lhs.trim();
    let rhs = rhs.trim();
    is_dotted_ident(lhs) && (rhs == "{}" || rhs == "{ }")
}

fn is_bare_module_return(line: &str) -> bool {
    let line = line.trim_end_matches(';').trim();
    let Some(after) = line.strip_prefix("return") else {
        return false;
    };
    if !after.starts_with(char::is_whitespace) {
        return false;
    }
    is_simple_ident(after.trim())
}

fn is_simple_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !is_lua_keyword(s)
}

fn is_dotted_ident(s: &str) -> bool {
    !s.is_empty() && s.split('.').all(is_simple_ident)
}

fn is_dotted_or_colon_ident(s: &str) -> bool {
    match s.split_once(':') {
        Some((prefix, method)) => is_dotted_ident(prefix) && is_simple_ident(method),
        None => is_dotted_ident(s),
    }
}

fn is_lua_keyword(s: &str) -> bool {
    matches!(
        s,
        "and"
            | "break"
            | "do"
            | "else"
            | "elseif"
            | "end"
            | "false"
            | "for"
            | "function"
            | "if"
            | "in"
            | "local"
            | "nil"
            | "not"
            | "or"
            | "repeat"
            | "return"
            | "then"
            | "true"
            | "until"
            | "while"
    )
}

fn is_executable_statement_start(trimmed: &str) -> bool {
    for kw in [
        "local ", "return", "if ", "for ", "while ", "repeat", "do ", "do\n",
    ] {
        if trimmed == kw.trim() || trimmed.starts_with(kw) {
            return true;
        }
    }
    if let Some((lhs, _)) = trimmed.split_once('=')
        && !lhs.contains(':')
        && !trimmed.starts_with("type ")
        && !trimmed.starts_with("export type ")
    {
        return true;
    }
    false
}

fn check_forbidden_calls(
    path: &str,
    trimmed: &str,
    start: usize,
    end: usize,
) -> Result<(), FfiError> {
    for forbidden in [
        "require(",
        "loadstring(",
        "dofile(",
        "loadfile(",
        "pcall(",
        "xpcall(",
    ] {
        if trimmed.contains(forbidden) {
            return Err(exec_err(path, start, end, trimmed));
        }
    }
    Ok(())
}

fn contains_end_keyword_after_sig(line: &str) -> bool {
    if let Some((_, after)) = line.rsplit_once(')') {
        let tokens: Vec<&str> = after
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty())
            .collect();
        return tokens.contains(&"end");
    }
    false
}

fn update_delims(line: &str, braces: &mut i32, parens: &mut i32) {
    let mut in_str = None;
    for ch in line.chars() {
        if let Some(q) = in_str {
            if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_str = Some(ch),
            '{' => *braces += 1,
            '}' => *braces = (*braces - 1).max(0),
            '(' => *parens += 1,
            ')' => *parens = (*parens - 1).max(0),
            _ => {}
        }
    }
}

/// Rejects JSON payloads containing embedded executable script/eval fields.
pub(crate) fn reject_executable_json(path: &str, val: &JsonValue) -> Result<(), FfiError> {
    match val {
        JsonValue::Object(map) => {
            for (k, v) in map {
                if FORBIDDEN_SCRIPT_KEYS.contains(&k.as_str()) {
                    return Err(FfiError::new(format!(
                        "`{path}` requires code execution via field `{k}`; `lua:ffi` accepts static declarations only"
                    ))
                    .at(path, 0, 0));
                }
                reject_executable_json(path, v)?;
            }
            Ok(())
        }
        JsonValue::Array(items) => {
            for item in items {
                reject_executable_json(path, item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Rejects TOML payloads containing embedded executable script/eval fields.
pub(crate) fn reject_executable_toml(path: &str, val: &TomlValue) -> Result<(), FfiError> {
    match val {
        TomlValue::Table(map) => {
            for (k, v) in map {
                if FORBIDDEN_SCRIPT_KEYS.contains(&k.as_str()) {
                    return Err(FfiError::new(format!(
                        "`{path}` requires code execution via field `{k}`; `lua:ffi` accepts static declarations only"
                    ))
                    .at(path, 0, 0));
                }
                reject_executable_toml(path, v)?;
            }
            Ok(())
        }
        TomlValue::Array(items) => {
            for item in items {
                reject_executable_toml(path, item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn line_offsets(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut offset = 0;
    text.split('\n').map(move |line| {
        let start = offset;
        offset += line.len() + 1;
        (start, line.strip_suffix('\r').unwrap_or(line))
    })
}

fn u32_pos(pos: usize) -> u32 {
    u32::try_from(pos).unwrap_or(u32::MAX)
}

fn exec_err(path: &str, start: usize, end: usize, snippet: &str) -> FfiError {
    let preview: String = snippet.chars().take(72).collect();
    FfiError::new(format!(
        "`{path}` requires Lua/Luau code execution (`{preview}`); `lua:ffi` parses static declarations only"
    ))
    .at(path, u32_pos(start), u32_pos(end))
    .with_help("remove executable statements and function bodies, leaving only static type/API declarations")
}
