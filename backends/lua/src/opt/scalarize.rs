//! Escape-bounded scalarization and multi-return worker planning for
//! `flick/lua` (#837).
//!
//! All transformations are gated by [`EscapeContext`] and [`CostBudget`]: any
//! value crossing a generic, foreign, secret, opaque, GADT, retained-callback,
//! reentrant, persistence, or local-pressure boundary stays in canonical Lua
//! ABI representation and is recorded in [`OptimizationReport`].

use std::collections::{BTreeMap, BTreeSet};

use flick_ir::{Constructor, Expr, ExprKind, ItemKind, Pat, Program, Span, Stmt};

use super::escape::{EscapeContext, allocation_kind, option_constructors};
use super::hoist::analyze_loop_closures;
use super::report::{
    AllocationKind, CostBudget, EscapeDecision, EscapeReason, EscapeStatus, OptimizationReport,
};
use super::shapes::{all_var_assigns_match, infer_return_shape, infer_value_shape};
use super::workers::pure_prefix;

/// Scalarized multi-slot layout replacing a private non-escaping Lua table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScalarizeShape {
    /// Fixed sorted field labels `l_1 .. l_k` -> `k` plain Lua locals.
    Record(Vec<String>),
    /// Fixed tuple arity `k >= 2` -> `k` plain Lua locals.
    Tuple(usize),
    /// `@lang some`/`@lang none` `Option` -> `(is_some: bool, payload)` where
    /// `None` uses `(false, false)` (never trailing `nil`) and `Some None`
    /// uses `(true, canonical_none)` so nested discriminants stay exact.
    Option {
        some: Constructor,
        none: Constructor,
    },
    /// Single-constructor non-GADT tagged ADT -> `c.arity` plain Lua locals.
    SingleCtor(Constructor),
}

impl ScalarizeShape {
    /// Number of plain Lua scalar locals / return slots this shape occupies.
    pub fn slot_count(&self) -> usize {
        match self {
            Self::Record(labels) => labels.len(),
            Self::Tuple(k) => *k,
            Self::Option { .. } => 2,
            Self::SingleCtor(c) => c.arity,
        }
    }

    /// Net live-local delta compared to holding one canonical table local.
    pub fn local_delta(&self) -> i32 {
        i32::try_from(self.slot_count()).unwrap_or(0) - 1
    }
}

/// Multi-return worker metadata for a private/eligible function returning a
/// fixed non-escaping shape as multiple Lua return values (`return a, b`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiReturnSpec {
    /// Module-table field name (`<name>__mr`).
    pub mr_field: String,
    /// Uncurried parameter arity (`>= 1`).
    pub arity: usize,
    /// Return shape emitted as `shape.slot_count()` Lua return values.
    pub shape: ScalarizeShape,
}

/// Comparable key for a source `Span` (`(file_index, start, end)`).
pub type SpanKey = (u32, u32, u32);

/// Converts a `Span` into a [`SpanKey`].
pub(crate) fn span_key(span: Span) -> SpanKey {
    (span.file.index(), span.start, span.end)
}

/// Full scalarization & hoisting plan consumed by Lua lowering.
#[derive(Debug, Clone, Default)]
pub struct ScalarizePlan {
    /// `(module, item_name) -> MultiReturnSpec`
    pub multi_returns: BTreeMap<(String, String), MultiReturnSpec>,
    /// `(module, item_name, local_name) -> ScalarizeShape`
    pub locals: BTreeMap<(String, String, String), ScalarizeShape>,
    /// Loop-invariant pure closures approved for hoisting out of loops,
    /// keyed by `(module, item_name, span_key)`.
    pub hoisted_closures: BTreeSet<(String, String, SpanKey)>,
}

/// Stable Lua-safe field name for a multi-return worker.
pub(crate) fn mr_field_name(name: &str) -> String {
    format!("{name}__mr")
}

/// Builds the complete [`ScalarizePlan`] with optional per-item live-local
/// pressure caps supplied by the `#838` Lua cost model.
pub(crate) fn analyze_scalarization_with_caps(
    program: &Program,
    ctx: &EscapeContext<'_>,
    builtin: &BTreeSet<&str>,
    budget: CostBudget,
    item_caps: &BTreeMap<(String, String), i32>,
    report: &mut OptimizationReport,
) -> ScalarizePlan {
    let opt_ctors = option_constructors(program, &ctx.known);
    let mut plan = ScalarizePlan::default();

    discover_multi_returns(
        program,
        ctx,
        builtin,
        opt_ctors.as_ref(),
        budget,
        &mut plan,
        report,
    );

    for module in &program.modules {
        if builtin.contains(module.name.as_str()) {
            continue;
        }
        for item in &module.items {
            let ItemKind::Value { name, body, .. } = &item.kind else {
                continue;
            };
            let is_host_export = ctx
                .host_exports
                .contains(&(module.name.clone(), name.clone()));
            let mut item_budget = budget;
            if let Some(&cap) = item_caps.get(&(module.name.clone(), name.clone())) {
                let bounded = cap.max(0);
                item_budget.max_live_local_delta_per_fn =
                    item_budget.max_live_local_delta_per_fn.min(bounded);
                if item_budget.max_live_local_delta_per_fn == 0 {
                    item_budget.allow_closure_hoist = false;
                }
            }
            let mut fn_delta = 0_i32;
            analyze_expr_locals(
                &module.name,
                name,
                body,
                is_host_export,
                ctx,
                opt_ctors.as_ref(),
                item_budget,
                &mut fn_delta,
                &mut plan,
                report,
            );
            analyze_loop_closures(
                &module.name,
                name,
                body,
                ctx,
                item_budget,
                &mut fn_delta,
                &mut plan,
                report,
            );
        }
    }

    // Keep only multi-return workers actually consumed by at least one
    // scalarized call site (so exported/root functions do not emit dead `__mr`).
    let mut used_mr = BTreeSet::new();
    for module in &program.modules {
        if builtin.contains(module.name.as_str()) {
            continue;
        }
        for item in &module.items {
            if let ItemKind::Value { name, body, .. } = &item.kind {
                collect_used_mr(&module.name, name, body, &plan.locals, &mut used_mr);
            }
        }
    }
    plan.multi_returns.retain(|k, _| used_mr.contains(k));

    report.multi_return_workers = plan.multi_returns.len();
    report.closures_hoisted = plan.hoisted_closures.len();
    plan
}

fn collect_used_mr(
    module: &str,
    item: &str,
    e: &Expr,
    locals: &BTreeMap<(String, String, String), ScalarizeShape>,
    out: &mut BTreeSet<(String, String)>,
) {
    if let ExprKind::Block(stmts, res) = &e.kind {
        for s in stmts {
            match s {
                Stmt::Let {
                    pat: Pat::Bind(n),
                    value,
                    ..
                }
                | Stmt::Var { name: n, value, .. }
                | Stmt::Assign(n, value)
                    if locals.contains_key(&(module.to_owned(), item.to_owned(), n.clone())) =>
                {
                    collect_mr_callees(value, out);
                }
                _ => {}
            }
            match s {
                Stmt::Let { value, .. }
                | Stmt::Var { value, .. }
                | Stmt::Assign(_, value)
                | Stmt::Expr(value)
                | Stmt::Fun { value, .. } => collect_used_mr(module, item, value, locals, out),
            }
        }
        collect_used_mr(module, item, res, locals, out);
        return;
    }
    e.each_child(&mut |c| collect_used_mr(module, item, c, locals, out));
}

fn collect_mr_callees(e: &Expr, out: &mut BTreeSet<(String, String)>) {
    match &e.kind {
        ExprKind::Block(_, res) => collect_mr_callees(res, out),
        ExprKind::If(_, t, f) => {
            collect_mr_callees(t, out);
            collect_mr_callees(f, out);
        }
        ExprKind::Match(_, arms) => {
            for arm in arms {
                collect_mr_callees(&arm.body, out);
            }
        }
        ExprKind::App { .. } => {
            let (head, _) = e.pure_spine();
            if let ExprKind::Global { module, name, .. } = &head.kind {
                out.insert((module.clone(), name.clone()));
            }
        }
        _ => {}
    }
}

fn discover_multi_returns(
    program: &Program,
    ctx: &EscapeContext<'_>,
    builtin: &BTreeSet<&str>,
    opt_ctors: Option<&(Constructor, Constructor)>,
    budget: CostBudget,
    plan: &mut ScalarizePlan,
    report: &mut OptimizationReport,
) {
    for module in &program.modules {
        if builtin.contains(module.name.as_str()) {
            continue;
        }
        for item in &module.items {
            let ItemKind::Value {
                name, dicts, body, ..
            } = &item.kind
            else {
                continue;
            };
            if !dicts.is_empty() {
                continue;
            }
            let key = (module.name.clone(), name.clone());
            if ctx.sensitive_values.contains(&key) || ctx.host_exports.contains(&key) {
                continue;
            }
            let ExprKind::Lambda {
                params,
                body: inner,
            } = &body.kind
            else {
                continue;
            };
            if !pure_prefix(params) {
                continue;
            }
            let Some(shape) = infer_return_shape(inner, &module.name, name, opt_ctors) else {
                continue;
            };
            if let Some(reason) = check_return_escape(ctx, inner, &shape, budget) {
                report.record_decision(EscapeDecision {
                    module: module.name.clone(),
                    item: name.clone(),
                    binding: name.clone(),
                    kind: AllocationKind::MultiReturnWorker,
                    span: item.span,
                    status: EscapeStatus::Escaping(reason),
                    scalarized: false,
                    estimated_live_local_delta: 0,
                });
                continue;
            }
            let delta = shape.local_delta();
            plan.multi_returns.insert(
                key,
                MultiReturnSpec {
                    mr_field: mr_field_name(name),
                    arity: params.len(),
                    shape,
                },
            );
            report.record_decision(EscapeDecision {
                module: module.name.clone(),
                item: name.clone(),
                binding: name.clone(),
                kind: AllocationKind::MultiReturnWorker,
                span: item.span,
                status: EscapeStatus::NonEscaping,
                scalarized: true,
                estimated_live_local_delta: delta,
            });
        }
    }
}

fn check_return_escape(
    ctx: &EscapeContext<'_>,
    inner: &Expr,
    shape: &ScalarizeShape,
    budget: CostBudget,
) -> Option<EscapeReason> {
    if shape.slot_count() == 0 || shape.slot_count() > budget.max_multi_return_slots {
        return Some(EscapeReason::LocalPressureCap);
    }
    if let Some(ty) = inner.ty.as_deref()
        && let Some(r) = ctx.type_escape_reason(ty)
    {
        return Some(r);
    }
    if ctx.expr_touches_host_or_sensitive(inner) {
        return Some(EscapeReason::HostTableOrMetatable);
    }
    check_return_payloads(ctx, inner)
}

fn check_return_payloads(ctx: &EscapeContext<'_>, e: &Expr) -> Option<EscapeReason> {
    if let Some(ty) = e.ty.as_deref()
        && let Some(r) = ctx.type_escape_reason(ty)
    {
        return Some(r);
    }
    match &e.kind {
        ExprKind::Block(_, res) => check_return_payloads(ctx, res),
        ExprKind::If(_, t, f) => {
            check_return_payloads(ctx, t).or_else(|| check_return_payloads(ctx, f))
        }
        ExprKind::Match(_, arms) => arms
            .iter()
            .find_map(|a| check_return_payloads(ctx, &a.body)),
        ExprKind::Record(fields) => fields
            .iter()
            .find_map(|(_, v)| v.ty.as_deref().and_then(|t| ctx.type_escape_reason(t))),
        ExprKind::Tuple(items) => items
            .iter()
            .find_map(|v| v.ty.as_deref().and_then(|t| ctx.type_escape_reason(t))),
        ExprKind::App { .. } => {
            let (head, args) = e.pure_spine();
            if let ExprKind::Con(c) = &head.kind
                && c.dicts > 0
            {
                return Some(EscapeReason::GadtEvidence);
            }
            args.into_iter()
                .find_map(|a| a.ty.as_deref().and_then(|t| ctx.type_escape_reason(t)))
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn analyze_expr_locals(
    module: &str,
    item: &str,
    e: &Expr,
    item_is_host_export: bool,
    ctx: &EscapeContext<'_>,
    opt_ctors: Option<&(Constructor, Constructor)>,
    budget: CostBudget,
    fn_delta: &mut i32,
    plan: &mut ScalarizePlan,
    report: &mut OptimizationReport,
) {
    if let ExprKind::Block(stmts, res) = &e.kind {
        for (i, stmt) in stmts.iter().enumerate() {
            let (binding, value, is_var) = match stmt {
                Stmt::Let {
                    pat: Pat::Bind(n),
                    value,
                    ..
                } => (n.as_str(), value, false),
                Stmt::Var { name, value, .. } => (name.as_str(), value, true),
                _ => continue,
            };
            let Some(shape) = infer_value_shape(value, opt_ctors, &plan.multi_returns) else {
                continue;
            };
            if is_var
                && !all_var_assigns_match(
                    binding,
                    &stmts[i + 1..],
                    res,
                    &shape,
                    opt_ctors,
                    &plan.multi_returns,
                )
            {
                report.record_decision(EscapeDecision {
                    module: module.to_owned(),
                    item: item.to_owned(),
                    binding: binding.to_owned(),
                    kind: allocation_kind(&shape),
                    span: value.span,
                    status: EscapeStatus::Escaping(EscapeReason::AliasedOrHistory),
                    scalarized: false,
                    estimated_live_local_delta: 0,
                });
                continue;
            }
            let status = ctx.classify_local(
                binding,
                value,
                &shape,
                is_var,
                &stmts[i + 1..],
                res,
                item_is_host_export,
            );
            let delta = shape.local_delta();
            let final_status = match status {
                EscapeStatus::NonEscaping
                    if shape.slot_count() > budget.max_scalarized_fields
                        || *fn_delta + delta > budget.max_live_local_delta_per_fn =>
                {
                    EscapeStatus::Escaping(EscapeReason::LocalPressureCap)
                }
                other => other,
            };
            let scalarized = final_status == EscapeStatus::NonEscaping;
            if scalarized {
                *fn_delta += delta;
                plan.locals.insert(
                    (module.to_owned(), item.to_owned(), binding.to_owned()),
                    shape.clone(),
                );
            }
            report.record_decision(EscapeDecision {
                module: module.to_owned(),
                item: item.to_owned(),
                binding: binding.to_owned(),
                kind: allocation_kind(&shape),
                span: value.span,
                status: final_status,
                scalarized,
                estimated_live_local_delta: if scalarized { delta } else { 0 },
            });
        }
    }
    e.each_child(&mut |c| {
        analyze_expr_locals(
            module,
            item,
            c,
            item_is_host_export,
            ctx,
            opt_ctors,
            budget,
            fn_delta,
            plan,
            report,
        );
    });
}
