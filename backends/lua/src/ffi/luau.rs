//! Static `.d.luau` declaration parser for Roblox and Luau hosts.
//!
//! Reads `type` / `export type` aliases, `declare function`, `declare class ... end`
//! (methods with `self`, static functions, and `RBXScriptSignal<...>` events),
//! and `declare <ns>: { ... }` namespace tables without executing Luau code.

use flick_backend::sha256;

use super::guard::reject_executable_luau;
use super::luau_sig::{
    DocTags, balanced_delims, parse_luau_function, strip_inline_comment,
    symbol_from_type_annotation,
};
use super::surface::{
    CallTarget, DialectReq, EventStyle, FfiError, InputKind, LuaParam, LuaSignature, LuaSurface,
    LuaSymbol, LuaType, NominalType, RetentionPolicy, ReturnShape, flick_ident, pascal_case,
};
use super::type_expr::{TypeScope, split_top_level, split_top_level_colon};

/// Parses a static `.d.luau` definition file into a [`LuaSurface`].
pub(crate) fn parse_luau(
    path: &str,
    text: &str,
    name_override: Option<&str>,
    flavor_override: Option<&str>,
) -> Result<LuaSurface, FfiError> {
    reject_executable_luau(path, text)?;

    let mut pkg = name_override.map_or_else(|| default_pkg_from_path(path), str::to_owned);
    let mut version = None;
    let mut revision = None;
    let mut flavor = flavor_override.map(str::to_owned);

    for line in text.lines().take(24) {
        let trimmed = line.trim();
        let Some(comment) = trimmed.strip_prefix("--") else {
            if !trimmed.is_empty() {
                break;
            }
            continue;
        };
        let body = comment.trim_start_matches('-').trim();
        if let Some(v) = body.strip_prefix("@package ") {
            if name_override.is_none() {
                v.trim().clone_into(&mut pkg);
            }
        } else if let Some(v) = body.strip_prefix("@version ") {
            version = Some(v.trim().to_owned());
        } else if let Some(v) = body.strip_prefix("@revision ") {
            revision = Some(v.trim().to_owned());
        } else if let Some(v) = body.strip_prefix("@flavor ")
            && flavor.is_none()
        {
            flavor = Some(v.trim().to_owned());
        }
    }

    let mut scope = TypeScope::default();
    collect_declarations(text, &mut scope);

    let symbols = parse_items(path, text, &mut scope, revision.as_deref())?;
    let host_tag = flavor.as_deref().unwrap_or(if pkg.contains("roblox") {
        "roblox"
    } else {
        "luau"
    });
    let when_condition = format!("lua && {host_tag}");
    let mut host_tags = vec![host_tag.to_owned()];
    if host_tag != "luau" {
        host_tags.push("luau".to_owned());
    }
    host_tags.push("custom-host".to_owned());

    Ok(LuaSurface {
        kind: InputKind::Luau,
        source_path: path.to_owned(),
        source_sha256: sha256(text.as_bytes()),
        package: pkg,
        flavor,
        version,
        build: None,
        input_revision: revision,
        dialect: DialectReq::Lua51,
        when_condition,
        host_tags,
        types: scope.handles,
        enums: scope.enums,
        symbols,
    })
}

fn default_pkg_from_path(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    base.strip_suffix(".d.luau")
        .or_else(|| base.strip_suffix(".luau"))
        .unwrap_or(base)
        .to_owned()
}

fn collect_declarations(text: &str, scope: &mut TypeScope) {
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = strip_inline_comment(lines[i]).trim();
        if let Some(rest) = trimmed
            .strip_prefix("export type ")
            .or_else(|| trimmed.strip_prefix("type "))
        {
            let mut stmt = rest.to_owned();
            while !balanced_delims(&stmt) && i + 1 < lines.len() {
                i += 1;
                stmt.push(' ');
                stmt.push_str(strip_inline_comment(lines[i]).trim());
            }
            if let Some((lhs, rhs)) = stmt.split_once('=') {
                let lhs_name = lhs.split('<').next().unwrap_or(lhs).trim();
                scope.register_alias(lhs_name, rhs.trim());
            }
        } else if let Some(rest) = trimmed.strip_prefix("declare class ") {
            let class_raw = rest.split_whitespace().next().unwrap_or("").trim();
            if !class_raw.is_empty() {
                let name = pascal_case(class_raw, "Luau");
                scope.handles.insert(
                    class_raw.to_owned(),
                    NominalType {
                        name: name.clone(),
                        region_scoped: false,
                        secret: false,
                        doc: None,
                    },
                );
                scope.handles.entry(name.clone()).or_insert(NominalType {
                    name,
                    region_scoped: false,
                    secret: false,
                    doc: None,
                });
            }
        }
        i += 1;
    }
}

fn parse_items(
    path: &str,
    text: &str,
    scope: &mut TypeScope,
    revision: Option<&str>,
) -> Result<Vec<LuaSymbol>, FfiError> {
    let lines: Vec<&str> = text.lines().collect();
    let mut symbols = Vec::new();
    let mut doc = DocTags::default();
    let mut i = 0;

    while i < lines.len() {
        let raw_line = lines[i].trim();
        if raw_line.is_empty() {
            doc = DocTags::default();
            i += 1;
            continue;
        }
        if raw_line.starts_with("--") {
            doc.absorb_comment(raw_line)?;
            i += 1;
            continue;
        }

        let clean = strip_inline_comment(lines[i]).trim();
        if clean.starts_with("export type ") || clean.starts_with("type ") {
            let mut stmt = clean.to_owned();
            while !balanced_delims(&stmt) && i + 1 < lines.len() {
                i += 1;
                stmt.push(' ');
                stmt.push_str(strip_inline_comment(lines[i]).trim());
            }
            doc = DocTags::default();
            i += 1;
            continue;
        }

        if let Some(rest) = clean.strip_prefix("declare class ") {
            let class_raw = rest.split_whitespace().next().unwrap_or("").trim();
            let class_name = pascal_case(class_raw, "Luau");
            if let Some(entry) = scope.handles.get_mut(&class_name)
                && entry.doc.is_none()
            {
                entry.doc = doc.take_doc();
            }
            doc = DocTags::default();
            i += 1;
            i = parse_class_members(path, &lines, i, &class_name, scope, revision, &mut symbols)?;
            continue;
        }

        if let Some(rest) = clean.strip_prefix("declare function ") {
            let mut stmt = rest.to_owned();
            while !balanced_delims(&stmt) && i + 1 < lines.len() {
                i += 1;
                stmt.push(' ');
                stmt.push_str(strip_inline_comment(lines[i]).trim());
            }
            let sym = parse_luau_function(path, None, &stmt, &doc, scope, revision)?;
            symbols.push(sym);
            doc = DocTags::default();
            i += 1;
            continue;
        }

        if let Some(rest) = clean.strip_prefix("declare ") {
            i = parse_declare_global(path, &lines, i, rest, &doc, scope, revision, &mut symbols)?;
            doc = DocTags::default();
            continue;
        }

        i += 1;
    }

    Ok(symbols)
}

fn parse_class_members(
    path: &str,
    lines: &[&str],
    mut i: usize,
    class_name: &str,
    scope: &TypeScope,
    revision: Option<&str>,
    symbols: &mut Vec<LuaSymbol>,
) -> Result<usize, FfiError> {
    let mut member_doc = DocTags::default();
    while i < lines.len() {
        let raw = lines[i].trim();
        if raw.is_empty() {
            member_doc = DocTags::default();
            i += 1;
            continue;
        }
        if raw.starts_with("--") {
            member_doc.absorb_comment(raw)?;
            i += 1;
            continue;
        }
        let clean = strip_inline_comment(lines[i]).trim();
        if clean == "end" {
            return Ok(i + 1);
        }
        if let Some(fn_rest) = clean.strip_prefix("function ") {
            let mut stmt = fn_rest.to_owned();
            while !balanced_delims(&stmt) && i + 1 < lines.len() {
                i += 1;
                stmt.push(' ');
                stmt.push_str(strip_inline_comment(lines[i]).trim());
            }
            let sym =
                parse_luau_function(path, Some(class_name), &stmt, &member_doc, scope, revision)?;
            symbols.push(sym);
            member_doc = DocTags::default();
            i += 1;
            continue;
        }
        let prop_clean = clean.strip_prefix("readonly ").unwrap_or(clean);
        if let Some((prop_name, prop_ty)) = split_top_level_colon(prop_clean) {
            let prop_name = prop_name.trim();
            let prop_ty = prop_ty.trim();
            if let Some(ev_params) = scope.parse_signal_payload(prop_ty) {
                let mut obs = member_doc.to_observations();
                if obs.retention.is_none() {
                    obs.retention = Some(RetentionPolicy::Owner);
                }
                let mut params = vec![LuaParam {
                    name: "self".into(),
                    ty: LuaType::Handle {
                        name: class_name.to_owned(),
                        region: None,
                    },
                    optional: false,
                }];
                params.extend(ev_params);
                let symbol = format!("{class_name}.{prop_name}");
                let flick_name = flick_ident(&format!("{class_name}_on_{prop_name}"));
                symbols.push(
                    LuaSymbol {
                        symbol,
                        flick_name,
                        target: CallTarget::Event {
                            receiver: Some(class_name.to_owned()),
                            event_name: prop_name.to_owned(),
                            connect_style: EventStyle::RobloxSignal,
                        },
                        signatures: vec![LuaSignature {
                            type_params: Vec::new(),
                            params,
                            variadic: None,
                            ret: ReturnShape::Void,
                        }],
                        observations: obs,
                        fingerprint: String::new(),
                        doc: member_doc.take_doc(),
                    }
                    .with_computed_fingerprint(revision),
                );
            }
        }
        member_doc = DocTags::default();
        i += 1;
    }
    Ok(i)
}

#[allow(clippy::too_many_arguments)]
fn parse_declare_global(
    path: &str,
    lines: &[&str],
    mut i: usize,
    rest: &str,
    doc: &DocTags,
    scope: &TypeScope,
    revision: Option<&str>,
    symbols: &mut Vec<LuaSymbol>,
) -> Result<usize, FfiError> {
    let Some((name_raw, rhs_start)) = split_top_level_colon(rest) else {
        return Err(
            FfiError::new(format!("expected `: <type>` in `declare {rest}`")).at(path, 0, 0),
        );
    };
    let global_name = name_raw.trim();
    let rhs_trim = rhs_start.trim();

    if rhs_trim == "{" {
        i += 1;
        let mut field_doc = DocTags::default();
        while i < lines.len() {
            let raw = lines[i].trim();
            if raw.is_empty() {
                field_doc = DocTags::default();
                i += 1;
                continue;
            }
            if raw.starts_with("--") {
                field_doc.absorb_comment(raw)?;
                i += 1;
                continue;
            }
            let clean = strip_inline_comment(lines[i])
                .trim()
                .trim_end_matches([',', ';'])
                .trim();
            if clean == "}" {
                return Ok(i + 1);
            }
            if let Some((field_name, field_ty)) = split_top_level_colon(clean) {
                let full_sym = format!("{global_name}.{}", field_name.trim());
                symbols.push(symbol_from_type_annotation(
                    &full_sym,
                    field_ty.trim(),
                    &field_doc,
                    scope,
                    revision,
                ));
            }
            field_doc = DocTags::default();
            i += 1;
        }
        return Ok(i);
    }

    let mut full_rhs = rhs_trim.to_owned();
    while !balanced_delims(&full_rhs) && i + 1 < lines.len() {
        i += 1;
        full_rhs.push(' ');
        full_rhs.push_str(strip_inline_comment(lines[i]).trim());
    }
    if full_rhs.starts_with('{') && full_rhs.ends_with('}') {
        let inner = &full_rhs[1..full_rhs.len() - 1];
        for entry in split_top_level(inner, ',') {
            let e = entry.trim().trim_end_matches(';').trim();
            if !e.is_empty()
                && let Some((fname, fty)) = split_top_level_colon(e)
            {
                let full_sym = format!("{global_name}.{}", fname.trim());
                symbols.push(symbol_from_type_annotation(
                    &full_sym,
                    fty.trim(),
                    doc,
                    scope,
                    revision,
                ));
            }
        }
    } else {
        symbols.push(symbol_from_type_annotation(
            global_name,
            &full_rhs,
            doc,
            scope,
            revision,
        ));
    }
    Ok(i + 1)
}
