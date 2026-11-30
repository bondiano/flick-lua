//! Safe sub-block outlining and multi-chunk module partitioning for Lua VM-limit
//! protection.
//!
//! Guards enforced before outlining any statement slice:
//! - No escaping `return` or `break` crossing the outlined boundary;
//! - No `Raw` Lua statements or expressions;
//! - No caller-sensitive FFI, combat-guarded calls, error/taint primitives, or
//!   kernel control/scope/finalizer primitives;
//! - No mutation of outer locals and no parameterizing outer locals mutated
//!   elsewhere in the function, preserving captured mutable bindings & closures.

mod partition;

use std::collections::BTreeSet;
use std::mem;

use flick_ffi::ffi::observations::CombatPolicy;
use flick_ir::{Binding, ItemKind, Program};

use super::ast::{Block, Expr, ExprKind, Field, Function, LastKind, Name, Stmt, StmtKind};
use super::limits;
use super::liveness::{
    analyze_function, collect_free_in_expr, collect_free_in_stmt, for_each_child_expr,
};
use super::names::{KERNEL, MODULE, NAMESPACE};
use crate::observations::LuaObservations;
use crate::profiles::Dialect;

pub(crate) use partition::partition_module_chunks;

const MAX_OUTLINE_PARAMS: usize = 24;
const MAX_OUTLINE_ROUNDS: usize = 16;
const OUTLINE_LOCAL_TRIGGER: usize = 170;
const OUTLINE_REG_MARGIN: usize = 24;

const FRAME_SENSITIVE_GLOBALS: &[&str] = &[
    "pcall",
    "xpcall",
    "error",
    "assert",
    "setfenv",
    "getfenv",
    "debugstack",
    "debug",
    "coroutine",
];

const SENSITIVE_KERNEL_FIELDS: &[&str] = &[
    "handle",
    "handle_sync",
    "handle_control",
    "perform",
    "scope",
    "scope_run",
    "defer",
    "finalizer",
    "yield",
    "resume",
    "run_task",
    "await",
    "raise",
    "fail",
    "throw",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GuardDecline {
    CapturedMutableGuard,
    StageOrFinalizerGuard,
    CallerSensitiveGuard,
    RawLuaGuard,
    ControlFlowEscape,
    ArityOrLiveOutLimit,
    PreambleGuard,
}

impl GuardDecline {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::CapturedMutableGuard => "captured-mutable-guard",
            Self::StageOrFinalizerGuard => "stage-or-finalizer-guard",
            Self::CallerSensitiveGuard => "caller-sensitive-guard",
            Self::RawLuaGuard => "raw-lua-guard",
            Self::ControlFlowEscape => "control-flow-escape",
            Self::ArityOrLiveOutLimit => "arity-or-live-out-limit",
            Self::PreambleGuard => "module-preamble-guard",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct OutlineGuards {
    pub blocked_globals: BTreeSet<String>,
    pub blocked_module_items: BTreeSet<String>,
}

impl OutlineGuards {
    pub(crate) fn from_program(program: &Program, module_idx: usize) -> Self {
        let mut guards = Self::default();
        guards
            .blocked_globals
            .extend(FRAME_SENSITIVE_GLOBALS.iter().map(|&g| g.to_owned()));
        for (mi, module) in program.modules.iter().enumerate() {
            for item in &module.items {
                if let ItemKind::Foreign(f) = &item.kind {
                    let obs = LuaObservations::parse(f);
                    if obs.is_caller_sensitive() || obs.combat != CombatPolicy::None {
                        if let Binding::Global { name } = &f.binding {
                            let root = name.split('.').next().unwrap_or(name);
                            guards.blocked_globals.insert(root.to_owned());
                            guards.blocked_globals.insert(name.clone());
                        }
                        if mi == module_idx {
                            guards.blocked_module_items.insert(f.name.clone());
                        }
                    }
                }
            }
        }
        guards
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct OutlineOutcome {
    pub helpers_created: usize,
    pub declines: Vec<(String, GuardDecline)>,
}

struct SliceCandidate {
    start: usize,
    end: usize,
    params: Vec<String>,
    live_out: Option<String>,
}

struct Outliner<'a> {
    dialect: &'static Dialect,
    guards: &'a OutlineGuards,
    counter: usize,
    outcome: OutlineOutcome,
}

pub(crate) fn outline_chunk(
    chunk: &mut Block,
    dialect: &'static Dialect,
    guards: &OutlineGuards,
) -> OutlineOutcome {
    let mut ctx = Outliner {
        dialect,
        guards,
        counter: 0,
        outcome: OutlineOutcome::default(),
    };
    let mut rewritten = Vec::with_capacity(chunk.stmts.len());
    for mut stmt in mem::take(&mut chunk.stmts) {
        let mut hoisted = Vec::new();
        ctx.stmt_fns(&mut stmt, &mut hoisted);
        rewritten.extend(hoisted);
        rewritten.push(stmt);
    }
    chunk.stmts = rewritten;
    ctx.outcome
}

impl Outliner<'_> {
    fn stmt_fns(&mut self, stmt: &mut Stmt, hoisted: &mut Vec<Stmt>) {
        match &mut stmt.kind {
            StmtKind::Assign(_, val) | StmtKind::Local(_, Some(val)) => {
                self.expr_fns(val, hoisted);
            }
            StmtKind::LocalFunction(_, func) => self.outline_fn(func, hoisted),
            StmtKind::Do(block) => {
                for s in &mut block.stmts {
                    self.stmt_fns(s, hoisted);
                }
            }
            StmtKind::If(arms, other) => {
                for (_, block) in arms {
                    for s in &mut block.stmts {
                        self.stmt_fns(s, hoisted);
                    }
                }
                if let Some(block) = other {
                    for s in &mut block.stmts {
                        self.stmt_fns(s, hoisted);
                    }
                }
            }
            _ => {}
        }
    }

    fn expr_fns(&mut self, expr: &mut Expr, hoisted: &mut Vec<Stmt>) {
        match &mut expr.kind {
            ExprKind::Function(func) => self.outline_fn(func, hoisted),
            ExprKind::Call(callee, args, _) => {
                self.expr_fns(callee, hoisted);
                for arg in args {
                    self.expr_fns(arg, hoisted);
                }
            }
            ExprKind::Table(fields) => {
                for field in fields {
                    match field {
                        Field::Item(val) => self.expr_fns(val, hoisted),
                        Field::Pair(key, val) => {
                            self.expr_fns(key, hoisted);
                            self.expr_fns(val, hoisted);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn needs_outlining(&self, func: &Function) -> bool {
        let info = analyze_function(&func.params, &func.body);
        if info.peak_lexical_locals > OUTLINE_LOCAL_TRIGGER.min(self.dialect.max_locals)
            || info.declared_locals > self.dialect.max_locals.saturating_sub(OUTLINE_REG_MARGIN)
        {
            return true;
        }
        let probe = Block {
            stmts: vec![Stmt::new(
                StmtKind::LocalFunction(Name::new("_probe".to_owned()), func.clone()),
                func.span,
            )],
            last: None,
        };
        !limits::check(&probe, func.span, self.dialect).is_empty()
    }

    fn outline_fn(&mut self, func: &mut Function, hoisted: &mut Vec<Stmt>) {
        if !self.needs_outlining(func) {
            return;
        }
        if analyze_function(&func.params, &func.body).has_raw {
            self.outcome
                .declines
                .push(("function".to_owned(), GuardDecline::RawLuaGuard));
            return;
        }
        for _ in 0..MAX_OUTLINE_ROUNDS {
            if !self.needs_outlining(func) {
                break;
            }
            let info = analyze_function(&func.params, &func.body);
            let Some(cand) =
                self.find_slice(&func.body, &func.params, &info.mutated, &info.captured)
            else {
                break;
            };
            self.apply_outline(&mut func.body, cand, hoisted);
        }
    }

    fn record_decline(&mut self, start: usize, end: usize, reason: GuardDecline) {
        if self.outcome.declines.len() < 16 {
            self.outcome
                .declines
                .push((format!("stmts[{start}..{end}]"), reason));
        }
    }

    fn find_slice(
        &mut self,
        body: &Block,
        params: &[Name],
        fn_mutated: &BTreeSet<String>,
        fn_captured: &BTreeSet<String>,
    ) -> Option<SliceCandidate> {
        let n = body.stmts.len();
        if n < 4 {
            return None;
        }
        let slice_len = (n / 2).clamp(4, 48);
        for start in (0..n).step_by((slice_len / 2).max(1)) {
            let end = (start + slice_len).min(n);
            if end - start < 3 {
                continue;
            }
            match self.check_candidate(body, params, start, end, fn_mutated, fn_captured) {
                Ok(Some(cand)) => return Some(cand),
                Ok(None) => {}
                Err(reason) => self.record_decline(start, end, reason),
            }
        }
        None
    }

    fn check_candidate(
        &self,
        body: &Block,
        params: &[Name],
        start: usize,
        end: usize,
        fn_mutated: &BTreeSet<String>,
        fn_captured: &BTreeSet<String>,
    ) -> Result<Option<SliceCandidate>, GuardDecline> {
        let slice = &body.stmts[start..end];
        for s in slice {
            check_stmt(s, self.guards, false)?;
        }
        let mut outer: BTreeSet<String> = params.iter().map(|p| p.as_str().to_owned()).collect();
        for s in &body.stmts[..start] {
            collect_decls(s, &mut outer);
        }
        let (mut bound, mut reads, mut writes, mut raw) =
            (Vec::new(), BTreeSet::new(), BTreeSet::new(), false);
        for s in slice {
            collect_free_in_stmt(s, &mut bound, &mut reads, &mut writes, &mut raw);
        }
        if raw {
            return Err(GuardDecline::RawLuaGuard);
        }
        if writes.iter().any(|w| outer.contains(w))
            || reads
                .iter()
                .any(|r| outer.contains(r) && fn_mutated.contains(r))
        {
            return Err(GuardDecline::CapturedMutableGuard);
        }
        let slice_params: Vec<String> = reads
            .into_iter()
            .filter(|r| outer.contains(r) && !matches!(r.as_str(), MODULE | NAMESPACE | KERNEL))
            .collect();
        if slice_params.len() > MAX_OUTLINE_PARAMS
            || slice_params.len() + self.dialect.call_slots + 2 >= self.dialect.max_registers
        {
            return Err(GuardDecline::ArityOrLiveOutLimit);
        }
        let mut decls = BTreeSet::new();
        for s in slice {
            collect_decls(s, &mut decls);
        }
        let (mut tb, mut tr, mut tw, mut traw) =
            (Vec::new(), BTreeSet::new(), BTreeSet::new(), false);
        for s in &body.stmts[end..] {
            collect_free_in_stmt(s, &mut tb, &mut tr, &mut tw, &mut traw);
        }
        if let Some(LastKind::Return(expr)) = body.last.as_ref().map(|l| &l.kind) {
            collect_free_in_expr(expr, &mut tb, &mut tr, &mut tw, &mut traw);
        }
        let live_outs: Vec<String> = decls
            .iter()
            .filter(|d| tr.contains(*d) || tw.contains(*d))
            .cloned()
            .collect();
        if live_outs.len() > 1 {
            return Err(GuardDecline::ArityOrLiveOutLimit);
        }
        if live_outs
            .first()
            .is_some_and(|o| fn_captured.contains(o) && fn_mutated.contains(o))
        {
            return Err(GuardDecline::CapturedMutableGuard);
        }
        if decls.len() <= live_outs.len() + 1 {
            return Ok(None);
        }
        Ok(Some(SliceCandidate {
            start,
            end,
            params: slice_params,
            live_out: live_outs.into_iter().next(),
        }))
    }

    fn apply_outline(&mut self, body: &mut Block, cand: SliceCandidate, hoisted: &mut Vec<Stmt>) {
        self.counter += 1;
        let span = body.stmts[cand.start].span;
        let mut helper_body = Block {
            stmts: body.stmts.drain(cand.start..cand.end).collect(),
            last: None,
        };
        if let Some(ref out_name) = cand.live_out {
            helper_body.end(
                LastKind::Return(Expr::name(&Name::new(out_name.clone()), span)),
                span,
            );
        }
        let helper_fn = Function {
            params: cand.params.iter().map(|p| Name::new(p.clone())).collect(),
            body: helper_body,
            span,
        };
        let target = Expr::name(&Name::new(MODULE.to_owned()), span)
            .field(&format!("__flick_ol_{}", self.counter));
        hoisted.push(Stmt::new(
            StmtKind::Assign(
                target.clone(),
                Expr::new(ExprKind::Function(Box::new(helper_fn)), span),
            ),
            span,
        ));
        let args = cand
            .params
            .iter()
            .map(|p| Expr::name(&Name::new(p.clone()), span))
            .collect();
        let call = target.call(args);
        body.stmts.insert(
            cand.start,
            match cand.live_out {
                Some(out) => Stmt::new(StmtKind::Local(Name::new(out), Some(call)), span),
                None => Stmt::new(StmtKind::Call(call), span),
            },
        );
        self.outcome.helpers_created += 1;
    }
}

fn collect_decls(stmt: &Stmt, out: &mut BTreeSet<String>) {
    match &stmt.kind {
        StmtKind::Args(names) => out.extend(names.iter().map(|n| n.as_str().to_owned())),
        StmtKind::Local(n, _) | StmtKind::LocalFunction(n, _) => {
            out.insert(n.as_str().to_owned());
        }
        _ => {}
    }
}

fn check_stmt(stmt: &Stmt, guards: &OutlineGuards, in_loop: bool) -> Result<(), GuardDecline> {
    match &stmt.kind {
        StmtKind::Raw(_) => Err(GuardDecline::RawLuaGuard),
        StmtKind::Args(_) => Err(GuardDecline::ControlFlowEscape),
        StmtKind::Local(_, Some(e)) | StmtKind::Call(e) => check_expr(e, guards),
        StmtKind::Assign(t, v) => {
            check_expr(t, guards)?;
            check_expr(v, guards)
        }
        StmtKind::Do(b) => check_block(b, guards, in_loop),
        StmtKind::While(c, b) | StmtKind::Repeat(b, c) => {
            check_expr(c, guards)?;
            check_block(b, guards, true)
        }
        StmtKind::If(arms, other) => {
            for (c, b) in arms {
                check_expr(c, guards)?;
                check_block(b, guards, in_loop)?;
            }
            other
                .as_ref()
                .map_or(Ok(()), |b| check_block(b, guards, in_loop))
        }
        StmtKind::For(_, s, e, b) => {
            check_expr(s, guards)?;
            check_expr(e, guards)?;
            check_block(b, guards, true)
        }
        StmtKind::Pairs(_, _, t, b) => {
            check_expr(t, guards)?;
            check_block(b, guards, true)
        }
        StmtKind::Local(_, None) | StmtKind::LocalFunction(..) => Ok(()),
    }
}

fn check_block(block: &Block, guards: &OutlineGuards, in_loop: bool) -> Result<(), GuardDecline> {
    for stmt in &block.stmts {
        check_stmt(stmt, guards, in_loop)?;
    }
    match block.last.as_ref().map(|l| &l.kind) {
        Some(LastKind::Return(_) | LastKind::ReturnNone) => Err(GuardDecline::ControlFlowEscape),
        Some(LastKind::Break) if !in_loop => Err(GuardDecline::ControlFlowEscape),
        _ => Ok(()),
    }
}

fn check_expr(expr: &Expr, guards: &OutlineGuards) -> Result<(), GuardDecline> {
    match &expr.kind {
        ExprKind::Raw(_) => return Err(GuardDecline::RawLuaGuard),
        ExprKind::Name(n) if guards.blocked_globals.contains(n.as_str()) => {
            return Err(GuardDecline::CallerSensitiveGuard);
        }
        ExprKind::Index(obj, key) => {
            if let (ExprKind::Name(base), ExprKind::Str(field)) = (&obj.kind, &key.kind) {
                if base.as_str() == KERNEL && SENSITIVE_KERNEL_FIELDS.contains(&field.as_str()) {
                    return Err(GuardDecline::StageOrFinalizerGuard);
                }
                if (base.as_str() == MODULE && guards.blocked_module_items.contains(field.as_str()))
                    || guards
                        .blocked_globals
                        .contains(&format!("{}.{field}", base.as_str()))
                {
                    return Err(GuardDecline::CallerSensitiveGuard);
                }
            }
        }
        ExprKind::Function(_) => return Ok(()),
        _ => {}
    }
    let mut err = Ok(());
    for_each_child_expr(expr, &mut |child| {
        if err.is_ok() {
            err = check_expr(child, guards);
        }
    });
    err
}
