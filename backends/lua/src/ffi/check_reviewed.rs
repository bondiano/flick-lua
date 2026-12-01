//! Verification of hand-written `foreign` declarations carrying `reviewed "..."`
//! provenance pins for `lua:ffi check`.

use std::collections::BTreeMap;
use std::path::Path;

use flick_backend::command::{Diagnostic, File, Span};

use crate::observations::schema::{CallerContext, CombatPolicy};

use super::parse_surface;
use super::surface::{CallTarget, LuaSurface, LuaSymbol, LuaType, ReturnShape};

/// A hand-written `foreign` binding carrying `reviewed "<prov> sha256:..."`.
#[derive(Debug, Clone)]
pub(crate) struct ReviewedBinding {
    pub file_path: String,
    pub flick_name: String,
    pub receiver_type: Option<String>,
    pub host_target: String,
    pub provenance_prefix: String,
    pub fingerprint: String,
    pub raw_reviewed: String,
    pub metadata_lines: Vec<String>,
    pub is_async_sig: bool,
    pub span: (u32, u32),
}

pub(super) fn load_explicit_surfaces(
    explicit_sources: &[String],
    inputs: &[File],
    cached: &mut BTreeMap<(String, Option<String>), LuaSurface>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for src_path in explicit_sources {
        let Some(file) = inputs.iter().find(|f| &f.path == src_path) else {
            continue;
        };
        let key = (file.path.clone(), None);
        if cached.contains_key(&key) {
            continue;
        }
        let text = String::from_utf8_lossy(&file.bytes);
        match parse_surface(&file.path, &text, None, None, None) {
            Ok(surface) => {
                cached.insert(key, surface);
            }
            Err(err) => diagnostics.push(super::wire_error(err)),
        }
    }
}

pub(super) fn check_one_reviewed(
    rb: &ReviewedBinding,
    inputs: &[File],
    cached: &mut BTreeMap<(String, Option<String>), LuaSurface>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let prov_subject = rb
        .provenance_prefix
        .split('@')
        .next()
        .unwrap_or(&rb.provenance_prefix);
    let Some(surface) =
        find_or_load_surface_for_provenance(prov_subject, inputs, cached, diagnostics)
    else {
        diagnostics.push(span_diag(
            "F008",
            format!(
                "no API definition source found for reviewed binding `{}` (`{}`); pass `--source <file>`",
                rb.flick_name, rb.provenance_prefix
            ),
            &rb.file_path,
            rb.span,
            None,
        ));
        return;
    };

    let is_method_meta = rb
        .metadata_lines
        .iter()
        .any(|m| m == "method" || m == "this");
    let candidate_method = rb
        .receiver_type
        .as_ref()
        .filter(|_| is_method_meta)
        .map(|cls| format!("{cls}:{}", rb.host_target));

    let found_sym = candidate_method
        .as_deref()
        .and_then(|cm| surface.find(cm))
        .or_else(|| surface.find(&rb.host_target))
        .or_else(|| surface.find(&rb.flick_name));

    let Some(sym) = found_sym else {
        diagnostics.push(span_diag(
            "F007",
            format!(
                "`{}` no longer declares `{}`, which `{}` was reviewed against",
                surface.provenance_id(),
                candidate_method.as_deref().unwrap_or(&rb.host_target),
                rb.flick_name
            ),
            &rb.file_path,
            rb.span,
            None,
        ));
        return;
    };

    let current_prov = surface.provenance_id();
    if rb.provenance_prefix != current_prov || rb.fingerprint != sym.fingerprint {
        diagnostics.push(span_diag(
            "F007",
            format!(
                "the declaration or version of `{}` changed since `{}` was reviewed against `{}`",
                sym.symbol, rb.flick_name, rb.raw_reviewed
            ),
            &rb.file_path,
            rb.span,
            Some(format!(
                "review `{}` against `{current_prov}` and update `reviewed \"{current_prov} {}\"`",
                rb.flick_name, sym.fingerprint
            )),
        ));
    }

    for (required_meta, why) in required_metadata_for_symbol(sym) {
        if !satisfies_required_meta(rb, required_meta) {
            diagnostics.push(span_diag(
                "F007",
                format!(
                    "`{}` {why}: reviewed binding `{}` is missing required `{required_meta}` metadata",
                    sym.symbol, rb.flick_name
                ),
                &rb.file_path,
                rb.span,
                None,
            ));
        }
    }
}

fn required_metadata_for_symbol(sym: &LuaSymbol) -> Vec<(&'static str, &'static str)> {
    let mut reqs = Vec::new();
    if matches!(sym.target, CallTarget::Method { .. }) {
        reqs.push(("method", "is a Lua `:` method"));
    }
    for sig in &sym.signatures {
        if sig
            .params
            .iter()
            .any(|p| matches!(p.ty, LuaType::Callback { .. }))
            && !reqs.iter().any(|(m, _)| *m == "retention")
        {
            reqs.push(("retention", "takes a callback"));
        }
        match &sig.ret {
            ReturnShape::Single(LuaType::Optional(_)) => {
                if !reqs.iter().any(|(m, _)| *m == "nullable") {
                    reqs.push(("nullable", "may return `nil`"));
                }
            }
            ReturnShape::Multi(_) => {
                if !reqs.iter().any(|(m, _)| *m == "returns multi") {
                    reqs.push(("returns multi", "returns multiple Lua values"));
                }
            }
            ReturnShape::CorrelatedNilErr { .. } => {
                if !reqs.iter().any(|(m, _)| *m == "returns nil_err") {
                    reqs.push(("returns nil_err", "returns correlated `(val, err)`"));
                }
            }
            ReturnShape::CorrelatedOkErr { .. } => {
                if !reqs.iter().any(|(m, _)| *m == "returns ok_err") {
                    reqs.push(("returns ok_err", "returns correlated `(ok, err)`"));
                }
            }
            ReturnShape::Void | ReturnShape::Single(_) => {}
        }
    }
    if sym.observations.yields {
        reqs.push(("yields", "may yield the running Lua coroutine"));
    }
    if sym.observations.combat != CombatPolicy::None {
        reqs.push(("combat", "is subject to WoW combat lockdown restrictions"));
    }
    if sym.observations.caller != CallerContext::Normal {
        reqs.push(("caller", "is sensitive to caller security/taint context"));
    }
    if sym.observations.secret.result {
        reqs.push(("secret_result", "may return a Midnight secret value"));
    }
    if sym.observations.secret.sink {
        reqs.push(("secret_sink", "is an approved Midnight secret sink"));
    }
    if !sym.observations.secret.args.is_empty() {
        reqs.push(("secret_arg", "accepts a Midnight secret argument"));
    }
    reqs
}

fn satisfies_required_meta(rb: &ReviewedBinding, req: &str) -> bool {
    match req {
        "method" => rb
            .metadata_lines
            .iter()
            .any(|m| m == "method" || m == "this"),
        "yields" => rb.is_async_sig && rb.metadata_lines.iter().any(|m| m == "yields"),
        "returns multi" | "returns nil_err" | "returns ok_err" => {
            rb.metadata_lines.iter().any(|m| m == req)
        }
        prefix => rb
            .metadata_lines
            .iter()
            .any(|m| m == prefix || m.starts_with(&format!("{prefix} "))),
    }
}

fn find_or_load_surface_for_provenance<'a>(
    subject: &str,
    inputs: &[File],
    cached: &'a mut BTreeMap<(String, Option<String>), LuaSurface>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<&'a LuaSurface> {
    let existing_key = cached
        .iter()
        .find(|(_, s)| s.flavor.as_deref() == Some(subject) || s.package == subject)
        .map(|(k, _)| k.clone());
    if let Some(k) = existing_key {
        return cached.get(&k);
    }

    for file in inputs {
        if !is_candidate_source_path(&file.path) {
            continue;
        }
        let flavor_hint =
            (subject.starts_with("wow-") || subject.starts_with("love-")).then_some(subject);
        let key = (file.path.clone(), flavor_hint.map(str::to_owned));
        if cached.contains_key(&key) {
            continue;
        }
        let text = String::from_utf8_lossy(&file.bytes);
        match parse_surface(&file.path, &text, None, None, flavor_hint) {
            Ok(surface)
                if surface.flavor.as_deref() == Some(subject) || surface.package == subject =>
            {
                cached.insert(key.clone(), surface);
                return cached.get(&key);
            }
            Ok(surface) => {
                cached.insert(key, surface);
            }
            Err(err) => {
                if flavor_hint.is_some() {
                    diagnostics.push(super::wire_error(err));
                }
            }
        }
    }
    None
}

fn is_candidate_source_path(path: &str) -> bool {
    let ext = Path::new(path).extension();
    let is_luau = ext.is_some_and(|e| e.eq_ignore_ascii_case("luau"));
    let is_d_lua = path.len() >= 6 && path[path.len() - 6..].eq_ignore_ascii_case(".d.lua");
    let is_wow_snap = Path::new(path)
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("api-snapshot.json"));
    let is_defs_file = path.starts_with("defs/")
        && ext.is_some_and(|e| {
            e.eq_ignore_ascii_case("json")
                || e.eq_ignore_ascii_case("toml")
                || e.eq_ignore_ascii_case("lua")
        });
    is_luau || is_d_lua || is_wow_snap || is_defs_file
}

/// Scans a non-generated `.fl` file for `foreign` declarations carrying `reviewed "..."`.
pub(crate) fn scan_reviewed_bindings(file_path: &str, text: &str) -> Vec<ReviewedBinding> {
    let mut out = Vec::new();
    let lines: Vec<(usize, &str)> = line_byte_offsets(text).collect();
    let mut last_sig: Option<(&str, &str)> = None;
    let mut i = 0;

    while i < lines.len() {
        let (_, raw_line) = lines[i];
        let trimmed = raw_line.trim();
        if !trimmed.is_empty()
            && !trimmed.starts_with("//")
            && !trimmed.starts_with("foreign ")
            && let Some((lhs_raw, rhs)) = trimmed.split_once(':')
        {
            let lhs = lhs_raw.trim();
            if !lhs.is_empty() && !lhs.contains(' ') {
                last_sig = Some((lhs, rhs.trim()));
            }
        }

        if let Some(after_foreign) = trimmed.strip_prefix("foreign ")
            && !after_foreign.starts_with("module ")
            && !after_foreign.starts_with("blocked ")
        {
            let (maybe_rb, next_i) =
                parse_foreign_reviewed_block(file_path, &lines, i, after_foreign, last_sig);
            if let Some(rb) = maybe_rb {
                out.push(rb);
            }
            i = next_i;
            continue;
        }
        i += 1;
    }

    out
}

fn parse_foreign_reviewed_block(
    file_path: &str,
    lines: &[(usize, &str)],
    start_idx: usize,
    after_foreign: &str,
    last_sig: Option<(&str, &str)>,
) -> (Option<ReviewedBinding>, usize) {
    let rest = after_foreign
        .strip_prefix("pure ")
        .or_else(|| after_foreign.strip_prefix("effect "))
        .unwrap_or(after_foreign);
    let Some((fname_raw, from_part)) = rest.split_once(" from ") else {
        return (None, start_idx + 1);
    };
    let flick_name = fname_raw.trim().to_owned();
    let host_target = extract_last_quoted(from_part.trim()).unwrap_or_default();
    let (receiver_type, is_async_sig) = parse_sig_receiver_and_async(&flick_name, last_sig);

    let mut meta_lines = Vec::new();
    let mut reviewed_found: Option<(String, (u32, u32))> = None;
    let mut j = start_idx + 1;
    while j < lines.len() {
        let (m_off, m_raw) = lines[j];
        if m_raw.trim().is_empty() || (!m_raw.starts_with(' ') && !m_raw.starts_with('\t')) {
            break;
        }
        let m_trim = m_raw.trim();
        if m_trim.starts_with("//") {
            j += 1;
            continue;
        }
        if let Some(rev_arg) = m_trim.strip_prefix("reviewed ")
            && let Some(unquoted) = extract_last_quoted(rev_arg)
        {
            let start = m_off + m_raw.find("reviewed").unwrap_or(0);
            let end = m_off + m_raw.trim_end().len();
            reviewed_found = Some((
                unquoted,
                (
                    u32::try_from(start).unwrap_or(0),
                    u32::try_from(end).unwrap_or(0),
                ),
            ));
        }
        meta_lines.push(m_trim.to_owned());
        j += 1;
    }

    let rb = reviewed_found.map(|(raw_rev, span)| {
        let mut parts = raw_rev.split_whitespace();
        let prov_prefix = parts.next().unwrap_or("").to_owned();
        let fingerprint = parts.next().unwrap_or("").to_owned();
        ReviewedBinding {
            file_path: file_path.to_owned(),
            flick_name,
            receiver_type,
            host_target,
            provenance_prefix: prov_prefix,
            fingerprint,
            raw_reviewed: raw_rev,
            metadata_lines: meta_lines,
            is_async_sig,
            span,
        }
    });
    (rb, j)
}

fn parse_sig_receiver_and_async(
    flick_name: &str,
    last_sig: Option<(&str, &str)>,
) -> (Option<String>, bool) {
    let Some((_, sbody)) = last_sig.filter(|(sn, _)| *sn == flick_name) else {
        return (None, false);
    };
    let first_arg = sbody
        .split("->")
        .next()
        .unwrap_or("")
        .trim()
        .trim_start_matches("forall ")
        .split('.')
        .next_back()
        .unwrap_or("")
        .trim();
    let recv = first_arg
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_uppercase())
        .then(|| first_arg.split_whitespace().next().unwrap_or("").to_owned());
    (recv, sbody.contains("{Async"))
}

fn extract_last_quoted(s: &str) -> Option<String> {
    let end = s.rfind('"')?;
    let before = &s[..end];
    let start = before.rfind('"')?;
    Some(before[start + 1..].to_owned())
}

fn line_byte_offsets(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut offset = 0usize;
    text.split('\n').map(move |line| {
        let start = offset;
        offset += line.len() + 1;
        (start, line.strip_suffix('\r').unwrap_or(line))
    })
}

fn span_diag(
    code: &str,
    message: String,
    path: &str,
    span: (u32, u32),
    help: Option<String>,
) -> Diagnostic {
    let mut d = Diagnostic::error(code, message);
    d.span = Some(Span {
        path: path.to_owned(),
        start: span.0,
        end: span.1,
    });
    d.help = help;
    d
}
