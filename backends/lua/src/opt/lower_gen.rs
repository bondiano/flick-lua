//! Strict list-traversal `Generate`/`Each`/`Yield` lowering, pure loop-invariant
//! closure hoisting emission, and self-tail-loop jump lowering for `flick/lua`
//! (#836, #837).

use flick_backend_support::tail::{self, Calls};
use flick_ir::{Expr as IrExpr, ExprKind as Ir, Lit, Pat, Span, Stmt as IrStmt};

use crate::emit::ast::{BinOp, Block, Expr, ExprKind, LastKind, Name, Stmt, StmtKind, UnOp};
use crate::emit::lower::{Dest, Lowering};
use crate::opt::scalarize::span_key;

/// True when `body` is a valid strict list-traversal body (contains `Each` or
/// `Yield`), so bare malformed `Generate { body: int(1), strict: true }` still
/// triggers the existing `P012` refusal.
pub(crate) fn is_strict_list_traversal(e: &IrExpr) -> bool {
    match &e.kind {
        Ir::Each { .. } | Ir::Yield(_) => true,
        Ir::Block(_, res) => is_strict_list_traversal(res),
        Ir::If(_, t, f) => is_strict_list_traversal(t) || is_strict_list_traversal(f),
        _ => false,
    }
}

impl Lowering<'_> {
    /// Emits hoisted loop-invariant pure closures approved by `opt.scalarize`
    /// right before a loop begins, recording their local names in `self.hoisted`.
    pub(crate) fn hoist_loop_closures_in(&mut self, e: &IrExpr) {
        if !self.release || self.opt.plan.scalarize.hoisted_closures.is_empty() {
            return;
        }
        let mut lambdas = Vec::new();
        self.collect_hoistable_lambdas(e, &mut lambdas);
        for lam in lambdas {
            let key = span_key(lam.span);
            if self.opt.hoisted.contains_key(&key) {
                continue;
            }
            let fn_expr = self.expr(lam);
            let local_name = self.local("fn_h", fn_expr);
            self.opt.hoisted.insert(key, local_name);
        }
    }

    fn collect_hoistable_lambdas<'a>(&self, e: &'a IrExpr, out: &mut Vec<&'a IrExpr>) {
        if matches!(e.kind, Ir::Lambda { .. }) {
            let key = (
                self.module.to_owned(),
                self.opt.current_item.clone(),
                span_key(e.span),
            );
            if self.opt.plan.scalarize.hoisted_closures.contains(&key) {
                out.push(e);
                return;
            }
        }
        e.each_child(&mut |c| self.collect_hoistable_lambdas(c, out));
    }

    /// Lowers a strict pure list traversal `Generate { strict: true, sync: false,
    /// limit: None, body }` into a numeric Lua `for` loop collecting into a fresh
    /// list table (`local out = {}; local n = 0; ...`).
    pub(crate) fn lower_strict_generate(&mut self, body: &IrExpr, span: Span) -> Expr {
        self.hoist_loop_closures_in(body);
        let out = self.local("out", Expr::new(ExprKind::Table(Vec::new()), span));
        let count = self.local("n", Expr::number(0, span));
        let saved = self.opt.collector.replace((out.clone(), count));
        self.lower_gen_stmt(body);
        self.opt.collector = saved;
        Expr::name(&out, span)
    }

    fn lower_gen_stmt(&mut self, e: &IrExpr) {
        let span = e.span;
        match &e.kind {
            Ir::Each {
                stop,
                pat,
                source,
                body,
                ..
            } => {
                let src_val = self.expr(source);
                let src = self.subject(src_val);
                let idx = self.names.fresh("i");
                let elem_expr = Expr::name(&src, span).index(Expr::name(&idx, span));
                let loop_body = self.within(|g| {
                    match pat {
                        Pat::Bind(local) => {
                            let name = g.names.local(local);
                            g.push(StmtKind::Local(name, Some(elem_expr)), span);
                            g.lower_gen_stmt(body);
                        }
                        Pat::Wild | Pat::Lit(Lit::Unit) => {
                            g.lower_gen_stmt(body);
                        }
                        pat => {
                            let elem_local = g.local("el", elem_expr);
                            g.destructure_pub(pat, &elem_local, span);
                            g.lower_gen_stmt(body);
                        }
                    }
                    if let Some(stop_expr) = stop {
                        let cond = g.expr(stop_expr);
                        let mut brk = Block::default();
                        brk.end(LastKind::Break, stop_expr.span);
                        g.push(StmtKind::If(vec![(cond, brk)], None), stop_expr.span);
                    }
                });
                let len = Expr::unary(UnOp::Len, Expr::name(&src, span), span);
                let for_stmt = Stmt::new(
                    StmtKind::For(idx, Expr::number(1, span), len, loop_body),
                    span,
                );
                if let Some(stop_expr) = stop {
                    let cond = self.expr(stop_expr);
                    let mut guarded = Block::default();
                    guarded.push(for_stmt);
                    self.push(
                        StmtKind::If(vec![(Expr::unary(UnOp::Not, cond, span), guarded)], None),
                        span,
                    );
                } else {
                    self.block.push(for_stmt);
                }
            }
            Ir::Yield(value) => {
                let val = self.expr(value);
                let Some((out, count)) = self.opt.collector.clone() else {
                    self.unsupported(
                        span,
                        "a generator (`for` in a list or a sequence)",
                        "yield outside a strict list traversal",
                    );
                    return;
                };
                let inc = Expr::binary(
                    BinOp::Add,
                    Expr::name(&count, span),
                    Expr::number(1, span),
                    span,
                );
                self.push(StmtKind::Assign(Expr::name(&count, span), inc), span);
                let slot = Expr::name(&out, span).index(Expr::name(&count, span));
                self.push(StmtKind::Assign(slot, val), span);
            }
            Ir::If(c, t, f) => {
                let cond = self.expr(c);
                let then = self.within(|g| g.lower_gen_stmt(t));
                let otherwise = self.within(|g| g.lower_gen_stmt(f));
                let otherwise = (!otherwise.is_empty()).then_some(otherwise);
                self.push(StmtKind::If(vec![(cond, then)], otherwise), span);
            }
            Ir::Block(stmts, res) => {
                for s in stmts {
                    self.stmt(s);
                }
                self.lower_gen_stmt(res);
            }
            Ir::Lit(Lit::Unit) => {}
            _ => self.to(e, &Dest::Drop),
        }
    }

    /// If `self.tail_loop` is active and `e` is a self-tail-call, emits
    /// parallel parameter updates + `break` (re-entering the `while true`
    /// loop) and returns `true`.
    pub(crate) fn try_self_tail_jump(&mut self, e: &IrExpr) -> bool {
        let Some(ctx) = self.opt.tail_loop.clone() else {
            return false;
        };
        let members = [(ctx.target.clone(), ctx.arity)];
        let Some((_, args)) = tail::self_call(e, &members, Calls::Pure) else {
            return false;
        };
        let span = e.span;
        let mut updates: Vec<(Name, Expr)> = Vec::new();
        let mut eval_args: Vec<&IrExpr> = Vec::new();
        let mut eval_targets: Vec<Name> = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            if tail::passed_on(&args, &ctx.binds, i) {
                continue;
            }
            eval_args.push(*arg);
            eval_targets.push(ctx.params[i].clone());
        }
        let values = self.ordered(&eval_args);
        if values.len() > 1 {
            for (target, val) in eval_targets.into_iter().zip(values) {
                let tmp = self.local("t", val);
                updates.push((target, Expr::name(&tmp, span)));
            }
        } else {
            updates = eval_targets.into_iter().zip(values).collect();
        }
        for (target, val) in updates {
            self.push(StmtKind::Assign(Expr::name(&target, span), val), span);
        }
        self.block.end(LastKind::Break, span);
        true
    }

    /// True if `name` is referenced anywhere inside `stmts`/`result` outside a
    /// saturated pure-prefix call of arity `arity`.
    pub(crate) fn local_fn_needs_curried(
        name: &str,
        arity: usize,
        stmts: &[IrStmt],
        result: &IrExpr,
    ) -> bool {
        let mut needed = false;
        for s in stmts {
            match s {
                IrStmt::Let { value, .. }
                | IrStmt::Var { value, .. }
                | IrStmt::Assign(_, value)
                | IrStmt::Expr(value)
                | IrStmt::Fun { value, .. } => {
                    check_local_non_saturated(value, name, arity, &mut needed);
                }
            }
        }
        check_local_non_saturated(result, name, arity, &mut needed);
        needed
    }
}

fn check_local_non_saturated(e: &IrExpr, name: &str, arity: usize, needed: &mut bool) {
    if *needed {
        return;
    }
    let mut head = e;
    let mut n = 0;
    while let Ir::App {
        func,
        arg_first: false,
        ..
    } = &head.kind
    {
        head = func;
        n += 1;
    }
    if let Ir::Local(l) = &head.kind
        && l == name
    {
        if n != arity {
            *needed = true;
            return;
        }
        let mut node = e;
        while let Ir::App { func, arg, .. } = &node.kind {
            check_local_non_saturated(arg, name, arity, needed);
            node = func;
        }
        return;
    }
    e.each_child(&mut |c| check_local_non_saturated(c, name, arity, needed));
}
