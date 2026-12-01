//! Generator and comprehension lowering (`Ir::Generate`, `Ir::Yield`).
//!
//! - Strict comprehensions (`[for …]`, `strict: true`) run inline in the
//!   current block and collect yielded elements into a dense 1-indexed Lua
//!   table (`local out = {}; local n = 0; …`), preserving `?` early returns and
//!   avoiding closure or coroutine allocation. When `limit: Some(max_expr)` is
//!   present, `max_expr` is evaluated once, clamped at `<= 0` to `{}`, and
//!   checked so loops and post-yield statements stop immediately at `limit`.
//! - Lazy sequences (`for { … } yield e`, `strict: false`) produce a
//!   restartable `Seq` (`{ _seq = open }`) compatible with `lists.lua`:
//!   single-source pure comprehensions use the zero-coroutine `K.seqStep`
//!   pull-closure path, while general comprehensions (nested `Each`, `stop`
//!   guards, multiple `Yield`s, `Match` spines, or `sync: true` service-context
//!   capture) use `K.seqGen`.

use flick_ir::{Expr as IrExpr, ExprKind as Ir, Lit, Pat, Span, Stmt as IrStmt};

use super::super::ast::{BinOp, Expr, ExprKind, Function, LastKind, Name, StmtKind};
use super::super::names::{KERNEL, Namer};
use super::ops::kernel_call;
use super::pattern::{Place, Sink};
use super::{Dest, Lowering};

/// Active destination for `Ir::Yield` inside an enclosing `Ir::Generate`.
#[derive(Debug, Clone)]
pub(crate) enum GenTarget {
    /// Strict `[for …]` collecting into `out` with count `count` and optional `limit`.
    Strict {
        out: Name,
        count: Name,
        limit: Option<Name>,
    },
    /// Single-source lazy `K.seqStep` pull callback returning yielded values directly.
    StepReturn,
    /// General lazy `K.seqGen` coroutine body invoking `yield_fn(value)`.
    Coroutine { yield_fn: Name },
}

impl Lowering<'_> {
    /// Lowers `Ir::Generate { strict, sync, limit, body }`.
    pub(super) fn lower_generate(
        &mut self,
        strict: bool,
        sync: bool,
        limit: Option<&IrExpr>,
        body: &IrExpr,
        span: Span,
    ) -> Expr {
        if strict {
            self.lower_strict_generate(limit, body, span)
        } else {
            self.lower_lazy_generate(sync, limit, body, span)
        }
    }

    fn lower_strict_generate(&mut self, limit: Option<&IrExpr>, body: &IrExpr, span: Span) -> Expr {
        if let Some(l) = limit {
            self.hoist_loop_closures_in(l);
        }
        self.hoist_loop_closures_in(body);
        if limit.is_none() && matches!(body.kind, Ir::Lit(Lit::Unit)) {
            return Expr::new(ExprKind::Table(Vec::new()), span);
        }
        let out = self.local("out", Expr::new(ExprKind::Table(Vec::new()), span));
        match limit {
            None => {
                let count = self.local("n", Expr::number(0, span));
                let saved = self.opt.gen_target.replace(GenTarget::Strict {
                    out: out.clone(),
                    count,
                    limit: None,
                });
                self.to(body, &Dest::Drop);
                self.opt.gen_target = saved;
            }
            Some(limit_expr) => {
                if let Ir::Lit(Lit::Int(k)) = &limit_expr.kind {
                    if *k <= 0 {
                        return Expr::name(&out, span);
                    }
                    let k_usize = usize::try_from(*k).expect("positive i32 fits in usize");
                    let lim = self.local("lim", Expr::number(k_usize, limit_expr.span));
                    let count = self.local("n", Expr::number(0, span));
                    let saved = self.opt.gen_target.replace(GenTarget::Strict {
                        out: out.clone(),
                        count,
                        limit: Some(lim),
                    });
                    self.to(body, &Dest::Drop);
                    self.opt.gen_target = saved;
                } else {
                    let raw_lim = self.expr(limit_expr);
                    let trunc = kernel_call("seqTrunc", vec![raw_lim], limit_expr.span);
                    let lim = self.local("lim", trunc);
                    let pos_cond = Expr::binary(
                        BinOp::Gt,
                        Expr::name(&lim, limit_expr.span),
                        Expr::number(0, limit_expr.span),
                        limit_expr.span,
                    );
                    let guarded = self.within(|g| {
                        let count = g.local("n", Expr::number(0, span));
                        let saved = g.opt.gen_target.replace(GenTarget::Strict {
                            out: out.clone(),
                            count,
                            limit: Some(lim.clone()),
                        });
                        g.to(body, &Dest::Drop);
                        g.opt.gen_target = saved;
                    });
                    self.push(StmtKind::If(vec![(pos_cond, guarded)], None), span);
                }
            }
        }
        Expr::name(&out, span)
    }

    fn lower_lazy_generate(
        &mut self,
        sync: bool,
        limit: Option<&IrExpr>,
        body: &IrExpr,
        span: Span,
    ) -> Expr {
        let limit_arg = limit.map(|l| {
            self.hoist_loop_closures_in(l);
            let val = self.expr(l);
            if self.stable(&val) {
                val
            } else {
                let lim = self.local("lim", val);
                Expr::name(&lim, l.span)
            }
        });
        self.hoist_loop_closures_in(body);

        if !sync
            && let Ir::Each {
                stop: None,
                pat,
                binder_types,
                source,
                body: inner,
            } = &body.kind
            && is_step_chain(inner)
        {
            self.record_pat_list_types(pat, binder_types);
            let open_src = self.thunk_returning(source, source.span);
            let (param_name, bind_pat) = match pat {
                Pat::Bind(local) => (self.names.local(local), false),
                Pat::Wild | Pat::Lit(Lit::Unit) => (Namer::unused(), false),
                _ => (self.names.fresh("el"), true),
            };
            let step_body = self.function_body(|g| {
                g.opt.gen_target = Some(GenTarget::StepReturn);
                if bind_pat {
                    let mut checks = Vec::new();
                    g.checks(
                        pat,
                        &Place::Value(Expr::name(&param_name, span)),
                        span,
                        &mut checks,
                    );
                    g.emit_checks(&checks, Sink::Declare, span, &mut |g| {
                        g.lower_step_chain(inner);
                    });
                } else {
                    g.lower_step_chain(inner);
                }
                let skip = Expr::name(&Name::new(KERNEL.to_owned()), span).field("seqSkip");
                g.block.end(LastKind::Return(skip), span);
            });
            let step_fn = Expr::new(
                ExprKind::Function(Box::new(Function {
                    params: vec![param_name],
                    body: step_body,
                    span,
                })),
                span,
            );
            let mut args = vec![open_src, step_fn];
            if let Some(lim) = limit_arg {
                args.push(lim);
            }
            return kernel_call("seqStep", args, span);
        }

        let yield_fn = self.names.fresh("yield");
        let gen_body = self.function_body(|g| {
            g.opt.gen_target = Some(GenTarget::Coroutine {
                yield_fn: yield_fn.clone(),
            });
            g.to(body, &Dest::Drop);
        });
        let gen_fn = Expr::new(
            ExprKind::Function(Box::new(Function {
                params: vec![yield_fn],
                body: gen_body,
                span,
            })),
            span,
        );
        let mut args = vec![gen_fn];
        if sync {
            args.push(limit_arg.unwrap_or_else(|| Expr::new(ExprKind::Nil, span)));
            args.push(Expr::new(ExprKind::Bool(true), span));
        } else if let Some(lim) = limit_arg {
            args.push(lim);
        }
        kernel_call("seqGen", args, span)
    }

    fn lower_step_chain(&mut self, e: &IrExpr) {
        match &e.kind {
            Ir::Yield(val) => self.to(val, &Dest::Return),
            Ir::If(cond, then_b, _) => {
                let c = self.expr(cond);
                let then = self.within(|g| g.lower_step_chain(then_b));
                self.push(StmtKind::If(vec![(c, then)], None), e.span);
            }
            Ir::Block(stmts, res) => {
                self.lower_block_stmts(stmts, res);
                self.lower_step_chain(res);
            }
            _ => unreachable!("validated by is_step_chain"),
        }
    }

    /// Lowers `Ir::Yield(value)` into the active [`GenTarget`], refusing bare
    /// yields outside any generator.
    pub(super) fn lower_yield(&mut self, value: &IrExpr, in_value_pos: bool, span: Span) {
        match self.opt.gen_target.clone() {
            Some(GenTarget::Strict { out, count, limit }) => {
                if in_value_pos && let Some(lim) = limit {
                    let room = Expr::binary(
                        BinOp::Lt,
                        Expr::name(&count, span),
                        Expr::name(&lim, span),
                        span,
                    );
                    let guarded = self.within(|g| {
                        let val = g.expr(value);
                        g.emit_strict_push(&out, &count, val, span);
                    });
                    self.push(StmtKind::If(vec![(room, guarded)], None), span);
                } else {
                    let val = self.expr(value);
                    self.emit_strict_push(&out, &count, val, span);
                }
            }
            Some(GenTarget::StepReturn) => self.to(value, &Dest::Return),
            Some(GenTarget::Coroutine { yield_fn }) => {
                let val = self.expr(value);
                let call = Expr::name(&yield_fn, span).call(vec![val]);
                self.push(StmtKind::Call(call), span);
            }
            None => {
                self.refuse(
                    span,
                    "malformed IR: a yield outside the generator it yields from".to_owned(),
                );
            }
        }
    }

    fn emit_strict_push(&mut self, out: &Name, count: &Name, val: Expr, span: Span) {
        let inc = Expr::binary(
            BinOp::Add,
            Expr::name(count, span),
            Expr::number(1, span),
            span,
        );
        self.push(StmtKind::Assign(Expr::name(count, span), inc), span);
        let slot = Expr::name(out, span).index(Expr::name(count, span));
        self.push(StmtKind::Assign(slot, val), span);
    }

    /// Lowers a `Block(stmts, res)` in `Dest::Drop` when a strict `limit` is
    /// active, guarding statements after any statement that may yield so
    /// side effects stop immediately once `count >= lim`.
    pub(super) fn lower_limited_drop_block(
        &mut self,
        stmts: &[IrStmt],
        res: &IrExpr,
        count: &Name,
        lim: &Name,
    ) {
        for (i, stmt) in stmts.iter().enumerate() {
            self.stmt(stmt);
            if stmt_has_own_yield(stmt) {
                let rest = &stmts[i + 1..];
                if !rest.is_empty() || !matches!(res.kind, Ir::Lit(Lit::Unit)) {
                    let cond = Expr::binary(
                        BinOp::Lt,
                        Expr::name(count, res.span),
                        Expr::name(lim, res.span),
                        res.span,
                    );
                    let guarded =
                        self.within(|g| g.lower_limited_drop_block(rest, res, count, lim));
                    if !guarded.is_empty() {
                        self.push(StmtKind::If(vec![(cond, guarded)], None), res.span);
                    }
                }
                return;
            }
        }
        self.to(res, &Dest::Drop);
    }
}

fn is_step_chain(e: &IrExpr) -> bool {
    match &e.kind {
        Ir::Yield(val) => !has_own_yield_or_unwrap(val),
        Ir::If(cond, then_b, else_b) => {
            !has_own_yield_or_unwrap(cond)
                && matches!(else_b.kind, Ir::Lit(Lit::Unit))
                && is_step_chain(then_b)
        }
        Ir::Block(stmts, res) => {
            stmts.iter().all(|s| match s {
                IrStmt::Let { value, .. } | IrStmt::Fun { value, .. } => {
                    !has_own_yield_or_unwrap(value)
                }
                _ => false,
            }) && is_step_chain(res)
        }
        _ => false,
    }
}

fn has_own_yield_or_unwrap(e: &IrExpr) -> bool {
    match &e.kind {
        Ir::Yield(_) | Ir::Unwrap(_) | Ir::Each { .. } => true,
        Ir::Generate { .. } | Ir::Lambda { .. } | Ir::Task(_) => false,
        _ => {
            let mut found = false;
            e.each_child(&mut |c| found |= has_own_yield_or_unwrap(c));
            found
        }
    }
}

fn expr_has_own_yield(e: &IrExpr) -> bool {
    match &e.kind {
        Ir::Yield(_) => true,
        Ir::Generate { .. } | Ir::Lambda { .. } | Ir::Task(_) => false,
        _ => {
            let mut found = false;
            e.each_child(&mut |c| found |= expr_has_own_yield(c));
            found
        }
    }
}

fn stmt_has_own_yield(stmt: &IrStmt) -> bool {
    match stmt {
        IrStmt::Let { value, .. }
        | IrStmt::Var { value, .. }
        | IrStmt::Assign(_, value)
        | IrStmt::Expr(value) => expr_has_own_yield(value),
        IrStmt::Fun { .. } => false,
    }
}
