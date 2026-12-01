//! Loop-invariant pure closure hoisting analysis for `flick/lua` (#837).
//!
//! Hoists a `Lambda` out of a loop (`Loop`, `ControlLoop`, strict `Generate`)
//! ONLY when captures and construction timing permit: no mutable `var`
//! captures, no loop-variant locals, no `ReadOwnerEvidence`/handlers/sensitive
//! foreigns, and within the function's [`CostBudget`]. Distinct mutable or
//! loop-variant captured environments are strictly preserved.

use std::collections::BTreeSet;

use flick_ir::{Expr, ExprKind, Stmt};

use super::escape::{EscapeContext, collect_pat_binders};
use super::report::{
    AllocationKind, CostBudget, EscapeDecision, EscapeReason, EscapeStatus, OptimizationReport,
};
use super::scalarize::{ScalarizePlan, span_key};

/// Analyzes loop-embedded closures in `e` and records accepted/declined
/// hoisting decisions in `plan` and `report`.
#[allow(clippy::too_many_arguments)]
pub(super) fn analyze_loop_closures(
    module: &str,
    item: &str,
    e: &Expr,
    ctx: &EscapeContext<'_>,
    budget: CostBudget,
    fn_delta: &mut i32,
    plan: &mut ScalarizePlan,
    report: &mut OptimizationReport,
) {
    let mut mutable_vars = BTreeSet::new();
    collect_mutable_vars(e, &mut mutable_vars);
    let mut loop_bound = BTreeSet::new();
    walk_loops(
        module,
        item,
        e,
        false,
        &mut loop_bound,
        &mutable_vars,
        ctx,
        budget,
        fn_delta,
        plan,
        report,
    );
}

fn collect_mutable_vars(e: &Expr, out: &mut BTreeSet<String>) {
    if let ExprKind::Block(stmts, res) = &e.kind {
        for s in stmts {
            if let Stmt::Var { name, .. } = s {
                out.insert(name.clone());
            }
            match s {
                Stmt::Let { value, .. }
                | Stmt::Var { value, .. }
                | Stmt::Assign(_, value)
                | Stmt::Expr(value)
                | Stmt::Fun { value, .. } => collect_mutable_vars(value, out),
            }
        }
        collect_mutable_vars(res, out);
        return;
    }
    e.each_child(&mut |c| collect_mutable_vars(c, out));
}

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "loop traversal tracking lexical bindings and cost budget"
)]
fn walk_loops(
    module: &str,
    item: &str,
    e: &Expr,
    in_loop: bool,
    loop_bound: &mut BTreeSet<String>,
    mutable_vars: &BTreeSet<String>,
    ctx: &EscapeContext<'_>,
    budget: CostBudget,
    fn_delta: &mut i32,
    plan: &mut ScalarizePlan,
    report: &mut OptimizationReport,
) {
    match &e.kind {
        ExprKind::Loop { condition, body } => {
            let mut inner = loop_bound.clone();
            walk_loops(
                module,
                item,
                condition,
                true,
                &mut inner,
                mutable_vars,
                ctx,
                budget,
                fn_delta,
                plan,
                report,
            );
            walk_loops(
                module,
                item,
                body,
                true,
                &mut inner,
                mutable_vars,
                ctx,
                budget,
                fn_delta,
                plan,
                report,
            );
        }
        ExprKind::ControlLoop {
            condition, body, ..
        } => {
            let mut inner = loop_bound.clone();
            if let Some(c) = condition {
                walk_loops(
                    module,
                    item,
                    c,
                    true,
                    &mut inner,
                    mutable_vars,
                    ctx,
                    budget,
                    fn_delta,
                    plan,
                    report,
                );
            }
            walk_loops(
                module,
                item,
                body,
                true,
                &mut inner,
                mutable_vars,
                ctx,
                budget,
                fn_delta,
                plan,
                report,
            );
        }
        ExprKind::Generate { body, limit, .. } => {
            if let Some(lim) = limit {
                walk_loops(
                    module,
                    item,
                    lim,
                    in_loop,
                    loop_bound,
                    mutable_vars,
                    ctx,
                    budget,
                    fn_delta,
                    plan,
                    report,
                );
            }
            let mut inner = loop_bound.clone();
            walk_loops(
                module,
                item,
                body,
                true,
                &mut inner,
                mutable_vars,
                ctx,
                budget,
                fn_delta,
                plan,
                report,
            );
        }
        ExprKind::Each {
            pat, source, body, ..
        } => {
            walk_loops(
                module,
                item,
                source,
                in_loop,
                loop_bound,
                mutable_vars,
                ctx,
                budget,
                fn_delta,
                plan,
                report,
            );
            let mut inner = loop_bound.clone();
            collect_pat_binders(pat, &mut inner);
            walk_loops(
                module,
                item,
                body,
                true,
                &mut inner,
                mutable_vars,
                ctx,
                budget,
                fn_delta,
                plan,
                report,
            );
        }
        ExprKind::Block(stmts, res) => {
            let mut inner = loop_bound.clone();
            for s in stmts {
                match s {
                    Stmt::Let { pat, value, .. } => {
                        walk_loops(
                            module,
                            item,
                            value,
                            in_loop,
                            &mut inner,
                            mutable_vars,
                            ctx,
                            budget,
                            fn_delta,
                            plan,
                            report,
                        );
                        if in_loop {
                            collect_pat_binders(pat, &mut inner);
                        }
                    }
                    Stmt::Var { name, value, .. } => {
                        walk_loops(
                            module,
                            item,
                            value,
                            in_loop,
                            &mut inner,
                            mutable_vars,
                            ctx,
                            budget,
                            fn_delta,
                            plan,
                            report,
                        );
                        if in_loop {
                            inner.insert(name.clone());
                        }
                    }
                    Stmt::Assign(_, value) | Stmt::Expr(value) | Stmt::Fun { value, .. } => {
                        walk_loops(
                            module,
                            item,
                            value,
                            in_loop,
                            &mut inner,
                            mutable_vars,
                            ctx,
                            budget,
                            fn_delta,
                            plan,
                            report,
                        );
                    }
                }
            }
            walk_loops(
                module,
                item,
                res,
                in_loop,
                &mut inner,
                mutable_vars,
                ctx,
                budget,
                fn_delta,
                plan,
                report,
            );
        }
        ExprKind::Lambda { .. } if in_loop => {
            let raw = ctx.classify_loop_closure(e, loop_bound, mutable_vars, false);
            let status = match raw {
                EscapeStatus::NonEscaping
                    if !budget.allow_closure_hoist
                        || *fn_delta + 1 > budget.max_live_local_delta_per_fn =>
                {
                    EscapeStatus::Escaping(EscapeReason::LocalPressureCap)
                }
                other => other,
            };
            let hoisted = status == EscapeStatus::NonEscaping;
            if hoisted {
                *fn_delta += 1;
                plan.hoisted_closures.insert((
                    module.to_owned(),
                    item.to_owned(),
                    span_key(e.span),
                ));
            }
            report.record_decision(EscapeDecision {
                module: module.to_owned(),
                item: item.to_owned(),
                binding: format!("closure@{}:{}", e.span.start, e.span.end),
                kind: AllocationKind::Closure,
                span: e.span,
                status,
                scalarized: hoisted,
                estimated_live_local_delta: i32::from(hoisted),
            });
        }
        _ => e.each_child(&mut |c| {
            walk_loops(
                module,
                item,
                c,
                in_loop,
                loop_bound,
                mutable_vars,
                ctx,
                budget,
                fn_delta,
                plan,
                report,
            );
        }),
    }
}

/// Scans a loop-embedded closure body to prove whether it may be hoisted out
/// of the loop without altering captured environments or observation barriers.
pub(super) fn scan_closure_body(
    ctx: &EscapeContext<'_>,
    e: &Expr,
    own_bound: &BTreeSet<String>,
    loop_bound: &BTreeSet<String>,
    mutable_vars: &BTreeSet<String>,
    reason: &mut Option<EscapeReason>,
) {
    if reason.is_some() {
        return;
    }
    match &e.kind {
        ExprKind::Local(n) | ExprKind::Var(n) => {
            if !own_bound.contains(n) && (mutable_vars.contains(n) || loop_bound.contains(n)) {
                *reason = Some(EscapeReason::CapturedMutableEnv);
            }
        }
        ExprKind::ReadOwnerEvidence
        | ExprKind::WithOwnerEvidence(_, _)
        | ExprKind::Handle(_)
        | ExprKind::Perform { .. }
        | ExprKind::Await(_) => {
            *reason = Some(EscapeReason::ReentrantCallback);
        }
        ExprKind::Global { module, name, .. } => {
            let key = (module.clone(), name.clone());
            if ctx.sensitive_foreigns.contains(&key) || ctx.sensitive_values.contains(&key) {
                *reason = Some(EscapeReason::ForeignBoundary);
            }
        }
        ExprKind::Block(stmts, res) => {
            let mut inner = own_bound.clone();
            for s in stmts {
                match s {
                    Stmt::Let { pat, value, .. } => {
                        scan_closure_body(ctx, value, &inner, loop_bound, mutable_vars, reason);
                        collect_pat_binders(pat, &mut inner);
                    }
                    Stmt::Var { name, value, .. } => {
                        scan_closure_body(ctx, value, &inner, loop_bound, mutable_vars, reason);
                        inner.insert(name.clone());
                    }
                    Stmt::Assign(name, value) => {
                        if !inner.contains(name) {
                            *reason = Some(EscapeReason::CapturedMutableEnv);
                            return;
                        }
                        scan_closure_body(ctx, value, &inner, loop_bound, mutable_vars, reason);
                    }
                    Stmt::Fun { name, value, .. } => {
                        inner.insert(name.clone());
                        scan_closure_body(ctx, value, &inner, loop_bound, mutable_vars, reason);
                    }
                    Stmt::Expr(v) => {
                        scan_closure_body(ctx, v, &inner, loop_bound, mutable_vars, reason);
                    }
                }
            }
            scan_closure_body(ctx, res, &inner, loop_bound, mutable_vars, reason);
        }
        ExprKind::Lambda { params, body } => {
            let mut inner = own_bound.clone();
            for p in params {
                collect_pat_binders(&p.pat, &mut inner);
            }
            scan_closure_body(ctx, body, &inner, loop_bound, mutable_vars, reason);
        }
        ExprKind::Match(scrut, arms) => {
            scan_closure_body(ctx, scrut, own_bound, loop_bound, mutable_vars, reason);
            for arm in arms {
                let mut inner = own_bound.clone();
                collect_pat_binders(&arm.pat, &mut inner);
                if let Some(g) = &arm.guard {
                    scan_closure_body(ctx, g, &inner, loop_bound, mutable_vars, reason);
                }
                scan_closure_body(ctx, &arm.body, &inner, loop_bound, mutable_vars, reason);
            }
        }
        _ => e.each_child(&mut |c| {
            scan_closure_body(ctx, c, own_bound, loop_bound, mutable_vars, reason);
        }),
    }
}
