//! Expressions, statements and functions.

use flick_backend_support::loops;
use flick_backend_support::tail;
use flick_ir::{Expr as IrExpr, ExprKind as Ir, Lit, Param, Pat, Span, Stmt as IrStmt};

use super::super::ast::{Block, Expr, ExprKind, Field, Function, LastKind, Stmt, StmtKind, UnOp};
use super::super::names::Namer;
use super::{Dest, Lowering};
use crate::opt::lower_gen::is_strict_list_traversal;
use crate::opt::lower_scalar::ScalarSlots;
use crate::opt::scalarize::span_key;
use crate::opt::workers::{is_local_self_tail_loop, pure_prefix};

impl Lowering<'_> {
    #[allow(clippy::too_many_lines, reason = "exhaustive IR expression dispatch")]
    pub(crate) fn expr(&mut self, e: &IrExpr) -> Expr {
        let span = e.span;
        match &e.kind {
            Ir::Lit(lit) => self.literal(lit, span),
            Ir::Local(local) | Ir::Var(local) => Expr::name(&self.names.local(local), span),
            Ir::Global { module, name, .. } => self.global(module, name, span),
            Ir::Method { dict, name, .. } => self
                .direct_method_expr(dict, name, span)
                .unwrap_or_else(|| self.dict(dict, span).field(name)),
            Ir::Con(c) => self.constructor(c, span),
            Ir::Label(label) => Expr::str(label, span),
            Ir::Dicts(inner, dicts) => {
                if let Ir::Perform { effect, op, stages } = &inner.kind {
                    self.lower_perform(effect, op, stages, dicts, span)
                } else {
                    let f = self.expr(inner);
                    let dicts = dicts.iter().map(|d| self.dict(d, span)).collect();
                    f.call(dicts)
                }
            }
            Ir::Abstract(shown, inner) => self.dictionaries_of(shown, inner, span),
            Ir::App { .. } => self.app(e),
            Ir::Lambda { params, body } => {
                if let Some(hoisted) = self.opt.hoisted.get(&span_key(span)).cloned() {
                    return Expr::name(&hoisted, span);
                }
                self.lambda(params, body, span)
            }
            Ir::Block(stmts, result) => {
                self.lower_block_stmts(stmts, result);
                self.expr(result)
            }
            Ir::If(..) | Ir::Match(..) => {
                let r = self.names.fresh("r");
                self.push(StmtKind::Local(r.clone(), None), span);
                self.to(e, &Dest::Into(r.clone()));
                Expr::name(&r, span)
            }
            Ir::Tuple(items) | Ir::List(items) => {
                let items: Vec<&IrExpr> = items.iter().collect();
                let values = self.ordered(&items);
                Expr::new(
                    ExprKind::Table(values.into_iter().map(Field::Item).collect()),
                    span,
                )
            }
            Ir::Record(fields) | Ir::Dictionary(fields) => self.record(fields, span),
            Ir::Update(base, fields) => self.update(base, fields, span),
            Ir::RecordOverlay(left, right) => self.record_overlay(left, right, span),
            Ir::Field(record, label) => {
                if let Ir::Local(n) | Ir::Var(n) = &record.kind
                    && let Some(ScalarSlots::Record(slots)) = self.opt.scalar_env.get(n)
                    && let Some((_, slot)) = slots.iter().find(|(l, _)| l == &label.label)
                {
                    return Expr::name(slot, span);
                }
                self.expr(record).field(label)
            }
            Ir::Binary(op, lhs, rhs) => self.binary(*op, lhs, rhs, span),
            Ir::Not(inner) => {
                let inner = self.expr(inner);
                Expr::unary(UnOp::Not, inner, span)
            }
            Ir::Unwrap(inner) => self.unwrap(inner, span),
            Ir::Neg(num, inner) => self.neg(*num, inner, span),
            Ir::Ignore(inner) => {
                self.to(inner, &Dest::Drop);
                Self::unit(span)
            }
            Ir::Loop { condition, body } => {
                self.hoist_loop_closures_in(condition);
                self.hoist_loop_closures_in(body);
                self.while_loop(condition, body, span);
                Self::unit(span)
            }
            Ir::ControlLoop {
                id,
                condition,
                body,
                iterable,
            } => {
                if let Some(c) = condition {
                    self.hoist_loop_closures_in(c);
                }
                self.hoist_loop_closures_in(body);
                let lowered =
                    loops::lower(&self.known, id, condition.as_deref(), body, *iterable, span);
                self.expr(&lowered)
            }
            Ir::LoopExit { .. } => self.refuse(
                span,
                "malformed IR: a loop exit outside the loop it leaves".to_owned(),
            ),
            Ir::Perform { effect, op, stages } => self.lower_perform(effect, op, stages, &[], span),
            Ir::ServiceTag(key) => Self::lower_service_tag(key, span),
            Ir::Await(inner) => self.lower_await(inner, span),
            Ir::Task(body) => self.lower_task(body, span),
            Ir::Within(owner, body) => self.lower_within(owner, body, span),
            Ir::ReadOwnerEvidence => Self::lower_read_owner_ev(span),
            Ir::WithOwnerEvidence(ev, body) => self.lower_with_owner_ev(ev, body, span),
            Ir::Handle(handler) => self.lower_handle(handler, span),
            Ir::Lift(inner, lift) => self.lower_lift(inner, lift),
            Ir::Generate {
                strict: true,
                sync: false,
                limit: None,
                body,
            } if is_strict_list_traversal(body) => self.lower_strict_generate(body, span),
            Ir::Generate { .. } | Ir::Each { .. } | Ir::Yield(_) => self.unsupported(
                span,
                "a generator (`for` in a list or a sequence)",
                "generators are not implemented on the Lua target yet",
            ),
        }
    }

    /// Lowers `e`, delivering its value to `dest`: branches deliver theirs
    /// directly, so an `if` in tail position returns from each branch.
    pub(crate) fn to(&mut self, e: &IrExpr, dest: &Dest) {
        if let Dest::Into(name) = dest
            && let Some((sentinel, slots)) = self.opt.scalar_dest.clone()
            && sentinel == *name
        {
            self.deliver_to_scalar(e, &slots);
            return;
        }
        match &e.kind {
            Ir::Block(stmts, result) => {
                self.lower_block_stmts(stmts, result);
                self.to(result, dest);
            }
            Ir::If(c, t, f) => {
                let c = self.expr(c);
                let then = self.within(|g| g.to(t, dest));
                let otherwise = self.within(|g| g.to(f, dest));
                let otherwise = (!otherwise.is_empty()).then_some(otherwise);
                self.push(StmtKind::If(vec![(c, then)], otherwise), e.span);
            }
            Ir::Match(scrutinee, arms) => {
                if let Ir::Local(n) | Ir::Var(n) = &scrutinee.kind
                    && let Some(slots) = self.opt.scalar_env.get(n).cloned()
                {
                    self.scalar_match(&slots, arms, dest, e.span);
                } else {
                    self.match_expr(scrutinee, arms, dest, e.span);
                }
            }
            _ => {
                if matches!(dest, Dest::Return) {
                    if self.try_self_tail_jump(e) {
                        return;
                    }
                    if let Some(shape) = self.opt.mr_return.clone() {
                        self.deliver_multi_return(e, &shape);
                        return;
                    }
                }
                let value = self.expr(e);
                self.deliver(value, dest);
            }
        }
    }

    fn lower_block_stmts(&mut self, stmts: &[IrStmt], result: &IrExpr) {
        for (i, stmt) in stmts.iter().enumerate() {
            if let IrStmt::Fun {
                name,
                rec,
                dicts,
                value,
                ..
            } = stmt
                && self.release
                && dicts.is_empty()
                && let Ir::Lambda { params, body } = &value.kind
                && params.len() >= 2
                && pure_prefix(params)
            {
                let needs_curried =
                    Self::local_fn_needs_curried(name, params.len(), &stmts[i + 1..], result);
                self.local_function_worker(name, *rec, params, body, needs_curried, value.span);
                continue;
            }
            self.stmt(stmt);
        }
    }

    pub(crate) fn stmt(&mut self, stmt: &IrStmt) {
        match stmt {
            IrStmt::Let {
                pat: Pat::Bind(local),
                value,
                ..
            } if self.release => {
                let key = (
                    self.module.to_owned(),
                    self.opt.current_item.clone(),
                    local.clone(),
                );
                if let Some(shape) = self.opt.plan.scalarize.locals.get(&key).cloned() {
                    let slots = self.alloc_scalar_slots(local, &shape, false, value.span);
                    self.deliver_to_scalar(value, &slots);
                    self.opt.scalar_env.insert(local.clone(), slots);
                    return;
                }
                self.lower_regular_let_bind(local, value);
            }
            IrStmt::Let {
                pat: Pat::Bind(local),
                value,
                ..
            } => self.lower_regular_let_bind(local, value),
            IrStmt::Let { pat, value, .. } => {
                let span = value.span;
                if let Ir::Local(n) | Ir::Var(n) = &value.kind
                    && let Some(slots) = self.opt.scalar_env.get(n).cloned()
                {
                    self.scalar_destructure(pat, &slots, span);
                    return;
                }
                let value = self.expr(value);
                let subject = self.subject(value);
                self.destructure(pat, &subject, span);
            }
            IrStmt::Var { name, value, .. } => {
                if self.release {
                    let key = (
                        self.module.to_owned(),
                        self.opt.current_item.clone(),
                        name.clone(),
                    );
                    if let Some(shape) = self.opt.plan.scalarize.locals.get(&key).cloned() {
                        let slots = self.alloc_scalar_slots(name, &shape, true, value.span);
                        self.deliver_to_scalar(value, &slots);
                        self.opt.scalar_env.insert(name.clone(), slots);
                        return;
                    }
                }
                let value = self.expr(value);
                let local = self.names.local(name);
                self.vars.insert(local.as_str().to_owned());
                let span = value.span;
                self.push(StmtKind::Local(local, Some(value)), span);
            }
            IrStmt::Assign(name, value) => {
                if let Some(slots) = self.opt.scalar_env.get(name).cloned() {
                    self.deliver_to_scalar(value, &slots);
                    return;
                }
                let value = self.expr(value);
                let span = value.span;
                let target = Expr::name(&self.names.local(name), span);
                self.push(StmtKind::Assign(target, value), span);
            }
            IrStmt::Fun {
                name,
                rec,
                dicts,
                value,
                ..
            } => self.local_function(name, *rec, dicts, value),
            IrStmt::Expr(e) => self.to(e, &Dest::Drop),
        }
    }

    fn lower_regular_let_bind(&mut self, local: &str, value: &IrExpr) {
        if matches!(value.kind, Ir::If(..) | Ir::Match(..)) {
            let name = self.names.local(local);
            self.push(StmtKind::Local(name.clone(), None), value.span);
            self.to(value, &Dest::Into(name));
        } else {
            let value = self.expr(value);
            let name = self.names.local(local);
            let span = value.span;
            self.push(StmtKind::Local(name, Some(value)), span);
        }
    }

    /// Release local multi-argument function emitted as `local function f__w(a, b)`.
    fn local_function_worker(
        &mut self,
        local: &str,
        rec: bool,
        params: &[Param],
        body: &IrExpr,
        needs_curried: bool,
        span: Span,
    ) {
        let worker_name = self.names.fresh(&format!("{local}_w"));
        if rec {
            self.opt
                .local_workers
                .insert(local.to_owned(), (worker_name.clone(), params.len()));
        }
        let tail_target =
            (rec && is_local_self_tail_loop(local, params, body)).then(|| tail::Target {
                callee: tail::Callee::Local(local.to_owned()),
                dicts: Vec::new(),
            });
        let func = self.uncurried_function(params, body, tail_target, None, span);
        if rec {
            self.push(StmtKind::LocalFunction(worker_name.clone(), func), span);
        } else {
            self.push(
                StmtKind::Local(
                    worker_name.clone(),
                    Some(Expr::new(ExprKind::Function(Box::new(func)), span)),
                ),
                span,
            );
            self.opt
                .local_workers
                .insert(local.to_owned(), (worker_name.clone(), params.len()));
        }
        if needs_curried {
            let curried = self.curried_delegate(Expr::name(&worker_name, span), params.len(), span);
            let curried_name = self.names.local(local);
            self.push(StmtKind::Local(curried_name, Some(curried)), span);
        }
    }

    /// `fun name … = value`: a function sees itself only when `rec`.
    fn local_function(&mut self, local: &str, rec: bool, dicts: &[String], value: &IrExpr) {
        let span = value.span;
        let name = self.names.local(local);
        if self.release
            && rec
            && dicts.is_empty()
            && let Ir::Lambda { params, body } = &value.kind
            && params.len() == 1
            && is_local_self_tail_loop(local, params, body)
        {
            let target = tail::Target {
                callee: tail::Callee::Local(local.to_owned()),
                dicts: Vec::new(),
            };
            let func = self.uncurried_function(params, body, Some(target), None, span);
            self.push(StmtKind::LocalFunction(name, func), span);
            return;
        }
        let value = if dicts.is_empty() {
            self.expr(value)
        } else {
            self.dictionaries_of(dicts, value, span)
        };
        match value.kind {
            ExprKind::Function(f) if rec => self.push(StmtKind::LocalFunction(name, *f), span),
            kind => self.push(StmtKind::Local(name, Some(Expr::new(kind, span))), span),
        }
    }

    /// A function of the dictionaries `shown` around `inner`.
    pub(super) fn dictionaries_of(&mut self, shown: &[String], inner: &IrExpr, span: Span) -> Expr {
        let mark = self.givens.len();
        let mut params = Vec::with_capacity(shown.len());
        for given in shown {
            let name = self.names.fresh("dict");
            self.givens.push((given.clone(), name.clone()));
            params.push(name);
        }
        let body = self.function_body(|g| g.to(inner, &Dest::Return));
        self.givens.truncate(mark);
        Expr::new(
            ExprKind::Function(Box::new(Function { params, body, span })),
            span,
        )
    }

    /// A curried function: one Lua function per stage, the body in the last.
    fn lambda(&mut self, params: &[Param], body: &IrExpr, span: Span) -> Expr {
        let mut heads = Vec::with_capacity(params.len());
        let mut patterns = Vec::new();
        for p in params {
            heads.push(match &p.pat {
                Pat::Bind(local) => self.names.local(local),
                Pat::Wild | Pat::Lit(Lit::Unit) => Namer::unused(),
                pat => {
                    let name = self.names.fresh("p");
                    patterns.push((pat, name.clone()));
                    name
                }
            });
        }
        let body = self.function_body(|g| {
            for (pat, name) in &patterns {
                g.destructure(pat, name, span);
            }
            g.to(body, &Dest::Return);
        });
        let mut heads = heads.into_iter().rev();
        let last = heads.next().unwrap_or_else(Namer::unused);
        let mut f = Function {
            params: vec![last],
            body,
            span,
        };
        for head in heads {
            let mut outer = Block::default();
            outer.end(
                LastKind::Return(Expr::new(ExprKind::Function(Box::new(f)), span)),
                span,
            );
            f = Function {
                params: vec![head],
                body: outer,
                span,
            };
        }
        Expr::new(ExprKind::Function(Box::new(f)), span)
    }

    /// One stage applied: `func(arg)`, a constructor applied to all its fields,
    /// or a release direct worker call.
    fn app(&mut self, e: &IrExpr) -> Expr {
        let Ir::App {
            func,
            arg,
            arg_first,
            ..
        } = &e.kind
        else {
            unreachable!("an application")
        };
        if let Some(built) = self.constructed(e) {
            return built;
        }
        if let Some(called) = self.perform_application(e) {
            return called;
        }
        if let Some(called) = self.host_application(e) {
            return called;
        }
        if let Some(called) = self.worker_application(e) {
            return called;
        }
        let (f, a) = if *arg_first {
            let mut values = self.ordered(&[arg, func]);
            let f = values.pop().expect("two operands");
            let mut a = values.pop().expect("two operands");
            if !self.stable(&a) && !self.stable(&f) {
                a = Expr::name(&self.local("a", a), e.span);
            }
            (f, a)
        } else {
            let mut values = self.ordered(&[func, arg]);
            let a = values.pop().expect("two operands");
            (values.pop().expect("two operands"), a)
        };
        Expr {
            span: e.span,
            ..f.call(vec![a])
        }
    }

    /// `while condition do body end`; the condition is tested at the top of
    /// each iteration, after the statements it needs.
    fn while_loop(&mut self, condition: &IrExpr, body: &IrExpr, span: Span) {
        let (stmts, c) = self.within_value(|g| g.expr(condition));
        let body = self.within(|g| g.to(body, &Dest::Drop));
        if stmts.is_empty() {
            self.push(StmtKind::While(c, body), span);
            return;
        }
        let mut each = stmts;
        let mut stop = Block::default();
        stop.end(LastKind::Break, span);
        each.push(Stmt::new(
            StmtKind::If(vec![(Expr::unary(UnOp::Not, c, span), stop)], None),
            span,
        ));
        each.append(body);
        self.push(
            StmtKind::While(Expr::new(ExprKind::Bool(true), span), each),
            span,
        );
    }
}
