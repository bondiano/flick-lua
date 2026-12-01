//! Release-mode IR optimization for `flick/lua` that wires Flick's shared
//! portable optimizer (`flick_backend_support::opt`) with Lua target-valid
//! primitives, `@lang`-based list traversal/fusion lowering, and explicit
//! host-observable FFI barriers (#836, #837, #839).
//!
//! Eligible pure helpers are folded, devirtualized, specialized, inlined, and
//! partially evaluated via `flick_backend_support::opt` using Lua-audited
//! `ReviewedPrimitives` (strictly filtered by `kernel.txt` and
//! `LuaObservations`). Sensitive host boundaries (dynamic lookup, observable
//! `__index`/`__eq` metamethods, caller-sensitive `FrameScript` boundaries,
//! error/taint barriers, combat checks, and secret value flows) are declined
//! so Debug and Release remain observationally identical (except for
//! explicitly annotated `lookup stable` captured aliases).

use std::collections::{BTreeMap, BTreeSet};

use flick_backend::{BuildRequest, ModuleRole};
use flick_backend_support::Known;
use flick_backend_support::opt::{self, eval};
use flick_ir::{BinOp, Expr, ExprKind, IrType, ItemKind, Lang, Module, Pat, Program, Stmt};

use crate::emit::cache::{BuildCacheContext, CacheKey, CachedIrModule, OptimizationCache};
use crate::emit::cost::bridge;
use crate::opt::primitives::lua_primitives;
use crate::opt::{
    LuaOptPlan, OptimizationReport, collect_opaque_types, collect_sensitive_foreigns,
    collect_sensitive_values, expr_touches_sensitive, fusion,
};
use crate::profiles;
use crate::reach::{self, Reached};

/// Optimizes `program` in place for `Profile::Release` while preserving all
/// host-observable Lua FFI boundaries.
#[allow(dead_code)]
pub(crate) fn optimize(program: &mut Program, request: &BuildRequest) {
    let _ = optimize_with_report(program, request);
}

/// Optimizes `program` in place for `Profile::Release` and returns a
/// structured [`OptimizationReport`] (eval counters, worker/projection counts,
/// escape decisions, and estimated live-local pressure deltas).
pub(crate) fn optimize_with_report(
    program: &mut Program,
    request: &BuildRequest,
) -> OptimizationReport {
    let reached = reach::walk(program, request, &mut |_, _| {});
    let mut cache = OptimizationCache::default();
    optimize_with_cache(program, request, &reached, &mut cache).0
}

/// Optimizes `program` in place for `Profile::Release` through `#838`'s
/// deterministic [`OptimizationCache`], invalidating per-module entries on
/// host API snapshot, resolved dictionary/instance evidence, reached imported
/// body, or numeric policy changes. Returns `(report, cache_hits)`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn optimize_with_cache(
    program: &mut Program,
    request: &BuildRequest,
    reached: &Reached,
    cache: &mut OptimizationCache,
) -> (OptimizationReport, usize) {
    let (_, report, hits) = optimize_with_cache_plan(program, request, reached, Some(cache));
    (report, hits)
}

/// Same as [`optimize_with_cache`] and also returns the precomputed
/// [`LuaOptPlan`] so [`crate::emit`] does not run escape/worker analysis twice.
/// When `cache` is `None` (single-shot guest `generate`), skips throwaway
/// SHA-256 key hashing while running every optimization pass identically.
#[allow(clippy::too_many_lines)]
pub(crate) fn optimize_with_cache_plan(
    program: &mut Program,
    request: &BuildRequest,
    reached: &Reached,
    mut cache: Option<&mut OptimizationCache>,
) -> (LuaOptPlan, OptimizationReport, usize) {
    let known = Known::of(&program.lang);
    let builtin_mods: BTreeSet<&str> = request
        .modules
        .iter()
        .filter(|m| m.role == ModuleRole::Builtin)
        .map(|m| m.name.as_str())
        .collect();
    let sensitive_foreigns = collect_sensitive_foreigns(program);
    let opaque_types = collect_opaque_types(program, &builtin_mods);

    // Snapshot original modules for cross-module `generics`, `arity`, and
    // reviewed native primitive resolution.
    let snapshot: Vec<Module> = program.modules.clone();
    let snapshot_idx: BTreeMap<&str, usize> = snapshot
        .iter()
        .enumerate()
        .map(|(i, m)| (m.name.as_str(), i))
        .collect();
    let sensitive_values = collect_sensitive_values(&snapshot, &sensitive_foreigns);

    let builtin = |owner: &str| builtin_mods.contains(owner);

    let generics = |owner: &str, name: &str| {
        if sensitive_foreigns.contains(&(owner.to_owned(), name.to_owned()))
            || sensitive_values.contains(&(owner.to_owned(), name.to_owned()))
        {
            return None;
        }
        let module = &snapshot[*snapshot_idx.get(owner)?];
        opt::names_only(module, name, &|n| {
            module.exports.values.iter().any(|e| e.name == n)
        })
    };

    let arity = |owner: &str, name: &str| {
        let module = &snapshot[*snapshot_idx.get(owner)?];
        module
            .items
            .iter()
            .filter_map(opt::arity)
            .find_map(|(n, arity)| (n == name).then_some(arity))
    };

    let config = eval::EvalConfig::default();
    let primitives = lua_primitives(&snapshot, &builtin, &known);
    let dialect = profiles::dialect(&request.target.tags);
    let profile = profiles::find(&request.target.environment.platform);
    let keys = if cache.is_some() {
        module_opt_keys(program, &builtin_mods, reached, request, dialect, profile)
    } else {
        vec![None; program.modules.len()]
    };
    let mut total_counters = eval::EvalCounters::default();
    let mut projections_lowered = 0_usize;
    let mut cache_hits = 0_usize;

    for (module, key_opt) in program.modules.iter_mut().zip(keys) {
        if builtin_mods.contains(module.name.as_str()) {
            continue;
        }
        if let (Some(key), Some(c)) = (key_opt.as_ref(), cache.as_deref()) {
            if let Some(cached) = c.get_ir(key) {
                module.items.clone_from(&cached.items);
                merge_counters(&mut total_counters, cached.eval_counters);
                projections_lowered += cached.projections_lowered;
                cache_hits += 1;
                continue;
            }
            if !c.should_retry(key) {
                continue;
            }
        }
        let counters = optimize_module(
            module,
            request,
            &known,
            &builtin,
            &generics,
            &arity,
            &config,
            &primitives,
            &sensitive_foreigns,
            &sensitive_values,
            &opaque_types,
        );
        let lowered = fusion::lower_list_traversals(
            module,
            &known,
            &sensitive_foreigns,
            &sensitive_values,
            &opaque_types,
        );
        if let (Some(key), Some(c)) = (key_opt, cache.as_deref_mut()) {
            c.insert_ir(
                key,
                CachedIrModule {
                    items: module.items.clone(),
                    eval_counters: counters,
                    projections_lowered: lowered,
                },
            );
        }
        merge_counters(&mut total_counters, counters);
        projections_lowered += lowered;
    }

    let plan = bridge::analyze_for_target(program, &builtin_mods, dialect, profile);
    let mut report = plan.report.clone();
    report.eval_counters = total_counters;
    report.projections_lowered = projections_lowered;
    (plan, report, cache_hits)
}

fn module_opt_keys(
    program: &Program,
    builtin_mods: &BTreeSet<&str>,
    reached: &Reached,
    request: &BuildRequest,
    dialect: &'static profiles::Dialect,
    profile: Option<&'static profiles::HostProfile>,
) -> Vec<Option<CacheKey>> {
    let target_name = format!("lua/{}", request.target.environment.platform);
    let mut key_ctx =
        BuildCacheContext::new(program, reached, request, dialect, profile, &target_name);
    (0..program.modules.len())
        .map(|idx| {
            if builtin_mods.contains(program.modules[idx].name.as_str()) {
                None
            } else {
                let order: Vec<usize> = (0..program.modules[idx].items.len()).collect();
                Some(CacheKey::compute(
                    &key_ctx.inputs_for_module(program, idx, &order),
                ))
            }
        })
        .collect()
}

fn merge_counters(dst: &mut eval::EvalCounters, src: eval::EvalCounters) {
    dst.unknown_op += src.unknown_op;
    dst.unsafe_context += src.unsafe_context;
    dst.budget += src.budget;
    dst.growth += src.growth;
    dst.success += src.success;
    dst.dynamic_read += src.dynamic_read;
    dst.possible_trap += src.possible_trap;
    dst.unmaterializable += src.unmaterializable;
    dst.retries_skipped += src.retries_skipped;
}

#[allow(clippy::too_many_arguments)]
fn optimize_module(
    module: &mut Module,
    request: &BuildRequest,
    known: &Known<'_>,
    builtin: &dyn Fn(&str) -> bool,
    generics: opt::Generics<'_>,
    arity: opt::Arity<'_>,
    config: &eval::EvalConfig,
    primitives: &dyn eval::PrimitiveEval,
    sensitive_foreigns: &BTreeSet<(String, String)>,
    sensitive_values: &BTreeSet<(String, String)>,
    opaque_types: &BTreeSet<(String, String)>,
) -> eval::EvalCounters {
    let mod_name = module.name.clone();
    // Preserve items containing potentially dropped opaque `__eq` comparisons,
    // opaque `__index` field reads, or sensitive `lazy` cells that `dead` or
    // `lazy::hoist` could remove or move across host counters.
    let mut protected_bodies: BTreeMap<String, Expr> = BTreeMap::new();
    for item in &module.items {
        if let ItemKind::Value { name, body, .. } = &item.kind
            && (has_discarded_opaque_eq(body, opaque_types)
                || has_discarded_opaque_field(body, opaque_types)
                || has_sensitive_lazy(body, sensitive_foreigns, sensitive_values, known))
        {
            protected_bodies.insert(name.clone(), body.clone());
        }
    }

    let mut protected_refs = BTreeSet::new();
    for body in protected_bodies.values() {
        collect_local_globals(body, &mod_name, &mut protected_refs);
    }

    let exported_names: BTreeSet<String> = module
        .exports
        .values
        .iter()
        .map(|e| e.name.clone())
        .chain(module.exports.host.iter().map(|h| h.name.clone()))
        .chain(
            request
                .entries
                .iter()
                .filter(|e| e.symbol.module == mod_name)
                .map(|e| e.symbol.name.clone()),
        )
        .chain(
            request
                .test_roots
                .iter()
                .filter(|s| s.module == mod_name)
                .map(|s| s.name.clone()),
        )
        .chain(
            request
                .exports
                .iter()
                .filter(|e| e.symbol.module == mod_name)
                .map(|e| e.symbol.name.clone()),
        )
        .chain(
            module
                .initialization
                .prefixes
                .iter()
                .flat_map(|p| p.bindings.iter().cloned()),
        )
        .chain(
            sensitive_values
                .iter()
                .filter(|(m, _)| m == &mod_name)
                .map(|(_, n)| n.clone()),
        )
        .chain(protected_bodies.keys().cloned())
        .chain(protected_refs)
        .collect();

    let exported = |name: &str| exported_names.contains(name);

    fusion::stamp_list_combinator_sources(module, known);
    let counters = opt::optimize_with_eval(
        module, &exported, generics, arity, known, builtin, config, primitives,
    );

    if !protected_bodies.is_empty() {
        for item in &mut module.items {
            if let ItemKind::Value { name, body, .. } = &mut item.kind
                && let Some(original) = protected_bodies.remove(name)
            {
                *body = original;
            }
        }
    }
    counters
}

fn type_contains_opaque(ty: &IrType, opaque: &BTreeSet<(String, String)>, depth: usize) -> bool {
    if depth >= 32 {
        return false;
    }
    match ty {
        IrType::Named { module, name, args } => {
            opaque.contains(&(module.clone(), name.clone()))
                || args
                    .iter()
                    .any(|a| type_contains_opaque(a, opaque, depth + 1))
        }
        IrType::App { head, args } => {
            type_contains_opaque(head, opaque, depth + 1)
                || args
                    .iter()
                    .any(|a| type_contains_opaque(a, opaque, depth + 1))
        }
        IrType::Tuple(items) => items
            .iter()
            .any(|i| type_contains_opaque(i, opaque, depth + 1)),
        IrType::Record { fields, .. } => fields
            .iter()
            .any(|(_, v)| type_contains_opaque(v, opaque, depth + 1)),
        IrType::Forall { body, .. } | IrType::Exists { body, .. } => {
            type_contains_opaque(body, opaque, depth + 1)
        }
        IrType::Var(_) => true,
        IrType::Fun { .. } => false,
    }
}

fn is_opaque_eq_expr(e: &Expr, opaque: &BTreeSet<(String, String)>) -> bool {
    match &e.kind {
        ExprKind::Binary(BinOp::Eq | BinOp::NotEq | BinOp::Same | BinOp::NotSame, l, r) => {
            l.ty.as_deref()
                .is_some_and(|t| type_contains_opaque(t, opaque, 0))
                || r.ty
                    .as_deref()
                    .is_some_and(|t| type_contains_opaque(t, opaque, 0))
        }
        _ => false,
    }
}

fn has_discarded_opaque_eq(e: &Expr, opaque: &BTreeSet<(String, String)>) -> bool {
    if opaque.is_empty() {
        return false;
    }
    has_discarded_matching(e, &|v| contains_opaque_eq(v, opaque))
}

fn has_discarded_opaque_field(e: &Expr, opaque: &BTreeSet<(String, String)>) -> bool {
    if opaque.is_empty() {
        return false;
    }
    has_discarded_matching(e, &|v| contains_opaque_field(v, opaque))
}

fn has_discarded_matching(e: &Expr, pred: &dyn Fn(&Expr) -> bool) -> bool {
    if let ExprKind::Block(stmts, result) = &e.kind {
        for stmt in stmts {
            match stmt {
                Stmt::Let {
                    pat: Pat::Wild,
                    value,
                    ..
                }
                | Stmt::Expr(value)
                    if pred(value) =>
                {
                    return true;
                }
                Stmt::Let { value, .. }
                | Stmt::Var { value, .. }
                | Stmt::Assign(_, value)
                | Stmt::Expr(value)
                | Stmt::Fun { value, .. } => {
                    if has_discarded_matching(value, pred) {
                        return true;
                    }
                }
            }
        }
        return has_discarded_matching(result, pred);
    }
    if let ExprKind::Ignore(inner) = &e.kind
        && pred(inner)
    {
        return true;
    }
    let mut found = false;
    e.each_child(&mut |c| found |= has_discarded_matching(c, pred));
    found
}

fn contains_opaque_eq(e: &Expr, opaque: &BTreeSet<(String, String)>) -> bool {
    if is_opaque_eq_expr(e, opaque) {
        return true;
    }
    let mut found = false;
    e.each_child(&mut |c| found |= contains_opaque_eq(c, opaque));
    found
}

fn contains_opaque_field(e: &Expr, opaque: &BTreeSet<(String, String)>) -> bool {
    if let ExprKind::Field(base, _) = &e.kind
        && base
            .ty
            .as_deref()
            .is_some_and(|t| type_contains_opaque(t, opaque, 0))
    {
        return true;
    }
    let mut found = false;
    e.each_child(&mut |c| found |= contains_opaque_field(c, opaque));
    found
}

fn collect_local_globals(e: &Expr, mod_name: &str, out: &mut BTreeSet<String>) {
    if let ExprKind::Global { module, name, .. } = &e.kind
        && module == mod_name
    {
        out.insert(name.clone());
    }
    e.each_child(&mut |c| collect_local_globals(c, mod_name, out));
}

fn has_sensitive_lazy(
    e: &Expr,
    sensitive_foreigns: &BTreeSet<(String, String)>,
    sensitive_values: &BTreeSet<(String, String)>,
    known: &Known<'_>,
) -> bool {
    if let ExprKind::App { func, arg, .. } = &e.kind
        && let ExprKind::Global { module, name, .. } = &func.kind
        && known.is(Lang::LazyMake, module, name)
        && expr_touches_sensitive(arg, sensitive_foreigns, sensitive_values)
    {
        return true;
    }
    let mut found = false;
    e.each_child(&mut |c| {
        found |= has_sensitive_lazy(c, sensitive_foreigns, sensitive_values, known);
    });
    found
}
