//! Transitive synchronous, control, failure, and environment-observation
//! analysis over Flick IR for the Lua backend.
//!
//! Proves when a handler or function cannot suspend or invoke a `control`
//! continuation so Lua codegen can emit direct synchronous execution
//! (`K.rt_handle_sync` with pooled context frames and zero coroutine
//! allocation) while preserving cold tasks, handler lookup across `provide`,
//! LIFO scopes, cancellation, failures, and reentrancy.

use std::collections::{BTreeMap, BTreeSet};

use flick_ir::{
    Binding, Expr, ExprKind, Foreign, ForeignMode, Handler, ItemKind, OpClass, Program, Stage, Stmt,
};

use crate::kernel::Table;
use crate::reach::Reached;

/// Transitive execution summary for an IR expression or callable item,
/// packed as bitflags (`SUSPEND`, `CONTROL`, `FAIL`, `ENV`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EffectBehavior(u8);

impl EffectBehavior {
    const SUSPEND: u8 = 1 << 0;
    const CONTROL: u8 = 1 << 1;
    const FAIL: u8 = 1 << 2;
    const ENV: u8 = 1 << 3;

    pub(crate) const fn may_suspend(self) -> bool {
        self.0 & Self::SUSPEND != 0
    }

    #[cfg(test)]
    pub(crate) const fn may_control(self) -> bool {
        self.0 & Self::CONTROL != 0
    }

    #[cfg(test)]
    pub(crate) const fn observes_env(self) -> bool {
        self.0 & Self::ENV != 0
    }

    pub(crate) const fn with(self, flag: u8) -> Self {
        Self(self.0 | flag)
    }

    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(crate) fn join(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// True when execution is proved never to suspend or capture continuations.
    #[cfg(test)]
    pub(crate) const fn is_proved_sync(self) -> bool {
        self.0 & (Self::SUSPEND | Self::CONTROL) == 0
    }
}

/// Whole-program fixed-point analysis of transitive effect behaviors.
#[derive(Debug, Clone)]
pub(crate) struct SyncAnalysis {
    /// Every `(effect, op)` handled by at least one `OpClass::Control` arm.
    control_ops: BTreeSet<(String, String)>,
    /// True if any suspending foreign/kernel binding exists in the program.
    has_suspending_def: bool,
    /// Transitive callable/awaitable behavior per `(module, item)`.
    items: BTreeMap<(String, String), EffectBehavior>,
}

impl SyncAnalysis {
    /// Computes the fixed-point transitive effect summary for `program`.
    #[cfg(test)]
    pub(crate) fn analyze(program: &Program, kernel: &Table<'_>) -> Self {
        Self::analyze_reached(program, kernel, None)
    }

    /// Computes the fixed-point transitive effect summary over `program`,
    /// scoping `control_ops` and `has_suspending_def` to `reached` items when
    /// provided so unreached stdlib suspending definitions never poison
    /// proved-synchronous higher-order callers.
    pub(crate) fn analyze_reached(
        program: &Program,
        kernel: &Table<'_>,
        reached: Option<&Reached>,
    ) -> Self {
        let mut analysis = Self {
            control_ops: BTreeSet::new(),
            has_suspending_def: false,
            items: BTreeMap::new(),
        };
        analysis.seed(program, kernel, reached);
        analysis.solve(program);
        analysis
    }

    /// Transitive behavior of calling or awaiting `(module, name)`.
    pub(crate) fn item_behavior(&self, module: &str, name: &str) -> EffectBehavior {
        self.items
            .get(&(module.to_owned(), name.to_owned()))
            .copied()
            .unwrap_or_default()
    }

    /// True when `handler` can execute directly on `K.rt_handle_sync` without
    /// allocating a coroutine or fiber (no `OpClass::Control` arm and its body
    /// does not transitively suspend).
    pub(crate) fn is_proved_sync_handler(&self, handler: &Handler) -> bool {
        let has_control_arm = handler
            .effects
            .iter()
            .flat_map(|e| &e.operations)
            .any(|op| op.class == OpClass::Control);
        !has_control_arm && !self.expr_behavior(&handler.body).may_suspend()
    }

    /// True when awaiting `task_expr` may suspend asynchronously.
    pub(crate) fn may_suspend_await(&self, task_expr: &Expr) -> bool {
        self.task_behavior(task_expr).may_suspend()
    }

    /// Behavior of evaluating `expr` immediately (cold `Task` and `Lambda`
    /// construction do not execute their bodies yet).
    pub(crate) fn expr_behavior(&self, expr: &Expr) -> EffectBehavior {
        let mut out = EffectBehavior::default();
        match &expr.kind {
            ExprKind::Lit(_)
            | ExprKind::Local(_)
            | ExprKind::Var(_)
            | ExprKind::Global { .. }
            | ExprKind::Con(_)
            | ExprKind::ServiceTag(_)
            | ExprKind::Label(_)
            | ExprKind::Method { .. }
            | ExprKind::LoopExit { .. }
            | ExprKind::Lambda { .. }
            | ExprKind::Task(_) => {}
            ExprKind::ReadOwnerEvidence => {
                out = out.with(EffectBehavior::ENV);
            }
            ExprKind::Perform { effect, op, .. } => {
                out = out.with(EffectBehavior::ENV | EffectBehavior::FAIL);
                if self.control_ops.contains(&(effect.clone(), op.clone())) {
                    out = out.with(EffectBehavior::CONTROL);
                }
            }
            ExprKind::Await(inner) => {
                out.join(self.task_behavior(inner));
            }
            ExprKind::Within(_, body) => {
                out = out.with(EffectBehavior::ENV);
                out.join(self.expr_behavior(body));
            }
            ExprKind::WithOwnerEvidence(ev, body) => {
                out = out.with(EffectBehavior::ENV);
                out.join(self.expr_behavior(ev));
                out.join(self.expr_behavior(body));
            }
            ExprKind::Handle(h) => {
                out.join(self.handler_behavior(h));
            }
            ExprKind::App {
                func, arg, stage, ..
            } => {
                out.join(self.expr_behavior(func));
                out.join(self.expr_behavior(arg));
                if *stage != Stage::Pure {
                    out.join(self.callee_behavior(func));
                }
            }
            ExprKind::Generate {
                strict,
                sync,
                limit,
                body,
            } => {
                if let Some(lim) = limit {
                    out.join(self.expr_behavior(lim));
                }
                if *sync {
                    out = out.with(EffectBehavior::ENV);
                }
                if *strict {
                    out.join(self.expr_behavior(body));
                }
            }
            ExprKind::Block(stmts, result) => {
                for stmt in stmts {
                    out.join(self.stmt_behavior(stmt));
                }
                out.join(self.expr_behavior(result));
            }
            ExprKind::Abstract(_, inner)
            | ExprKind::Dicts(inner, _)
            | ExprKind::Lift(inner, _)
            | ExprKind::Not(inner)
            | ExprKind::Neg(_, inner)
            | ExprKind::Unwrap(inner)
            | ExprKind::Ignore(inner)
            | ExprKind::Field(inner, _)
            | ExprKind::Yield(inner) => {
                out.join(self.expr_behavior(inner));
            }
            _ => {
                expr.each_child(&mut |child| out.join(self.expr_behavior(child)));
            }
        }
        out
    }

    fn seed(&mut self, program: &Program, kernel: &Table<'_>, reached: Option<&Reached>) {
        for (mi, module) in program.modules.iter().enumerate() {
            let m = module.name.as_str();
            for (ii, item) in module.items.iter().enumerate() {
                let active = reached.is_none_or(|r| r.contains_key(&(mi, ii)));
                if active {
                    item.each_body(&mut |body| self.collect_control_ops(body));
                }
                if let ItemKind::Foreign(f) = &item.kind {
                    let b = foreign_behavior(f, kernel);
                    if active && b.may_suspend() {
                        self.has_suspending_def = true;
                    }
                    self.items.insert((m.to_owned(), f.name.clone()), b);
                }
            }
        }
    }

    fn collect_control_ops(&mut self, expr: &Expr) {
        if let ExprKind::Handle(h) = &expr.kind {
            for handled in &h.effects {
                for op in &handled.operations {
                    if op.class == OpClass::Control {
                        self.control_ops
                            .insert((handled.effect.clone(), op.name.clone()));
                    }
                }
            }
        }
        expr.each_child(&mut |child| self.collect_control_ops(child));
    }

    fn solve(&mut self, program: &Program) {
        loop {
            let mut changed = false;
            for module in &program.modules {
                let m = module.name.as_str();
                for item in &module.items {
                    if let ItemKind::Value { name, body, .. } = &item.kind {
                        let next = self.callable_behavior(body);
                        let key = (m.to_owned(), name.clone());
                        let prev = self.items.get(&key).copied().unwrap_or_default();
                        let merged = prev.union(next);
                        if merged != prev {
                            self.items.insert(key, merged);
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Summarizes the behavior of an item's definition when called or awaited.
    fn callable_behavior(&self, expr: &Expr) -> EffectBehavior {
        match &expr.kind {
            ExprKind::Lambda { body, .. }
            | ExprKind::Abstract(_, body)
            | ExprKind::Task(body)
            | ExprKind::Lift(body, _) => self.callable_behavior(body),
            _ => self.expr_behavior(expr),
        }
    }

    fn stmt_behavior(&self, stmt: &Stmt) -> EffectBehavior {
        match stmt {
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::Assign(_, value)
            | Stmt::Expr(value) => self.expr_behavior(value),
            Stmt::Fun { .. } => EffectBehavior::default(),
        }
    }

    fn handler_behavior(&self, handler: &Handler) -> EffectBehavior {
        let mut out = self.expr_behavior(&handler.body);
        if let Some(ret) = &handler.ret {
            out.join(self.callable_behavior(ret));
        }
        for arm in &handler.errors {
            if let Some(guard) = &arm.guard {
                out.join(self.expr_behavior(guard));
            }
            out.join(self.expr_behavior(&arm.body));
        }
        for handled in &handler.effects {
            for op in &handled.operations {
                if op.class == OpClass::Control {
                    out = out.with(EffectBehavior::CONTROL);
                }
                out.join(self.callable_behavior(&op.function));
            }
        }
        out
    }

    /// Behavior of running the task produced by `task_expr`.
    fn task_behavior(&self, task_expr: &Expr) -> EffectBehavior {
        let mut out = self.expr_behavior(task_expr);
        match &task_expr.kind {
            ExprKind::Task(body) => {
                out.join(self.expr_behavior(body));
            }
            ExprKind::Global { module, name, .. } => {
                if let Some(&b) = self.items.get(&(module.clone(), name.clone())) {
                    out.join(b);
                }
            }
            ExprKind::Dicts(inner, _) | ExprKind::Lift(inner, _) => {
                out.join(self.task_behavior(inner));
            }
            _ => {
                // Unknown task value (e.g. higher-order parameter or call result):
                // conservative fallback preserves handlers, failures, and suspension.
                out = out.with(EffectBehavior::ENV | EffectBehavior::FAIL);
                if !self.control_ops.is_empty() {
                    out = out.with(EffectBehavior::CONTROL);
                }
                if self.has_suspending_def {
                    out = out.with(EffectBehavior::SUSPEND);
                }
            }
        }
        out
    }

    /// Behavior of invoking `callee` at a non-pure stage.
    fn callee_behavior(&self, callee: &Expr) -> EffectBehavior {
        let mut head = callee;
        while let ExprKind::App { func, .. } | ExprKind::Dicts(func, _) | ExprKind::Lift(func, _) =
            &head.kind
        {
            head = func;
        }
        match &head.kind {
            ExprKind::Global { module, name, .. } => self
                .items
                .get(&(module.clone(), name.clone()))
                .copied()
                .unwrap_or_default(),
            ExprKind::Perform { effect, op, .. } => {
                let mut b =
                    EffectBehavior::default().with(EffectBehavior::ENV | EffectBehavior::FAIL);
                if self.control_ops.contains(&(effect.clone(), op.clone())) {
                    b = b.with(EffectBehavior::CONTROL);
                }
                b
            }
            ExprKind::Lambda { body, .. } => self.callable_behavior(body),
            _ => {
                let mut b =
                    EffectBehavior::default().with(EffectBehavior::ENV | EffectBehavior::FAIL);
                if !self.control_ops.is_empty() {
                    b = b.with(EffectBehavior::CONTROL);
                }
                if self.has_suspending_def {
                    b = b.with(EffectBehavior::SUSPEND);
                }
                b
            }
        }
    }
}

fn foreign_behavior(foreign: &Foreign, kernel: &Table<'_>) -> EffectBehavior {
    let susp = EffectBehavior::default()
        .with(EffectBehavior::SUSPEND | EffectBehavior::FAIL | EffectBehavior::ENV);
    if foreign.mode == ForeignMode::Async {
        return susp;
    }
    if let Binding::Module { from, name } = &foreign.binding
        && from.starts_with("flick:")
        && kernel.row(from, name).is_some_and(|r| r.suspends)
    {
        return susp;
    }
    match foreign.mode {
        ForeignMode::Pure => EffectBehavior::default(),
        ForeignMode::Sync | ForeignMode::Effect | ForeignMode::Async => {
            EffectBehavior::default().with(EffectBehavior::FAIL | EffectBehavior::ENV)
        }
    }
}
