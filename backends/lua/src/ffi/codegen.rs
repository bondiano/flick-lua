//! Flick FFI module assembly (`Generated.fl`), `[host]` manifest rendering
//! (`flick.toml`), `ffi-lock.json` generation, and import coverage reporting.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::codegen_lower::{BlockedReason, ConvertedItem, lower_symbol};
use super::codegen_types::admit_inline_enums;
use super::surface::{
    BindingStatus, BlockKind, DialectReq, EnumDef, EnumLiteral, FfiError, FfiLockfile, LockEntry,
    LuaPolicy, LuaSurface, LuaSymbol, NominalType, quote_flick,
};

/// First-line marker written to every `Generated.fl` produced by `lua:ffi import`.
pub(crate) const HEADER_PREFIX: &str = "// flick lua:ffi import ";

/// Options controlling `codegen::generate`.
#[derive(Debug, Clone)]
pub(crate) struct GenerateOptions<'a> {
    pub module_name: &'a str,
    pub generated_path: &'a str,
    pub select: Option<&'a [String]>,
    pub host_package: Option<&'a str>,
    pub policy_sha256: Option<String>,
}

/// Complete output of `codegen::generate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GeneratedOutput {
    pub fl_text: String,
    pub host_manifest: Option<String>,
    pub lockfile: FfiLockfile,
    pub missing: Vec<String>,
    pub policy_errors: Vec<FfiError>,
}

impl GeneratedOutput {
    /// Formats the human-readable CLI coverage summary written to stdout.
    pub(crate) fn report(&self, surface: &LuaSurface) -> String {
        let mut out = format!(
            "{} ({}, kind: {})\n",
            surface.provenance_id(),
            surface.source_path,
            surface.kind
        );
        for entry in &self.lockfile.entries {
            let tag = match (entry.status, entry.block_kind) {
                (BindingStatus::Verified, _) => "verified",
                (BindingStatus::Imported, _) => "imported",
                (BindingStatus::Blocked, Some(BlockKind::NeedsPolicy)) => "blocked (policy)",
                (BindingStatus::Blocked, _) => "blocked",
            };
            let _ = writeln!(out, "  {tag:<17} {} — {}", entry.flick_name, entry.detail);
        }
        for miss in &self.missing {
            let _ = writeln!(out, "  {:<17} {miss} — not declared in source", "missing");
        }
        let count = |st: BindingStatus| {
            self.lockfile
                .entries
                .iter()
                .filter(|e| e.status == st)
                .count()
        };
        let _ = writeln!(
            out,
            "{} verified, {} imported, {} blocked",
            count(BindingStatus::Verified),
            count(BindingStatus::Imported),
            count(BindingStatus::Blocked)
        );
        out
    }
}

#[derive(Default)]
struct LowerAccum {
    taken_names: BTreeSet<String>,
    used_handles: BTreeSet<String>,
    used_enums: BTreeMap<String, EnumDef>,
    uses_lua_value: bool,
    uses_events: bool,
    item_blocks: Vec<String>,
    lock_entries: Vec<LockEntry>,
    policy_errors: Vec<FfiError>,
}

/// Generates `Generated.fl`, optional `[host]` `flick.toml`, and `ffi-lock.json`.
pub(crate) fn generate(
    surface: &LuaSurface,
    policy: &LuaPolicy,
    opts: &GenerateOptions<'_>,
) -> GeneratedOutput {
    let chosen: Vec<&LuaSymbol> = surface
        .symbols
        .iter()
        .filter(|sym| {
            opts.select
                .is_none_or(|sel| sel.iter().any(|q| q == &sym.symbol || q == &sym.flick_name))
        })
        .collect();

    let missing: Vec<String> = opts
        .select
        .unwrap_or(&[])
        .iter()
        .filter(|q| {
            !surface
                .symbols
                .iter()
                .any(|s| &s.symbol == *q || &s.flick_name == *q)
        })
        .cloned()
        .collect();

    let when_cond = policy
        .when
        .clone()
        .unwrap_or_else(|| host_when_condition(surface, opts.host_package));

    let is_verified = surface.kind.is_reviewed_source() || policy.reviewed;
    let prov_prefix = provenance_for_surface(surface, opts.host_package);
    let mut acc = LowerAccum::default();

    for sym in chosen {
        let exp_policy = policy.for_symbol(sym);
        let outcomes = lower_symbol(
            sym,
            exp_policy,
            policy,
            surface,
            &prov_prefix,
            is_verified,
            opts.host_package.is_some(),
        );
        for (candidate_name, result) in outcomes {
            record_symbol_outcome(
                sym,
                &candidate_name,
                result,
                surface,
                policy,
                &prov_prefix,
                is_verified,
                &mut acc,
            );
        }
    }

    let fl_text = assemble_fl_module(
        surface,
        opts,
        &when_cond,
        &acc.used_handles,
        &acc.used_enums,
        acc.uses_lua_value,
        acc.uses_events,
        &acc.item_blocks,
    );

    let host_manifest = opts
        .host_package
        .map(|host| render_host_manifest(surface, host, &when_cond));

    let lockfile = FfiLockfile {
        schema_version: 1,
        kind: surface.kind,
        source_path: surface.source_path.clone(),
        source_sha256: surface.source_sha256.clone(),
        policy_sha256: opts.policy_sha256.clone(),
        package: surface.package.clone(),
        module: opts.module_name.to_owned(),
        generated_path: opts.generated_path.to_owned(),
        host_package: opts.host_package.map(str::to_owned),
        provenance: prov_prefix,
        flavor: surface.flavor.clone(),
        version: surface.version.clone(),
        build: surface.build.clone(),
        input_revision: surface.input_revision.clone(),
        when_condition: when_cond,
        select: opts.select.map(<[String]>::to_vec),
        entries: acc.lock_entries,
    };

    GeneratedOutput {
        fl_text,
        host_manifest,
        lockfile,
        missing,
        policy_errors: acc.policy_errors,
    }
}

#[allow(clippy::too_many_arguments)]
fn record_symbol_outcome(
    sym: &LuaSymbol,
    candidate_name: &str,
    result: Result<ConvertedItem, BlockedReason>,
    surface: &LuaSurface,
    policy: &LuaPolicy,
    prov_prefix: &str,
    is_verified: bool,
    acc: &mut LowerAccum,
) {
    let result = if acc.taken_names.insert(candidate_name.to_owned()) {
        result
    } else {
        Err(BlockedReason::unsupported(format!(
            "Flick identifier `{candidate_name}` collides with an earlier binding"
        )))
    };
    let full_prov = format!("{prov_prefix} {}", sym.fingerprint);
    match result {
        Ok(conv) => {
            if let Err(enum_err) = admit_inline_enums(
                &conv.inline_enums,
                &surface.enums,
                &policy.enums,
                &mut acc.used_enums,
            ) {
                emit_blocked_item(
                    sym,
                    candidate_name,
                    &full_prov,
                    &enum_err,
                    policy.require_observations,
                    &mut acc.item_blocks,
                    &mut acc.lock_entries,
                    &mut acc.policy_errors,
                );
                return;
            }
            for h in &conv.handles {
                if let Some(en) = surface.enums.get(h) {
                    acc.used_enums.insert(h.clone(), en.clone());
                } else {
                    acc.used_handles.insert(h.clone());
                }
            }
            acc.uses_lua_value |= conv.uses_lua_value;
            acc.uses_events |= conv.uses_event_conn;
            let status = if is_verified {
                BindingStatus::Verified
            } else {
                BindingStatus::Imported
            };
            acc.item_blocks.push(conv.code);
            acc.lock_entries.push(LockEntry {
                symbol: sym.symbol.clone(),
                flick_name: conv.flick_name,
                status,
                block_kind: None,
                fingerprint: sym.fingerprint.clone(),
                detail: conv.signature_summary,
            });
        }
        Err(blocked) => {
            emit_blocked_item(
                sym,
                candidate_name,
                &full_prov,
                &blocked,
                policy.require_observations,
                &mut acc.item_blocks,
                &mut acc.lock_entries,
                &mut acc.policy_errors,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_blocked_item(
    sym: &LuaSymbol,
    flick_name: &str,
    full_prov: &str,
    blocked: &BlockedReason,
    require_observations: bool,
    item_blocks: &mut Vec<String>,
    lock_entries: &mut Vec<LockEntry>,
    policy_errors: &mut Vec<FfiError>,
) {
    let prefix = match blocked.kind {
        BlockKind::NeedsPolicy => "needs policy",
        BlockKind::Unsupported => "unsupported",
    };
    let msg = format!("{prefix}: {}", blocked.reason);
    if require_observations && blocked.kind == BlockKind::NeedsPolicy {
        policy_errors.push(FfiError::new(format!(
            "missing required observation metadata for `{}` (`{flick_name}`): {}",
            sym.symbol, blocked.reason
        )));
    }
    item_blocks.push(format!(
        "/// {full_prov}\nforeign blocked {flick_name} {}\n",
        quote_flick(&msg)
    ));
    lock_entries.push(LockEntry {
        symbol: sym.symbol.clone(),
        flick_name: flick_name.to_owned(),
        status: BindingStatus::Blocked,
        block_kind: Some(blocked.kind),
        fingerprint: sym.fingerprint.clone(),
        detail: blocked.reason.clone(),
    });
}

fn provenance_for_surface(surface: &LuaSurface, host_package: Option<&str>) -> String {
    if let Some(host) = host_package {
        let ver = surface
            .build
            .as_deref()
            .or(surface.version.as_deref())
            .unwrap_or("0.1.0");
        return format!("{host}@{ver}");
    }
    surface.provenance_id()
}

fn host_when_condition(surface: &LuaSurface, host_package: Option<&str>) -> String {
    let Some(host) = host_package else {
        return surface.when_condition.clone();
    };
    match surface.dialect {
        DialectReq::LuaJit => format!("lua && luajit && {host}"),
        DialectReq::Lua51 | DialectReq::Any => format!("lua && {host}"),
    }
}

fn render_host_manifest(surface: &LuaSurface, host: &str, when_cond: &str) -> String {
    let pkg_name = if host.starts_with("host-") {
        host.to_owned()
    } else {
        format!("host-{host}")
    };
    let host_name = host.strip_prefix("host-").unwrap_or(host);
    let ver = surface.version.as_deref().unwrap_or("0.1.0");
    let clean_ver =
        if ver.chars().next().is_some_and(|c| c.is_ascii_digit()) && ver.split('.').count() == 3 {
            ver
        } else {
            "0.1.0"
        };

    let mut tags: Vec<String> = Vec::new();
    tags.push(host_name.to_owned());
    for t in &surface.host_tags {
        if !tags.contains(t) {
            tags.push(t.clone());
        }
    }
    let is_builtin_host = matches!(host_name, "love" | "wow-retail" | "wow-forever");
    if !is_builtin_host && !tags.iter().any(|t| t == "custom-host") {
        tags.push("custom-host".into());
    }
    let quoted_tags: Vec<String> = tags.iter().map(|t| quote_flick(t)).collect();

    let mut out = format!(
        "schema-version = 1\n\n\
         [package]\n\
         name = {}\n\
         version = {}\n\
         flick = \">=0.2, <0.3\"\n\
         when = {}\n\n\
         [package.abi]\n\
         \"flick.lua-ffi\" = \"^0.1.0\"\n\n\
         [project]\n\
         kind = \"lib\"\n\n\
         [host]\n\
         name = {}\n\
         backend = \"flick/lua\"\n",
        quote_flick(&pkg_name),
        quote_flick(clean_ver),
        quote_flick(when_cond),
        quote_flick(host_name),
    );
    if let Some(req) = surface.dialect.requires_expr() {
        let _ = writeln!(out, "requires = {}", quote_flick(req));
    }
    let _ = writeln!(out, "tags = [{}]", quoted_tags.join(", "));
    out
}

#[allow(clippy::too_many_arguments)]
fn assemble_fl_module(
    surface: &LuaSurface,
    opts: &GenerateOptions<'_>,
    when_cond: &str,
    used_handles: &BTreeSet<String>,
    used_enums: &BTreeMap<String, EnumDef>,
    uses_lua_value: bool,
    uses_events: bool,
    item_blocks: &[String],
) -> String {
    let mut header = format!(
        "{HEADER_PREFIX}{} --kind {}",
        surface.source_path, surface.kind
    );
    if let Some(flv) = &surface.flavor {
        let _ = write!(header, " --flavor {flv}");
    }
    if let Some(host) = opts.host_package {
        let _ = write!(header, " --host-package {host}");
    }
    if let Some(sel) = opts.select {
        let _ = write!(header, " --select {}", sel.join(","));
    }

    let mut out = format!(
        "{header}\n\
         // Generated from {} ({}): do not edit.\n",
        surface.source_path,
        surface.provenance_id()
    );
    if !when_cond.is_empty() {
        let _ = writeln!(out, "@when {}", quote_flick(when_cond));
    }
    let _ = writeln!(out, "module {} exposing (..)", opts.module_name);

    if uses_events {
        out.push_str("\nimport Scope\n");
    }

    if uses_lua_value && !used_handles.contains("LuaValue") {
        out.push_str("\n/// Opaque dynamic Lua host value.\ntype LuaValue\n");
    }

    if uses_events {
        out.push_str(
            "\n/// Opaque host event listener connection handle.\n\
             type EventConnection\n",
        );
    }

    for hname in used_handles {
        if hname == "EventConnection" && uses_events {
            continue;
        }
        let meta = surface.types.get(hname).cloned().unwrap_or(NominalType {
            name: hname.clone(),
            region_scoped: false,
            secret: false,
            doc: None,
        });
        let doc = meta
            .doc
            .unwrap_or_else(|| format!("Opaque `{hname}` Lua host handle."));
        let _ = writeln!(out, "\n/// {doc}");
        if meta.secret {
            out.push_str("@lua \"secret\"\n");
        }
        if meta.region_scoped {
            let _ = writeln!(out, "type {hname} (s : Region)");
        } else {
            let _ = writeln!(out, "type {hname}");
        }
    }

    for en in used_enums.values() {
        let _ = write!(
            out,
            "\n/// Literal enum `{}`.\nuntagged type {} =",
            en.name, en.name
        );
        for (idx, (ctor, lit)) in en.variants.iter().enumerate() {
            let bar = if idx == 0 { "" } else { " |" };
            match lit {
                EnumLiteral::Str(s) => {
                    let _ = write!(out, "{bar} {ctor} = {}", quote_flick(s));
                }
                EnumLiteral::Int(n) => {
                    let _ = write!(out, "{bar} {ctor} = {n}");
                }
            }
        }
        out.push('\n');
    }

    if uses_events {
        out.push_str(
            "\n_disconnect_event : EventConnection ->{} Unit\n\
             foreign _disconnect_event from inline \"function(conn) if type(conn) == 'table' or type(conn) == 'userdata' then if conn.Disconnect then conn:Disconnect() elseif conn.disconnect then conn:disconnect() elseif conn.Cancel then conn:Cancel() end elseif type(conn) == 'function' then conn() end end\"\n  arity 1\n",
        );
    }

    for block in item_blocks {
        out.push('\n');
        out.push_str(block);
    }

    out
}
