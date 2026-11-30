//! Lua VM cost model, residual-cost decision engine, and bounded optimization
//! trials.

pub(crate) mod bridge;
mod report;

use std::collections::BTreeSet;
use std::mem;

use flick_ir::Span;

use super::ast::{Block, Stmt};
use super::limits::{self, ChunkMetrics, FunctionMetrics};
use super::liveness;
use super::outline::{self, OutlineGuards};
use crate::profiles::{Dialect, HostProfile};

pub(crate) use report::{OptimizationDecision, OptimizationReport, finalize_module_chunks};

pub(crate) type FunctionCost = FunctionMetrics;
pub(crate) type ChunkCost = ChunkMetrics;

/// Dialect- and profile-aware VM limits and optimization work budgets.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct ProfileBudget {
    pub dialect_id: &'static str,
    pub profile_id: &'static str,
    pub max_locals: usize,
    pub soft_locals: usize,
    pub max_upvalues: usize,
    pub soft_upvalues: usize,
    pub max_constants: usize,
    pub soft_constants: usize,
    pub max_registers: usize,
    pub soft_registers: usize,
    pub max_instructions: usize,
    pub soft_instructions: usize,
    pub max_arity: usize,
    pub preferred_call_arity: usize,
    pub max_trials: usize,
    pub max_specializations: usize,
    pub max_growth_instructions: usize,
    pub max_chunk_bytes: usize,
    pub max_compile_work_units: u64,
}

impl ProfileBudget {
    pub(crate) fn for_target(
        dialect: &'static Dialect,
        profile: Option<&'static HostProfile>,
    ) -> Self {
        let luajit = dialect.constants_by_kind;
        Self {
            dialect_id: dialect.id,
            profile_id: profile.map_or(dialect.id, |p| p.id),
            max_locals: dialect.max_locals,
            soft_locals: (dialect.max_locals * 4) / 5,
            max_upvalues: dialect.max_upvalues,
            soft_upvalues: (dialect.max_upvalues * 4) / 5,
            max_constants: dialect.max_constants,
            soft_constants: (dialect.max_constants * 4) / 5,
            max_registers: dialect.max_registers,
            soft_registers: (dialect.max_registers * 4) / 5,
            max_instructions: if luajit { 65_535 } else { 131_071 },
            soft_instructions: if luajit { 16_384 } else { 32_768 },
            max_arity: dialect.max_locals,
            preferred_call_arity: 32,
            max_trials: 256,
            max_specializations: 64,
            max_growth_instructions: 16_384,
            max_chunk_bytes: 512 * 1024,
            max_compile_work_units: 100_000,
        }
    }
}

pub(crate) fn measure_chunk(chunk: &Block, span: Span, dialect: &'static Dialect) -> ChunkCost {
    limits::analyze(chunk, span, dialect).1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum DecisionKind {
    InlineCall,
    SpecializeDict,
    ScalarizeProjection,
    ReuseLocalSlots,
    OutlineSubBlock,
    PartitionChunk,
}

impl DecisionKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::InlineCall => "inline-call",
            Self::SpecializeDict => "specialize-dict",
            Self::ScalarizeProjection => "scalarize-projection",
            Self::ReuseLocalSlots => "reuse-local-slots",
            Self::OutlineSubBlock => "outline-sub-block",
            Self::PartitionChunk => "partition-chunk",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CostDelta {
    pub locals: isize,
    pub registers: isize,
    pub upvalues: isize,
    pub constants: isize,
    pub instructions: isize,
    pub bytes: isize,
    pub specializations: usize,
}

/// Bitmask of semantic safety guards blocking an optimization candidate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DecisionGuards(u8);

#[allow(dead_code)]
impl DecisionGuards {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const CAPTURED_MUTABLE: Self = Self(1 << 0);
    pub(crate) const STAGE_SENSITIVE: Self = Self(1 << 1);
    pub(crate) const HAS_FINALIZER: Self = Self(1 << 2);
    pub(crate) const CALLER_SENSITIVE: Self = Self(1 << 3);
    pub(crate) const HAS_RAW: Self = Self(1 << 4);
    pub(crate) const IS_RECURSIVE: Self = Self(1 << 5);

    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(crate) const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeclineReason {
    VmLocalLimit { projected: usize, limit: usize },
    VmRegisterLimit { projected: usize, limit: usize },
    VmUpvalueLimit { projected: usize, limit: usize },
    VmConstantLimit { projected: usize, limit: usize },
    VmInstructionLimit { projected: usize, limit: usize },
    TrialBudgetExhausted { used: usize, limit: usize },
    SpecializationBudgetExhausted { used: usize, limit: usize },
    CodeGrowthBudgetExhausted { projected: usize, limit: usize },
    RecursionGuard { callee: String },
    CapturedMutableGuard,
    StageOrderGuard,
    CleanupFinalizerGuard,
    CallerSensitiveGuard,
    RawLuaGuard,
    NegativeResidualBenefit { net_score: i64 },
}

impl DeclineReason {
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::VmLocalLimit { projected, limit } => {
                format!("vm-local-limit ({projected}>{limit})")
            }
            Self::VmRegisterLimit { projected, limit } => {
                format!("vm-register-limit ({projected}>={limit})")
            }
            Self::VmUpvalueLimit { projected, limit } => {
                format!("vm-upvalue-limit ({projected}>{limit})")
            }
            Self::VmConstantLimit { projected, limit } => {
                format!("vm-constant-limit ({projected}>{limit})")
            }
            Self::VmInstructionLimit { projected, limit } => {
                format!("vm-insn-limit ({projected}>{limit})")
            }
            Self::TrialBudgetExhausted { used, limit } => {
                format!("trial-budget ({used}/{limit})")
            }
            Self::SpecializationBudgetExhausted { used, limit } => {
                format!("spec-budget ({used}/{limit})")
            }
            Self::CodeGrowthBudgetExhausted { projected, limit } => {
                format!("growth-budget ({projected}>{limit})")
            }
            Self::RecursionGuard { callee } => format!("recursion-guard ({callee})"),
            Self::CapturedMutableGuard => "captured-mutable-guard".to_owned(),
            Self::StageOrderGuard => "stage-order-guard".to_owned(),
            Self::CleanupFinalizerGuard => "cleanup-finalizer-guard".to_owned(),
            Self::CallerSensitiveGuard => "caller-sensitive-guard".to_owned(),
            Self::RawLuaGuard => "raw-lua-guard".to_owned(),
            Self::NegativeResidualBenefit { net_score } => {
                format!("negative-benefit ({net_score})")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DecisionOutcome {
    Accepted { net_score: i64 },
    Declined(DeclineReason),
}

/// Residual-cost decision engine with bounded trials, growth caps & recursion guard.
pub(crate) struct CostEngine {
    pub budget: ProfileBudget,
    pub trials_used: usize,
    pub specializations_used: usize,
    pub growth_instructions_used: usize,
    pub compile_work_units: u64,
    active_callees: BTreeSet<String>,
    pub decisions: Vec<OptimizationDecision>,
}

#[allow(dead_code)]
impl CostEngine {
    pub(crate) fn new(budget: ProfileBudget) -> Self {
        Self {
            budget,
            trials_used: 0,
            specializations_used: 0,
            growth_instructions_used: 0,
            compile_work_units: 0,
            active_callees: BTreeSet::new(),
            decisions: Vec::new(),
        }
    }

    pub(crate) fn enter_callee(&mut self, callee: &str) -> bool {
        self.active_callees.insert(callee.to_owned())
    }

    pub(crate) fn leave_callee(&mut self, callee: &str) {
        self.active_callees.remove(callee);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn evaluate(
        &mut self,
        kind: DecisionKind,
        site: &str,
        callee: Option<&str>,
        before: &FunctionCost,
        delta: CostDelta,
        guards: DecisionGuards,
        residual_benefit: i64,
        cached: bool,
    ) -> DecisionOutcome {
        let work = 1 + (before.estimated_instructions as u64).min(512);
        self.compile_work_units += work;

        let decline = |this: &mut Self, reason: DeclineReason| {
            this.decisions.push(OptimizationDecision {
                kind,
                site: site.to_owned(),
                accepted: false,
                reason: reason.describe(),
                compile_work_units: work,
                before_bytes: before.estimated_bytes,
                after_bytes: before.estimated_bytes,
                fallback_retained: true,
                cached,
            });
            DecisionOutcome::Declined(reason)
        };

        if self.trials_used >= self.budget.max_trials {
            return decline(
                self,
                DeclineReason::TrialBudgetExhausted {
                    used: self.trials_used,
                    limit: self.budget.max_trials,
                },
            );
        }
        self.trials_used += 1;

        if let Some(reason) = check_guards(guards, callee, site, &self.active_callees) {
            return decline(self, reason);
        }
        if let Some(reason) = check_limits(self, before, &delta) {
            return decline(self, reason);
        }

        let locals = apply_delta(before.peak_locals, delta.locals);
        let regs = apply_delta(before.peak_registers, delta.registers);
        let added = usize::try_from(delta.instructions.max(0)).unwrap_or(0);
        let penalty = i64::try_from(locals.saturating_sub(self.budget.soft_locals)).unwrap_or(0)
            * 4
            + i64::try_from(regs.saturating_sub(self.budget.soft_registers)).unwrap_or(0) * 4
            + i64::try_from(added / 8).unwrap_or(0);
        let net_score = residual_benefit - penalty;
        if net_score <= 0 {
            return decline(self, DeclineReason::NegativeResidualBenefit { net_score });
        }

        self.specializations_used += delta.specializations;
        self.growth_instructions_used += added;
        self.decisions.push(OptimizationDecision {
            kind,
            site: site.to_owned(),
            accepted: true,
            reason: format!("residual-benefit ({net_score})"),
            compile_work_units: work,
            before_bytes: before.estimated_bytes,
            after_bytes: apply_delta(before.estimated_bytes, delta.bytes),
            fallback_retained: delta.specializations > 0,
            cached,
        });
        DecisionOutcome::Accepted { net_score }
    }
}

fn check_guards(
    guards: DecisionGuards,
    callee: Option<&str>,
    site: &str,
    active: &BTreeSet<String>,
) -> Option<DeclineReason> {
    if guards.contains(DecisionGuards::HAS_RAW) {
        return Some(DeclineReason::RawLuaGuard);
    }
    if guards.contains(DecisionGuards::CALLER_SENSITIVE) {
        return Some(DeclineReason::CallerSensitiveGuard);
    }
    if guards.contains(DecisionGuards::HAS_FINALIZER) {
        return Some(DeclineReason::CleanupFinalizerGuard);
    }
    if guards.contains(DecisionGuards::STAGE_SENSITIVE) {
        return Some(DeclineReason::StageOrderGuard);
    }
    if guards.contains(DecisionGuards::CAPTURED_MUTABLE) {
        return Some(DeclineReason::CapturedMutableGuard);
    }
    if guards.contains(DecisionGuards::IS_RECURSIVE) || callee.is_some_and(|c| active.contains(c)) {
        return Some(DeclineReason::RecursionGuard {
            callee: callee.unwrap_or(site).to_owned(),
        });
    }
    None
}

fn check_limits(
    eng: &CostEngine,
    before: &FunctionCost,
    delta: &CostDelta,
) -> Option<DeclineReason> {
    let b = &eng.budget;
    let locals = apply_delta(before.peak_locals, delta.locals);
    if locals > b.max_locals {
        return Some(DeclineReason::VmLocalLimit {
            projected: locals,
            limit: b.max_locals,
        });
    }
    let regs = apply_delta(before.peak_registers, delta.registers);
    if regs >= b.max_registers {
        return Some(DeclineReason::VmRegisterLimit {
            projected: regs,
            limit: b.max_registers,
        });
    }
    let upv = apply_delta(before.upvalues, delta.upvalues);
    if upv > b.max_upvalues {
        return Some(DeclineReason::VmUpvalueLimit {
            projected: upv,
            limit: b.max_upvalues,
        });
    }
    let consts = apply_delta(before.constants, delta.constants);
    if consts > b.max_constants {
        return Some(DeclineReason::VmConstantLimit {
            projected: consts,
            limit: b.max_constants,
        });
    }
    let insns = apply_delta(before.estimated_instructions, delta.instructions);
    if insns > b.max_instructions {
        return Some(DeclineReason::VmInstructionLimit {
            projected: insns,
            limit: b.max_instructions,
        });
    }
    if delta.specializations > 0
        && eng.specializations_used + delta.specializations > b.max_specializations
    {
        return Some(DeclineReason::SpecializationBudgetExhausted {
            used: eng.specializations_used,
            limit: b.max_specializations,
        });
    }
    let added = usize::try_from(delta.instructions.max(0)).unwrap_or(0);
    if eng.growth_instructions_used + added > b.max_growth_instructions {
        return Some(DeclineReason::CodeGrowthBudgetExhausted {
            projected: eng.growth_instructions_used + added,
            limit: b.max_growth_instructions,
        });
    }
    None
}

fn apply_delta(base: usize, delta: isize) -> usize {
    if delta >= 0 {
        base.saturating_add(delta.unsigned_abs())
    } else {
        base.saturating_sub(delta.unsigned_abs())
    }
}

/// Applies release-mode safe slot reuse and guarded outlining across `item_groups`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn optimize_module_items(
    program: &flick_ir::Program,
    module_idx: usize,
    module_name: &str,
    span: Span,
    dialect: &'static Dialect,
    profile: Option<&'static HostProfile>,
    item_groups: &mut [Vec<Stmt>],
    cached_hit: bool,
    report: &mut OptimizationReport,
) -> (usize, usize) {
    let mut engine = CostEngine::new(ProfileBudget::for_target(dialect, profile));
    let mut guards: Option<OutlineGuards> = None;
    let outline_reg_trigger = dialect.max_registers.saturating_sub(32);
    let (mut reused, mut helpers) = (0usize, 0usize);
    for group in item_groups {
        let mut block = Block {
            stmts: mem::take(group),
            last: None,
        };
        let before = measure_chunk(&block, span, dialect);
        report.peak_locals_before = report.peak_locals_before.max(before.max_function_locals);
        report.peak_registers_before = report
            .peak_registers_before
            .max(before.max_function_registers);
        let flattened = liveness::flatten_deep_exprs(&mut block);
        let mut current_locals = before.max_function_locals;
        let mut current_regs = before.max_function_registers;
        if flattened > 0 || before.max_function_locals > 16 {
            let rs = liveness::reuse_local_slots(&mut block, if flattened > 0 { 4 } else { 16 });
            reused += rs.slots_reused;
            if rs.slots_reused > 0 {
                let after = measure_chunk(&block, span, dialect);
                current_locals = after.max_function_locals;
                current_regs = after.max_function_registers;
                let delta = CostDelta {
                    locals: after.max_function_locals.cast_signed()
                        - before.max_function_locals.cast_signed(),
                    registers: after.max_function_registers.cast_signed()
                        - before.max_function_registers.cast_signed(),
                    bytes: after.estimated_bytes.cast_signed()
                        - before.estimated_bytes.cast_signed(),
                    ..CostDelta::default()
                };
                let _ = engine.evaluate(
                    DecisionKind::ReuseLocalSlots,
                    module_name,
                    None,
                    &before.main,
                    delta,
                    DecisionGuards::NONE,
                    (rs.slots_reused * 4).cast_signed() as i64,
                    cached_hit,
                );
            }
        }
        if flattened > 0 || current_locals >= 160 || current_regs >= outline_reg_trigger {
            let g = guards.get_or_insert_with(|| OutlineGuards::from_program(program, module_idx));
            let out = outline::outline_chunk(&mut block, dialect, g);
            helpers += out.helpers_created;
            for (site, reason) in out.declines {
                engine.compile_work_units += 1;
                engine.decisions.push(OptimizationDecision {
                    kind: DecisionKind::OutlineSubBlock,
                    site,
                    accepted: false,
                    reason: reason.as_str().to_owned(),
                    compile_work_units: 1,
                    before_bytes: before.estimated_bytes,
                    after_bytes: before.estimated_bytes,
                    fallback_retained: true,
                    cached: cached_hit,
                });
            }
            if out.helpers_created > 0 {
                let after = measure_chunk(&block, span, dialect);
                let work = (out.helpers_created * 8) as u64;
                engine.compile_work_units += work;
                engine.decisions.push(OptimizationDecision {
                    kind: DecisionKind::OutlineSubBlock,
                    site: module_name.to_owned(),
                    accepted: true,
                    reason: format!("outlined {} helper(s)", out.helpers_created),
                    compile_work_units: work,
                    before_bytes: before.estimated_bytes,
                    after_bytes: after.estimated_bytes,
                    fallback_retained: false,
                    cached: cached_hit,
                });
            }
        }
        *group = block.stmts;
    }
    report.compile_work_units += engine.compile_work_units;
    report.decisions.extend(engine.decisions);
    (reused, helpers)
}
