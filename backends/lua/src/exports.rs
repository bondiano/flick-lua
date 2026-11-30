//! Validation for `@export "name"` host-named Lua function exports.
//!
//! Exports are exposed on `ns.exports.<name>` as host-callable uncurried Lua
//! functions adapted through `flick.lua-ffi@0.1.0`.

use std::collections::BTreeMap;

use flick_backend::{BuildRequest, Diagnostic, Span as WireSpan};
use flick_ir::{ItemKind, Module, Program, Stage};

use crate::emit::names::is_identifier;
use crate::emit::sync_analysis::SyncAnalysis;
use crate::refusal;

/// One validated host export ready for emission into `_flick/exports.lua`.
#[derive(Debug, Clone)]
pub(crate) struct ValidExport<'a> {
    pub export_name: &'a str,
    pub module: &'a str,
    pub symbol: &'a str,
    pub span: flick_ir::Span,
}

fn collect_entries<'a>(program: &'a Program, request: &'a BuildRequest) -> Vec<ValidExport<'a>> {
    let mut entries = Vec::new();
    if request.exports.is_empty() {
        for module in &program.modules {
            for host in &module.exports.host {
                entries.push(ValidExport {
                    export_name: host.export_name.as_str(),
                    module: module.name.as_str(),
                    symbol: host.name.as_str(),
                    span: host.span,
                });
            }
        }
    } else {
        for exp in &request.exports {
            entries.push(ValidExport {
                export_name: exp.name.as_str(),
                module: exp.symbol.module.as_str(),
                symbol: exp.symbol.name.as_str(),
                span: flick_ir::Span::new(
                    flick_ir::FileId::new(exp.span.file),
                    exp.span.start,
                    exp.span.end,
                ),
            });
        }
    }
    entries
}

/// Validates every `@export "name"` entry in `request.exports` (and falls back
/// to own `module.exports.host` when `request.exports` is empty in unit tests).
pub(crate) fn validate<'a>(
    program: &'a Program,
    request: &'a BuildRequest,
    sync: &SyncAnalysis,
) -> Result<Vec<ValidExport<'a>>, Vec<Diagnostic>> {
    let entries = collect_entries(program, request);
    let modules: BTreeMap<&str, &Module> = program
        .modules
        .iter()
        .map(|m| (m.name.as_str(), m))
        .collect();
    let mut seen: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    let mut diagnostics = Vec::new();

    for entry in &entries {
        validate_one(entry, &modules, sync, &mut seen, &mut diagnostics);
    }

    if diagnostics.is_empty() {
        Ok(entries)
    } else {
        Err(diagnostics)
    }
}

fn validate_one<'a>(
    entry: &ValidExport<'a>,
    modules: &BTreeMap<&'a str, &'a Module>,
    sync: &SyncAnalysis,
    seen: &mut BTreeMap<&'a str, (&'a str, &'a str)>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let wire = WireSpan {
        file: entry.span.file.index(),
        start: entry.span.start,
        end: entry.span.end,
    };
    if !is_identifier(entry.export_name) {
        diagnostics.push(refusal(
            format!(
                "invalid Lua export name `{}` in `@export` on `{}.{}`: must be a non-reserved Lua 5.1/LuaJIT identifier",
                entry.export_name, entry.module, entry.symbol
            ),
            Some(wire),
            vec![],
        ));
        return;
    }
    if let Some((prev_mod, prev_sym)) = seen.insert(entry.export_name, (entry.module, entry.symbol))
    {
        diagnostics.push(refusal(
            format!(
                "duplicate `@export \"{}\"` on `{}.{}`: host export names must be unique per package",
                entry.export_name, entry.module, entry.symbol
            ),
            Some(wire),
            vec![format!("already exported by `{prev_mod}.{prev_sym}`")],
        ));
        return;
    }
    let Some(module) = modules.get(entry.module) else {
        return;
    };
    let Some(item) = module.items.iter().find(|item| match &item.kind {
        ItemKind::Value { name, .. } => name == entry.symbol,
        ItemKind::Foreign(f) => f.name == entry.symbol,
        _ => false,
    }) else {
        return;
    };
    let (type_params, has_dicts, ty) = match &item.kind {
        ItemKind::Value {
            type_params,
            dicts,
            ty,
            ..
        } => (type_params.as_slice(), !dicts.is_empty(), ty.as_deref()),
        ItemKind::Foreign(f) => (f.type_params.as_slice(), f.dicts > 0, f.ty.as_deref()),
        _ => return,
    };
    if has_dicts {
        diagnostics.push(refusal(
            format!(
                "cannot `@export \"{}\"` on constrained function `{}.{}`: functions taking type-class dictionaries cannot be exported to a Lua host; export a concrete wrapper instead",
                entry.export_name, entry.module, entry.symbol
            ),
            Some(wire),
            vec![],
        ));
    } else if !type_params.is_empty() {
        diagnostics.push(refusal(
            format!(
                "cannot `@export \"{}\"` on generic function `{}.{}` (type parameters: {}): export a monomorphic wrapper instead",
                entry.export_name,
                entry.module,
                entry.symbol,
                type_params.join(", ")
            ),
            Some(wire),
            vec![],
        ));
    } else if let Some(ty) = ty
        && ty
            .fun_stages()
            .0
            .iter()
            .any(|(_, stage)| *stage == Stage::Runtime)
        && sync.item_behavior(entry.module, entry.symbol).may_suspend()
    {
        diagnostics.push(refusal(
            format!(
                "cannot `@export \"{}\"` on suspending function `{}.{}`: host exports must run synchronously to completion",
                entry.export_name, entry.module, entry.symbol
            ),
            Some(wire),
            vec![],
        ));
    }
}
