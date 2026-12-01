//! Static `LuaLS` (`---@meta`, `---@class`, `---@param`, `---@return`,
//! `---@alias`, `---@async`, `---@overload`) parser for `OpenResty`, Redis, and
//! Lua library header stubs.

use std::collections::BTreeMap;

use flick_backend::sha256;

use super::guard::reject_executable_luals;
use super::luals_sig::{
    PendingBlock, build_luals_symbol, extract_luals_type_prefix, split_first_word,
    split_luals_return_line,
};
use super::surface::{
    DialectReq, FfiError, InputKind, LuaSurface, LuaSymbol, NominalType, RetentionPolicy,
    pascal_case,
};
use super::type_expr::{TypeScope, split_top_level};

/// Parses a static `LuaLS` `.d.lua` / `.lua` stub file into a [`LuaSurface`].
pub(crate) fn parse_luals(
    path: &str,
    text: &str,
    name_override: Option<&str>,
    flavor_override: Option<&str>,
) -> Result<LuaSurface, FfiError> {
    reject_executable_luals(path, text)?;

    let (meta_mod, version, revision, explicit_flavor, explicit_dialect) = scan_file_meta(text);
    let pkg = name_override
        .map(str::to_owned)
        .or_else(|| meta_mod.clone())
        .unwrap_or_else(|| default_pkg_from_path(path));

    let returned_local = scan_returned_local(text);
    let mut scope = TypeScope::default();
    let table_classes = collect_classes_and_aliases(text, &mut scope);

    let symbols = parse_stub_functions(
        path,
        text,
        &pkg,
        meta_mod.as_deref(),
        returned_local.as_deref(),
        &table_classes,
        &scope,
        revision.as_deref(),
    )?;

    let flavor = flavor_override.map(str::to_owned).or(explicit_flavor);
    let is_openresty = flavor.as_deref() == Some("openresty")
        || pkg == "ngx"
        || pkg == "openresty"
        || pkg.starts_with("ngx.")
        || pkg.starts_with("resty.");

    let dialect = explicit_dialect.unwrap_or(if is_openresty {
        DialectReq::LuaJit
    } else {
        DialectReq::Any
    });

    let (when_condition, host_tags) = if is_openresty {
        let tag = flavor.as_deref().unwrap_or("openresty");
        (
            format!("lua && luajit && {tag}"),
            vec![tag.to_owned(), "nginx".into(), "custom-host".into()],
        )
    } else if let Some(flv) = flavor.as_deref() {
        (
            format!("lua && {flv}"),
            vec![flv.to_owned(), "custom-host".into()],
        )
    } else {
        ("lua".to_owned(), vec!["custom-host".into()])
    };

    Ok(LuaSurface {
        kind: InputKind::LuaLs,
        source_path: path.to_owned(),
        source_sha256: sha256(text.as_bytes()),
        package: pkg,
        flavor,
        version,
        build: None,
        input_revision: revision,
        dialect,
        when_condition,
        host_tags,
        types: scope.handles,
        enums: scope.enums,
        symbols,
    })
}

type FileMeta = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<DialectReq>,
);

fn scan_file_meta(text: &str) -> FileMeta {
    let mut meta_mod = None;
    let mut version = None;
    let mut revision = None;
    let mut flavor = None;
    let mut dialect = None;

    for line in text.lines() {
        let t = line.trim();
        let Some(after_dashes) = t.strip_prefix("---") else {
            continue;
        };
        let body = after_dashes.trim();
        if let Some(rest) = body.strip_prefix("@meta") {
            let m = rest.trim();
            if !m.is_empty() && m != "_" {
                meta_mod = Some(m.to_owned());
            }
        } else if let Some(rest) = body.strip_prefix("@version ") {
            let v = rest.trim();
            if v.eq_ignore_ascii_case("jit") || v.eq_ignore_ascii_case("luajit") {
                dialect = Some(DialectReq::LuaJit);
            } else if v == "5.1" {
                dialect = Some(DialectReq::Lua51);
            } else {
                version = Some(v.to_owned());
            }
        } else if let Some(rest) = body.strip_prefix("@package-version ") {
            version = Some(rest.trim().to_owned());
        } else if let Some(rest) = body.strip_prefix("@revision ") {
            revision = Some(rest.trim().to_owned());
        } else if let Some(rest) = body.strip_prefix("@flavor ") {
            flavor = Some(rest.trim().to_owned());
        }
    }
    (meta_mod, version, revision, flavor, dialect)
}

fn scan_returned_local(text: &str) -> Option<String> {
    for line in text.lines().rev() {
        let t = line.trim().trim_end_matches(';').trim();
        if t.is_empty() || t.starts_with("--") {
            continue;
        }
        if let Some(rest) = t.strip_prefix("return")
            && rest.starts_with(char::is_whitespace)
        {
            return Some(rest.trim().to_owned());
        }
        break;
    }
    None
}

fn collect_classes_and_aliases(text: &str, scope: &mut TypeScope) -> BTreeMap<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut table_classes = BTreeMap::new();
    let mut pending_class: Option<String> = None;
    let mut i = 0;

    while i < lines.len() {
        let t = lines[i].trim();
        if let Some(after) = t.strip_prefix("---") {
            let body = after.trim();
            if let Some(rest) = body.strip_prefix("@class ") {
                let raw_name = rest.split([':', ' ', '\t']).next().unwrap_or("").trim();
                if !raw_name.is_empty() && !raw_name.ends_with("_lib") {
                    let hname = pascal_case(raw_name, "Lua");
                    scope.handles.insert(
                        raw_name.to_owned(),
                        NominalType {
                            name: hname.clone(),
                            region_scoped: false,
                            secret: false,
                            doc: None,
                        },
                    );
                    scope.handles.entry(hname.clone()).or_insert(NominalType {
                        name: hname.clone(),
                        region_scoped: false,
                        secret: false,
                        doc: None,
                    });
                    pending_class = Some(hname);
                }
            } else if let Some(rest) = body.strip_prefix("@alias ") {
                let mut parts = rest.splitn(2, char::is_whitespace);
                let alias_name = parts.next().unwrap_or("").trim();
                let mut rhs = parts.next().unwrap_or("").trim().to_owned();
                while i + 1 < lines.len() {
                    let next = lines[i + 1].trim();
                    if let Some(variant) = next.strip_prefix("---|") {
                        i += 1;
                        let v_clean = variant.split('#').next().unwrap_or(variant).trim();
                        if !rhs.is_empty() {
                            rhs.push_str(" | ");
                        }
                        rhs.push_str(v_clean);
                    } else {
                        break;
                    }
                }
                if !alias_name.is_empty() && !rhs.is_empty() {
                    scope.register_alias(alias_name, &rhs);
                }
            }
            i += 1;
            continue;
        }
        if t.is_empty() {
            pending_class = None;
            i += 1;
            continue;
        }
        if let Some(cls) = pending_class.take()
            && let Some((lhs, _)) = t.strip_prefix("local ").unwrap_or(t).split_once('=')
        {
            table_classes.insert(lhs.trim().to_owned(), cls);
        }
        i += 1;
    }
    table_classes
}

#[allow(clippy::too_many_arguments)]
fn parse_stub_functions(
    path: &str,
    text: &str,
    pkg: &str,
    meta_mod: Option<&str>,
    returned_local: Option<&str>,
    table_classes: &BTreeMap<String, String>,
    scope: &TypeScope,
    revision: Option<&str>,
) -> Result<Vec<LuaSymbol>, FfiError> {
    let lines: Vec<&str> = text.lines().collect();
    let mut symbols = Vec::new();
    let mut pending = PendingBlock::default();
    let mut i = 0;

    while i < lines.len() {
        let t = lines[i].trim();
        if t.is_empty() {
            pending = PendingBlock::default();
            i += 1;
            continue;
        }
        if let Some(after) = t.strip_prefix("---") {
            absorb_luals_tag(after.trim(), &mut pending)?;
            i += 1;
            continue;
        }
        if t.starts_with("--") {
            i += 1;
            continue;
        }

        let no_local = t.strip_prefix("local ").map_or(t, str::trim_start);
        if let Some(fn_rest) = no_local.strip_prefix("function ") {
            let mut stmt = fn_rest.to_owned();
            while !stmt.contains(')') && i + 1 < lines.len() {
                i += 1;
                let next_code = lines[i].split("--").next().unwrap_or(lines[i]).trim();
                stmt.push(' ');
                stmt.push_str(next_code);
            }
            let sym = build_luals_symbol(
                path,
                &stmt,
                pkg,
                meta_mod,
                returned_local,
                table_classes,
                &pending,
                scope,
                revision,
            )?;
            symbols.push(sym);
            pending = PendingBlock::default();
            i += 1;
            continue;
        }

        pending = PendingBlock::default();
        i += 1;
    }
    Ok(symbols)
}

fn absorb_luals_tag(body: &str, pending: &mut PendingBlock) -> Result<(), FfiError> {
    let Some(tag_line) = body.strip_prefix('@') else {
        if !body.is_empty() && !body.starts_with('|') {
            pending.doc_lines.push(body.to_owned());
        }
        return Ok(());
    };
    let (tag, rest) = match tag_line.find(char::is_whitespace) {
        Some(idx) => (&tag_line[..idx], tag_line[idx..].trim()),
        None => (tag_line, ""),
    };
    match tag {
        "async" | "yields" => pending.is_async = true,
        "pure" => pending.pure_call = true,
        "generic" => {
            for part in split_top_level(rest, ',') {
                let g = part.split(':').next().unwrap_or(part).trim();
                if !g.is_empty() {
                    pending.generics.push(g.to_owned());
                }
            }
        }
        "param" => {
            if let Some((pname_raw, pty_rest)) = split_first_word(rest) {
                let opt = pname_raw.ends_with('?');
                let pname = pname_raw.trim_end_matches('?').to_owned();
                let ty_str = extract_luals_type_prefix(pty_rest);
                pending.params.push((pname, opt, ty_str));
            }
        }
        "return" => {
            for part in split_luals_return_line(rest) {
                pending.returns.push(part);
            }
        }
        "returns" => {
            if let Some((conv, _)) = split_first_word(rest) {
                pending.returns_conv = Some(conv.to_owned());
            } else if !rest.is_empty() {
                pending.returns_conv = Some(rest.to_owned());
            }
        }
        "retention" => {
            let val = split_first_word(rest).map_or(rest, |(w, _)| w);
            if !val.is_empty() {
                pending.retention = Some(RetentionPolicy::parse(val).map_err(FfiError::new)?);
            }
        }
        "overload" => {
            if !rest.is_empty() {
                pending.overloads.push(rest.to_owned());
            }
        }
        "class" => {
            let cname = rest.split([':', ' ']).next().unwrap_or("").trim();
            if !cname.is_empty() {
                pending.class_bind = Some(pascal_case(cname, "Lua"));
            }
        }
        _ => {}
    }
    Ok(())
}

fn default_pkg_from_path(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    base.strip_suffix(".d.lua")
        .or_else(|| base.strip_suffix(".lua"))
        .unwrap_or(base)
        .to_owned()
}
