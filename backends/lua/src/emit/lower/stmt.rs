//! Block statements and local bindings.

use flick_backend_support::tail;
use flick_ir::{Expr as IrExpr, ExprKind as Ir, Param, Pat, Span, Stmt as IrStmt};

use super::super::ast::{Expr, ExprKind, StmtKind};
use super::{Dest, Lowering};
use crate::opt::workers::{is_local_self_tail_loop, pure_prefix};

impl Lowering<'_> {
    pub(super) fn lower_block_stmts(&mut self, stmts: &[IrStmt], result: &IrExpr) {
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
                binder_types,
                value,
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
                self.record_pat_list_types(&Pat::Bind(local.clone()), binder_types);
                self.lower_regular_let_bind(local, value);
            }
            IrStmt::Let {
                pat: Pat::Bind(local),
                binder_types,
                value,
            } => {
                self.record_pat_list_types(&Pat::Bind(local.clone()), binder_types);
                self.lower_regular_let_bind(local, value);
            }
            IrStmt::Let {
                pat,
                binder_types,
                value,
            } => {
                self.record_pat_list_types(pat, binder_types);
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
        if self.is_known_list(value) {
            self.opt.list_locals.insert(local.to_owned());
        }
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
}
