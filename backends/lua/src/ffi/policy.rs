//! Policy configuration (`policy.toml`), lockfile records (`ffi-lock.json`),
//! and Flick identifier/string formatting helpers for `lua:ffi`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::observations::schema::KNOWN_REQUIRED_OBSERVATIONS;

use super::surface::{BlockKind, FfiError, InputKind, LuaSymbol};

/// User-supplied `policy.toml` beside generated bindings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LuaPolicy {
    /// Refuse `any` / `unknown` instead of mapping to opaque `LuaValue`.
    #[serde(default)]
    pub strict: bool,
    /// Require complete security/retention observations as hard errors rather than `foreign blocked`.
    #[serde(default)]
    pub require_observations: bool,
    /// Mark all supported exports in this package as reviewed (`verified` status).
    #[serde(default)]
    pub reviewed: bool,
    /// Optional `@when` condition override for generated module(s).
    pub when: Option<String>,
    /// Per-symbol policy overrides keyed by host symbol or Flick name.
    #[serde(default)]
    pub exports: BTreeMap<String, ExportPolicy>,
    /// Explicit constructor names for literal unions: `[enums.Method] "GET" = "Get"`.
    #[serde(default)]
    pub enums: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportPolicy {
    /// `"pure"`, `"sync"`, or `"async"`.
    pub mode: Option<String>,
    /// `"multi"`, `"nil_err"`, `"ok_err"`, or `"nullable"`.
    pub returns: Option<String>,
    /// `"call"` or `"owner"`.
    pub retention: Option<String>,
    /// `"dynamic"`, `"snapshot"`, or `"stable"`.
    pub lookup: Option<String>,
    /// `"observable"` or `"raw"`.
    pub metamethod: Option<String>,
    /// `"reentrant"` or `"non_reentrant"`.
    pub reentrancy: Option<String>,
    /// `"normal"`, `"sensitive"`, or `"intrinsic"`.
    pub caller: Option<String>,
    /// `"none"`, `"runtime_check"`, or `"protected"`.
    pub combat: Option<String>,
    /// Custom error mapper function (`String -> E`) and error type `E` for `catch`.
    pub catch: Option<String>,
    pub error: Option<String>,
    pub secret_result: Option<bool>,
    pub secret_sink: Option<bool>,
    #[serde(default)]
    pub secret_args: Vec<usize>,
    #[serde(default)]
    pub requires: Vec<String>,
    pub rename: Option<String>,
}

impl LuaPolicy {
    pub(crate) fn parse(path: &str, raw: &str) -> Result<Self, FfiError> {
        let policy: Self =
            toml::from_str(raw).map_err(|e| FfiError::new(format!("`{path}`: {}", e.message())))?;
        for (name, exp) in &policy.exports {
            validate_choice(
                name,
                "mode",
                exp.mode.as_deref(),
                &["pure", "sync", "async"],
            )?;
            validate_choice(
                name,
                "returns",
                exp.returns.as_deref(),
                &["multi", "nil_err", "ok_err", "nullable"],
            )?;
            validate_choice(
                name,
                "retention",
                exp.retention.as_deref(),
                &["call", "owner", "retained"],
            )?;
            validate_choice(
                name,
                "lookup",
                exp.lookup.as_deref(),
                &["dynamic", "snapshot", "stable"],
            )?;
            validate_choice(
                name,
                "metamethod",
                exp.metamethod.as_deref(),
                &["observable", "raw"],
            )?;
            validate_choice(
                name,
                "reentrancy",
                exp.reentrancy.as_deref(),
                &["reentrant", "non_reentrant"],
            )?;
            validate_choice(
                name,
                "caller",
                exp.caller.as_deref(),
                &["normal", "sensitive", "intrinsic", "restricted_snippet"],
            )?;
            validate_choice(
                name,
                "combat",
                exp.combat.as_deref(),
                &["none", "runtime_check", "protected", "static_capability"],
            )?;
            for req in &exp.requires {
                if !KNOWN_REQUIRED_OBSERVATIONS.contains(&req.as_str()) {
                    return Err(FfiError::new(format!(
                        "`{path}` requires unknown observation `{req}` on `{name}`"
                    )));
                }
            }
        }
        Ok(policy)
    }

    pub(crate) fn for_symbol(&self, symbol: &LuaSymbol) -> Option<&ExportPolicy> {
        self.exports
            .get(&symbol.symbol)
            .or_else(|| self.exports.get(&symbol.flick_name))
    }
}

fn validate_choice(
    export: &str,
    field: &str,
    value: Option<&str>,
    allowed: &[&str],
) -> Result<(), FfiError> {
    if let Some(val) = value
        && !allowed.contains(&val)
    {
        let list: Vec<String> = allowed.iter().map(|a| format!("`\"{a}\"`")).collect();
        return Err(FfiError::new(format!(
            "`{field}` of `{export}` is `\"{val}\"`; expected {}",
            list.join(", ")
        )));
    }
    Ok(())
}

/// Outcome status of one imported symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum BindingStatus {
    /// Supported binding backed by reviewed host/version observations.
    Verified,
    /// Supported binding statically imported from declaration files.
    Imported,
    /// Emitted as `foreign blocked` (needs policy or outside supported ABI subset).
    Blocked,
}

/// Provenance and fingerprint lockfile (`ffi-lock.json`) written alongside `Generated.fl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FfiLockfile {
    pub schema_version: u32,
    pub kind: InputKind,
    pub source_path: String,
    pub source_sha256: String,
    pub policy_sha256: Option<String>,
    pub package: String,
    pub module: String,
    pub generated_path: String,
    pub host_package: Option<String>,
    pub provenance: String,
    pub flavor: Option<String>,
    pub version: Option<String>,
    pub build: Option<String>,
    pub input_revision: Option<String>,
    pub when_condition: String,
    #[serde(default)]
    pub select: Option<Vec<String>>,
    pub entries: Vec<LockEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LockEntry {
    pub symbol: String,
    pub flick_name: String,
    pub status: BindingStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_kind: Option<BlockKind>,
    pub fingerprint: String,
    pub detail: String,
}

/// Converts a package or file stem into a valid `PascalCase` Flick module segment.
pub(crate) fn module_part(raw: &str) -> String {
    let base = raw.rsplit('/').next().unwrap_or(raw);
    let stem = base
        .strip_suffix(".d.luau")
        .or_else(|| base.strip_suffix(".luau"))
        .or_else(|| base.strip_suffix(".d.lua"))
        .or_else(|| base.strip_suffix(".lua"))
        .or_else(|| base.strip_suffix(".json"))
        .or_else(|| base.strip_suffix(".toml"))
        .unwrap_or(base);
    let stem = stem.strip_prefix("host-").unwrap_or(stem);
    pascal_case(stem, "Lua")
}

/// Converts an identifier or literal into a `PascalCase` Flick type/constructor name.
pub(crate) fn pascal_case(raw: &str, fallback_prefix: &str) -> String {
    let mut out = String::new();
    for word in raw
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            for ch in chars {
                out.push(ch);
            }
        }
    }
    match out.chars().next() {
        Some(c) if c.is_ascii_uppercase() => out,
        _ => format!("{fallback_prefix}{out}"),
    }
}

/// Converts a `camelCase` / `PascalCase` / dotted Lua symbol into a valid `snake_case` Flick value name.
pub(crate) fn flick_ident(raw: &str) -> String {
    let normalized = raw.replace(['.', ':'], "_");
    let chars: Vec<char> = normalized
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1).copied();
        let boundary = c.is_ascii_uppercase()
            && prev.is_some_and(|p| {
                p.is_ascii_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_ascii_uppercase() && next.is_some_and(|n| n.is_ascii_lowercase()))
            });
        if boundary && !out.ends_with('_') {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    let trimmed = out.trim_matches('_');
    let mut result = if trimmed.is_empty() {
        "lua_fn".to_owned()
    } else if trimmed.starts_with(|c: char| c.is_ascii_lowercase()) {
        trimmed.to_owned()
    } else {
        format!("lua_{trimmed}")
    };
    if is_flick_keyword(&result) {
        result.push('_');
    }
    result
}

pub(crate) fn is_flick_keyword(word: &str) -> bool {
    matches!(
        word,
        "let"
            | "rec"
            | "in"
            | "if"
            | "then"
            | "else"
            | "match"
            | "with"
            | "fun"
            | "type"
            | "alias"
            | "opaque"
            | "unboxed"
            | "untagged"
            | "module"
            | "exposing"
            | "import"
            | "as"
            | "foreign"
            | "from"
            | "global"
            | "inline"
            | "pure"
            | "effect"
            | "blocked"
            | "sync"
            | "async"
            | "service"
            | "handle"
            | "provide"
            | "try"
            | "catch"
            | "forall"
            | "exists"
            | "where"
            | "class"
            | "instance"
            | "deriving"
            | "true"
            | "false"
            | "for"
            | "yield"
            | "task"
            | "await"
            | "scope"
            | "control"
            | "abort"
            | "tail"
            | "return"
            | "var"
            | "codec"
    )
}

/// Escapes a string as a Flick double-quoted literal.
pub(crate) fn quote_flick(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
