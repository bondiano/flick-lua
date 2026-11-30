//! Structured optimization and escape-analysis report types for `flick/lua`,
//! exposing source-attributed escape reasons and live-local pressure deltas so
//! the Lua cost model (#838) can gate scalarization and inlining before final
//! emission.

use flick_backend_support::opt::eval::EvalCounters;
use flick_ir::Span;

use crate::profiles::Dialect;

/// Why a temporary allocation (record, tuple, ADT/`Option`, or closure) had to
/// retain its canonical Lua representation instead of being scalarized or
/// hoisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EscapeReason {
    /// Crosses a generic / polymorphic / type-variable or dictionary boundary.
    GenericBoundary,
    /// Captured by a callback closure that may be retained past the local scope.
    RetainedCallback,
    /// Escapes via return, module export, mutable ref, or persistent container.
    Persistence,
    /// Crosses a foreign host binding or host export ABI boundary.
    ForeignBoundary,
    /// Contains or interacts with an opaque host table or observable metatable.
    HostTableOrMetatable,
    /// Contains or may carry a Blizzard Midnight `@lua "secret"` payload.
    SecretPayload,
    /// Passed to an unknown, dynamic, or uninlined callee.
    UnknownCallee,
    /// Aliased into another variable, container, history list, or identity check.
    AliasedOrHistory,
    /// Live across a potentially reentrant callback, foreign call, or handler.
    ReentrantCallback,
    /// Carries existential / GADT dictionary evidence that must remain attached.
    GadtEvidence,
    /// Closure captures a mutable `var` or loop-variant environment.
    CapturedMutableEnv,
    /// Declined to stay within the Lua VM local/register pressure budget.
    LocalPressureCap,
}

impl EscapeReason {
    /// Stable human-readable label for diagnostics and profiling reports.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "consumed by #838 diagnostics and tests")
    )]
    pub const fn label(self) -> &'static str {
        match self {
            Self::GenericBoundary => "generic-boundary",
            Self::RetainedCallback => "retained-callback",
            Self::Persistence => "persistence",
            Self::ForeignBoundary => "foreign-boundary",
            Self::HostTableOrMetatable => "host-table-or-metatable",
            Self::SecretPayload => "secret-payload",
            Self::UnknownCallee => "unknown-callee",
            Self::AliasedOrHistory => "aliased-or-history",
            Self::ReentrantCallback => "reentrant-callback",
            Self::GadtEvidence => "gadt-evidence",
            Self::CapturedMutableEnv => "captured-mutable-env",
            Self::LocalPressureCap => "local-pressure-cap",
        }
    }
}

/// Kind of Lua allocation site analyzed by the escape pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AllocationKind {
    Record,
    Tuple,
    AdtOption,
    Closure,
    MultiReturnWorker,
}

/// Classification of one analyzed allocation site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EscapeStatus {
    NonEscaping,
    Escaping(EscapeReason),
}

/// One source-attributed escape/scalarization decision for the report and cost
/// model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscapeDecision {
    pub module: String,
    pub item: String,
    pub binding: String,
    pub kind: AllocationKind,
    pub span: Span,
    pub status: EscapeStatus,
    pub scalarized: bool,
    pub estimated_live_local_delta: i32,
}

/// Cost-model budget controlling Lua scalarization, multi-return workers, and
/// closure hoisting before final emission (#837 / #838 hook).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostBudget {
    /// Maximum additional live locals a function may gain from scalarization
    /// and hoisting (keeps ample headroom below Lua 5.1's 200-local limit).
    pub max_live_local_delta_per_fn: i32,
    /// Maximum fields/elements scalarized from a single record, tuple, or ADT.
    pub max_scalarized_fields: usize,
    /// Maximum values returned directly from a private multi-return worker.
    pub max_multi_return_slots: usize,
    /// Whether pure loop-invariant closures may be hoisted out of loops.
    pub allow_closure_hoist: bool,
}

impl Default for CostBudget {
    fn default() -> Self {
        Self {
            max_live_local_delta_per_fn: 24,
            max_scalarized_fields: 8,
            max_multi_return_slots: 6,
            allow_closure_hoist: true,
        }
    }
}

impl CostBudget {
    /// Computes a dialect-aware cost budget leaving safe register/local margin
    /// under `dialect.max_locals` and `dialect.max_registers`.
    pub fn for_dialect(dialect: &Dialect) -> Self {
        // Reserve generous headroom for expression temps and numeric `for` slots.
        let headroom = dialect.max_locals.saturating_sub(64) / 4;
        let cap = i32::try_from(headroom.clamp(8, 32)).unwrap_or(24);
        Self {
            max_live_local_delta_per_fn: cap,
            ..Self::default()
        }
    }
}

/// Complete structured report of Lua release optimization, escape analysis,
/// and live-local pressure deltas.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OptimizationReport {
    pub eval_counters: EvalCounters,
    pub decisions: Vec<EscapeDecision>,
    pub workers_emitted: usize,
    pub direct_methods_emitted: usize,
    pub projections_lowered: usize,
    pub closures_hoisted: usize,
    pub multi_return_workers: usize,
    pub total_live_local_delta: i32,
}

impl OptimizationReport {
    pub fn record_decision(&mut self, decision: EscapeDecision) {
        if decision.scalarized {
            self.total_live_local_delta += decision.estimated_live_local_delta;
        }
        self.decisions.push(decision);
    }

    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "consumed by #838 cost model and tests")
    )]
    pub fn escaping_with(&self, reason: EscapeReason) -> impl Iterator<Item = &EscapeDecision> {
        self.decisions
            .iter()
            .filter(move |d| d.status == EscapeStatus::Escaping(reason))
    }

    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "consumed by #838 cost model and tests")
    )]
    pub fn scalarized_decisions(&self) -> impl Iterator<Item = &EscapeDecision> {
        self.decisions.iter().filter(|d| d.scalarized)
    }

    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "consumed by #838 cost model and tests")
    )]
    pub fn live_local_delta_for(&self, module: &str, item: &str) -> i32 {
        self.decisions
            .iter()
            .filter(|d| d.scalarized && d.module == module && d.item == item)
            .map(|d| d.estimated_live_local_delta)
            .sum()
    }
}
