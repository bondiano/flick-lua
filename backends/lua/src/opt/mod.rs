//! Lua-specific release optimization analysis, escape-bounded scalarization,
//! direct uncurried workers, target-valid primitive folding, and structured
//! cost-model reporting (#836, #837).
//!
//! Exposed cleanly as `crate::opt` so both `emit::lower` and the upcoming Lua
//! cost model (#838) can inspect escape decisions, live-local pressure deltas,
//! and worker/scalarization plans before final emission.

pub mod escape;
mod escape_scan;
pub mod fusion;
mod hoist;
pub(crate) mod lower_gen;
pub(crate) mod lower_scalar;
pub mod primitives;
pub mod report;
pub mod scalarize;
mod shapes;
#[cfg(test)]
mod tests_escape;
pub mod workers;

use std::collections::{BTreeMap, BTreeSet};

use flick_ir::{ItemKind, Program};

use crate::observations::LuaObservations;
use crate::profiles::Dialect;

#[allow(
    unused_imports,
    reason = "public crate::opt surface exposed for #838 cost model integration and tests"
)]
pub use report::{
    AllocationKind, CostBudget, EscapeDecision, EscapeReason, EscapeStatus, OptimizationReport,
};
pub use scalarize::{MultiReturnSpec, ScalarizePlan, ScalarizeShape};
pub use workers::{DirectMethodInfo, WorkerInfo, WorkerPlan};

/// Complete release-mode optimization & lowering plan computed before final
/// Lua emission.
#[derive(Debug, Clone, Default)]
pub struct LuaOptPlan {
    pub workers: WorkerPlan,
    pub scalarize: ScalarizePlan,
    pub report: OptimizationReport,
}

/// Computes the complete [`LuaOptPlan`] (direct workers, direct instance
/// methods, multi-return workers, local scalarization, loop closure hoisting,
/// and structured [`OptimizationReport`]) for `program` under `budget`.
pub(crate) fn analyze_program(
    program: &Program,
    builtin: &BTreeSet<&str>,
    budget: CostBudget,
) -> LuaOptPlan {
    analyze_program_with_caps(program, builtin, budget, &BTreeMap::new())
}

/// Computes [`LuaOptPlan`] with optional per-item live-local pressure caps
/// derived from `#838`'s profile cost model.
pub(crate) fn analyze_program_with_caps(
    program: &Program,
    builtin: &BTreeSet<&str>,
    budget: CostBudget,
    item_caps: &BTreeMap<(String, String), i32>,
) -> LuaOptPlan {
    let sensitive_foreigns = collect_sensitive_foreigns(program);
    let opaque_types = collect_opaque_types(program, builtin);
    let sensitive_values = collect_sensitive_values(&program.modules, &sensitive_foreigns);

    let workers = workers::analyze_workers(program, &sensitive_values, &sensitive_foreigns);
    let ctx =
        escape::EscapeContext::new(program, sensitive_foreigns, sensitive_values, opaque_types);
    let mut report = OptimizationReport {
        workers_emitted: workers.workers.len(),
        direct_methods_emitted: workers.direct_methods.len(),
        ..OptimizationReport::default()
    };
    let scalarize = scalarize::analyze_scalarization_with_caps(
        program,
        &ctx,
        builtin,
        budget,
        item_caps,
        &mut report,
    );

    LuaOptPlan {
        workers,
        scalarize,
        report,
    }
}

/// Convenience wrapper using the dialect's default [`CostBudget`].
#[allow(dead_code)]
pub(crate) fn analyze_for_dialect(
    program: &Program,
    builtin: &BTreeSet<&str>,
    dialect: &Dialect,
) -> LuaOptPlan {
    analyze_program(program, builtin, CostBudget::for_dialect(dialect))
}

/// Collects every `(module, name)` foreign binding whose Lua observation
/// contract blocks optimization.
pub(crate) fn collect_sensitive_foreigns(program: &Program) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for module in &program.modules {
        for item in &module.items {
            if let ItemKind::Foreign(f) = &item.kind
                && LuaObservations::parse(f).blocks_optimization(f)
            {
                out.insert((module.name.clone(), f.name.clone()));
            }
        }
    }
    out
}

/// Collects every opaque nominal host type `(module, type_name)` that could
/// carry observable Lua metatables (`__index` / `__eq`).
///
/// Builtin modules (e.g. `Prelude.Int`, `Prelude.String`, `Prelude.Float`,
/// `Prelude.Bool`, `Prelude.Unit`, `Prelude.Bytes`) declare primitive types
/// without constructors and are NOT opaque host metatable values.
pub(crate) fn collect_opaque_types(
    program: &Program,
    builtin: &BTreeSet<&str>,
) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for module in &program.modules {
        if builtin.contains(module.name.as_str()) {
            continue;
        }
        for decl in &module.types {
            if decl.constructors.is_empty() && decl.alias.is_none() && !decl.error {
                out.insert((module.name.clone(), decl.name.clone()));
            }
        }
    }
    out
}

/// Fixed-point set of `ItemKind::Value` items whose bodies touch any sensitive
/// foreign binding or error/taint barrier (`Handle`).
pub(crate) fn collect_sensitive_values(
    modules: &[flick_ir::Module],
    sensitive_foreigns: &BTreeSet<(String, String)>,
) -> BTreeSet<(String, String)> {
    let mut sensitive = BTreeSet::new();
    loop {
        let before = sensitive.len();
        for module in modules {
            for item in &module.items {
                if let ItemKind::Value { name, body, .. } = &item.kind {
                    let key = (module.name.clone(), name.clone());
                    if !sensitive.contains(&key)
                        && expr_touches_sensitive(body, sensitive_foreigns, &sensitive)
                    {
                        sensitive.insert(key);
                    }
                }
            }
        }
        if sensitive.len() == before {
            break;
        }
    }
    sensitive
}

pub(crate) fn expr_touches_sensitive(
    e: &flick_ir::Expr,
    sensitive_foreigns: &BTreeSet<(String, String)>,
    sensitive_values: &BTreeSet<(String, String)>,
) -> bool {
    match &e.kind {
        flick_ir::ExprKind::Handle(_) => return true,
        flick_ir::ExprKind::Global { module, name, .. } => {
            let key = (module.clone(), name.clone());
            if sensitive_foreigns.contains(&key) || sensitive_values.contains(&key) {
                return true;
            }
        }
        _ => {}
    }
    let mut found = false;
    e.each_child(&mut |c| {
        found |= expr_touches_sensitive(c, sensitive_foreigns, sensitive_values);
    });
    found
}
