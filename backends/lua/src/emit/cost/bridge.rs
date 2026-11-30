//! Cross-lane cost-model bridge wiring `#836` (shared optimization, direct
//! workers, direct methods, `@lang` list projections) and `#837` (escape-bounded
//! scalarization, multi-return workers, closure hoisting, `live_local_delta`)
//! into `#838`'s Lua [`CostEngine`], [`ProfileBudget`], and
//! [`OptimizationReport`].

use std::collections::{BTreeMap, BTreeSet};

use flick_ir::{Expr, ExprKind, Item, ItemKind, Pat, Program, Span, Stmt as IrStmt};

use super::super::Target;
use super::super::ast::{Block, Stmt};
use super::super::limits;
use super::super::lower::Lowering;
use super::{
    CostDelta, CostEngine, DecisionGuards, DecisionKind, FunctionCost, OptimizationDecision,
    OptimizationReport, ProfileBudget,
};
use crate::opt::{self, CostBudget, EscapeStatus, LuaOptPlan, OptimizationReport as OptReport};
use crate::profiles::{Dialect, HostProfile};

/// Computes per-item live-local pressure caps from `#838`'s [`ProfileBudget`]
/// so `#837` scalarization and closure hoisting back off cleanly when a
/// function is already near the dialect's local/register budget.
pub(crate) fn item_local_caps(
    program: &Program,
    builtin: &BTreeSet<&str>,
    budget: &ProfileBudget,
) -> BTreeMap<(String, String), i32> {
    let mut caps = BTreeMap::new();
    for module in &program.modules {
        if builtin.contains(module.name.as_str()) {
            continue;
        }
        for item in &module.items {
            if let ItemKind::Value { name, .. } = &item.kind {
                let baseline = estimate_item_baseline_locals(item);
                let local_room = budget.soft_locals.saturating_sub(baseline);
                let reg_room = budget.soft_registers.saturating_sub(baseline);
                let headroom = local_room.min(reg_room);
                caps.insert(
                    (module.name.clone(), name.clone()),
                    i32::try_from(headroom).unwrap_or(i32::MAX),
                );
            }
        }
    }
    caps
}

/// Computes a [`LuaOptPlan`] gated by `#838`'s [`ProfileBudget`] per-item
/// local/register pressure caps.
pub(crate) fn analyze_for_target(
    program: &Program,
    builtin: &BTreeSet<&str>,
    dialect: &'static Dialect,
    profile: Option<&'static HostProfile>,
) -> LuaOptPlan {
    let profile_budget = ProfileBudget::for_target(dialect, profile);
    let caps = item_local_caps(program, builtin, &profile_budget);
    opt::analyze_program_with_caps(program, builtin, CostBudget::for_dialect(dialect), &caps)
}

/// Estimates peak simultaneous locals in any function contained in `item`.
pub(crate) fn estimate_item_baseline_locals(item: &Item) -> usize {
    match &item.kind {
        ItemKind::Value { dicts, body, .. } => {
            let mut peak = dicts.len();
            walk_expr_locals(body, dicts.len(), &mut peak);
            peak
        }
        _ => 0,
    }
}

fn walk_expr_locals(expr: &Expr, current: usize, peak: &mut usize) {
    *peak = (*peak).max(current);
    match &expr.kind {
        ExprKind::Lambda { params, body } => {
            let mut fn_peak = params.len();
            walk_expr_locals(body, params.len(), &mut fn_peak);
            *peak = (*peak).max(fn_peak);
        }
        ExprKind::Block(stmts, res) => {
            let mut active = current;
            for stmt in stmts {
                match stmt {
                    IrStmt::Let { pat, value, .. } => {
                        walk_expr_locals(value, active, peak);
                        active += count_pat_binders(pat);
                        *peak = (*peak).max(active);
                    }
                    IrStmt::Var { value, .. } | IrStmt::Fun { value, .. } => {
                        walk_expr_locals(value, active, peak);
                        active += 1;
                        *peak = (*peak).max(active);
                    }
                    IrStmt::Assign(_, value) | IrStmt::Expr(value) => {
                        walk_expr_locals(value, active, peak);
                    }
                }
            }
            walk_expr_locals(res, active, peak);
        }
        ExprKind::Match(scrut, arms) => {
            walk_expr_locals(scrut, current, peak);
            for arm in arms {
                let arm_locals = current + count_pat_binders(&arm.pat);
                if let Some(guard) = &arm.guard {
                    walk_expr_locals(guard, arm_locals, peak);
                }
                walk_expr_locals(&arm.body, arm_locals, peak);
            }
        }
        _ => {
            expr.each_child(&mut |child| walk_expr_locals(child, current, peak));
        }
    }
}

fn count_pat_binders(pat: &Pat) -> usize {
    match pat {
        Pat::Bind(_) => 1,
        Pat::Wild | Pat::Lit(_) => 0,
        Pat::Tuple(ps) | Pat::Con(_, ps) => ps.iter().map(count_pat_binders).sum(),
        Pat::List(ps, rest) => {
            ps.iter().map(count_pat_binders).sum::<usize>()
                + rest.as_deref().map_or(0, count_pat_binders)
        }
        Pat::Record(fields) => fields.iter().map(|(_, p)| count_pat_binders(p)).sum(),
        Pat::Or(alts) => alts.first().map_or(0, count_pat_binders),
    }
}

/// Lowers every reached item in `order`, backing off `#837` scalarization on
/// any item whose positive `live_local_delta` would push it over the dialect's
/// VM local or register limit before slot reuse / outlining.
pub(crate) fn lower_module_items(
    module: &flick_ir::Module,
    order: &[usize],
    m: usize,
    span: Span,
    lowering: &mut Lowering<'_>,
    target: &Target<'_>,
    profile: Option<&'static HostProfile>,
) -> (Vec<Vec<Stmt>>, Vec<String>) {
    let budget = ProfileBudget::for_target(target.dialect, profile);
    let mut item_groups = Vec::with_capacity(order.len());
    let mut backed_off = Vec::new();
    for &i in order {
        let mut stmts = lowering.item(m, i);
        if target.release
            && let ItemKind::Value { name, .. } = &module.items[i].kind
            && lowering
                .opt_plan()
                .report
                .live_local_delta_for(&module.name, name)
                > 0
            && item_exceeds_vm_limits(&stmts, span, target.dialect, &budget)
        {
            lowering.disable_item_scalarization(&module.name, name);
            stmts = lowering.item(m, i);
            backed_off.push(name.clone());
        }
        item_groups.push(stmts);
    }
    (item_groups, backed_off)
}

/// Returns `true` when an item that received positive `#837` scalarization
/// `live_local_delta` still pushes its lowered Lua AST over the dialect's VM
/// local or register limit, signaling that scalarization should back off.
fn item_exceeds_vm_limits(
    stmts: &[Stmt],
    span: Span,
    dialect: &'static Dialect,
    budget: &ProfileBudget,
) -> bool {
    let block = Block {
        stmts: stmts.to_vec(),
        last: None,
    };
    let (_, metrics) = limits::analyze(&block, span, dialect);
    metrics.max_function_locals > budget.max_locals
        || metrics.max_function_registers >= budget.max_registers
}

/// Feeds `#836` (direct workers, direct methods, shared IR eval/inlining,
/// `@lang` list projections) and `#837` (escape decisions & `live_local_delta`)
/// into `#838`'s [`CostEngine`] and per-module [`OptimizationReport`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_cross_lane_decisions(
    program: &Program,
    module_idx: usize,
    plan: &LuaOptPlan,
    ir_opt: Option<&OptReport>,
    dialect: &'static Dialect,
    profile: Option<&'static HostProfile>,
    cached: bool,
    backed_off_items: &[String],
    report: &mut OptimizationReport,
) {
    let module = &program.modules[module_idx];
    let module_name = module.name.as_str();
    let mut engine = CostEngine::new(ProfileBudget::for_target(dialect, profile));

    let mut baselines: BTreeMap<&str, usize> = BTreeMap::new();
    for item in &module.items {
        if let ItemKind::Value { name, .. } = &item.kind {
            baselines.insert(name.as_str(), estimate_item_baseline_locals(item));
        }
    }

    record_worker_and_ir_decisions(module_name, plan, ir_opt, cached, &mut engine);
    record_escape_decisions(
        module_name,
        plan,
        &baselines,
        cached,
        backed_off_items,
        &mut engine,
    );

    report.compile_work_units += engine.compile_work_units;
    report.decisions.extend(engine.decisions);
}

fn record_worker_and_ir_decisions(
    module_name: &str,
    plan: &LuaOptPlan,
    ir_opt: Option<&OptReport>,
    cached: bool,
    engine: &mut CostEngine,
) {
    for ((m, name), info) in &plan.workers.workers {
        if m == module_name {
            engine.compile_work_units += 1;
            engine.decisions.push(OptimizationDecision {
                kind: DecisionKind::InlineCall,
                site: format!("{module_name}.{name}"),
                accepted: true,
                reason: format!("direct-worker (arity={})", info.arity),
                compile_work_units: 1,
                before_bytes: 0,
                after_bytes: 0,
                fallback_retained: true,
                cached,
            });
        }
    }

    for ((m, inst, method), info) in &plan.workers.direct_methods {
        if m == module_name {
            engine.compile_work_units += 1;
            engine.decisions.push(OptimizationDecision {
                kind: DecisionKind::SpecializeDict,
                site: format!("{module_name}.{inst}.{method}"),
                accepted: true,
                reason: format!("direct-instance-method (arity={})", info.worker_arity),
                compile_work_units: 1,
                before_bytes: 0,
                after_bytes: 0,
                fallback_retained: true,
                cached,
            });
        }
    }

    if let Some(opt_rep) = ir_opt {
        if opt_rep.eval_counters.success > 0 {
            engine.compile_work_units += opt_rep.eval_counters.success;
            engine.decisions.push(OptimizationDecision {
                kind: DecisionKind::InlineCall,
                site: module_name.to_owned(),
                accepted: true,
                reason: format!("shared-ir-eval (success={})", opt_rep.eval_counters.success),
                compile_work_units: opt_rep.eval_counters.success,
                before_bytes: 0,
                after_bytes: 0,
                fallback_retained: false,
                cached,
            });
        }
        if opt_rep.projections_lowered > 0 {
            engine.compile_work_units += opt_rep.projections_lowered as u64;
            engine.decisions.push(OptimizationDecision {
                kind: DecisionKind::ScalarizeProjection,
                site: module_name.to_owned(),
                accepted: true,
                reason: format!(
                    "lang-list-projections (count={})",
                    opt_rep.projections_lowered
                ),
                compile_work_units: opt_rep.projections_lowered as u64,
                before_bytes: 0,
                after_bytes: 0,
                fallback_retained: false,
                cached,
            });
        }
    }
}

fn record_escape_decisions(
    module_name: &str,
    plan: &LuaOptPlan,
    baselines: &BTreeMap<&str, usize>,
    cached: bool,
    backed_off_items: &[String],
    engine: &mut CostEngine,
) {
    for d in &plan.report.decisions {
        if d.module != module_name {
            continue;
        }
        let site = format!("{}.{}::{}", d.module, d.item, d.binding);
        if d.scalarized && !backed_off_items.contains(&d.item) {
            let base_locals = baselines.get(d.item.as_str()).copied().unwrap_or(0);
            let before = FunctionCost {
                peak_locals: base_locals,
                peak_registers: base_locals,
                ..FunctionCost::default()
            };
            let delta = CostDelta {
                locals: d.estimated_live_local_delta as isize,
                registers: d.estimated_live_local_delta as isize,
                ..CostDelta::default()
            };
            let _ = engine.evaluate(
                DecisionKind::ScalarizeProjection,
                &site,
                None,
                &before,
                delta,
                DecisionGuards::NONE,
                16,
                cached,
            );
        } else {
            let reason = match d.status {
                EscapeStatus::Escaping(r) => {
                    format!(
                        "escape:{} (delta={})",
                        r.label(),
                        d.estimated_live_local_delta
                    )
                }
                EscapeStatus::NonEscaping => {
                    format!(
                        "vm-local-limit-backoff (delta={})",
                        d.estimated_live_local_delta
                    )
                }
            };
            engine.compile_work_units += 1;
            engine.decisions.push(OptimizationDecision {
                kind: DecisionKind::ScalarizeProjection,
                site,
                accepted: false,
                reason,
                compile_work_units: 1,
                before_bytes: 0,
                after_bytes: 0,
                fallback_retained: true,
                cached,
            });
        }
    }
}
