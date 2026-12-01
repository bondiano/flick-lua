//! Iterable `Ir::Each` traversal and `List` source classification.
//!
//! `Each` (both inside `Generate` and standalone from imperative `for … do`
//! loops) uses a direct numeric `for i = 1, #src do` when `source` is known to
//! be a `List`, and `K.seqOpen(src)` otherwise (which iterates both `Seq` and
//! `List`), skipping elements that refutable patterns reject and honoring
//! `stop` guards before starting and after each step.

use flick_ir::{
    BinOp as IrBinOp, Expr as IrExpr, ExprKind as Ir, IrType, Lang, Lit, Pat, Span, TypeRef,
};

use super::super::ast::{BinOp, Block, Expr, ExprKind, LastKind, Name, Stmt, StmtKind, UnOp};
use super::super::names::KERNEL;
use super::ops::kernel_call;
use super::pattern::{Place, Sink};
use super::{Dest, GenTarget, Lowering};

impl Lowering<'_> {
    /// Lowers `Ir::Each` over either a known `List` or an arbitrary `Seq`/`Iterable`.
    pub(super) fn lower_each(
        &mut self,
        pat: &Pat,
        binder_types: &[(String, TypeRef)],
        source: &IrExpr,
        body: &IrExpr,
        stop: Option<&IrExpr>,
        span: Span,
    ) {
        self.hoist_loop_closures_in(source);
        if let Some(s) = stop {
            self.hoist_loop_closures_in(s);
        }
        self.hoist_loop_closures_in(body);
        self.record_pat_list_types(pat, binder_types);

        let is_list = self.is_known_list(source);
        let src_val = self.expr(source);
        let src = self.subject(src_val);

        if let Some(stop_expr) = stop {
            let pre_cond = self.expr(stop_expr);
            let guarded = self.within(|g| {
                g.emit_each_loop(&src, is_list, pat, body, Some(stop_expr), span);
            });
            self.push(
                StmtKind::If(
                    vec![(Expr::unary(UnOp::Not, pre_cond, span), guarded)],
                    None,
                ),
                span,
            );
        } else {
            self.emit_each_loop(&src, is_list, pat, body, None, span);
        }
    }

    fn emit_each_loop(
        &mut self,
        src: &Name,
        is_list: bool,
        pat: &Pat,
        body: &IrExpr,
        stop: Option<&IrExpr>,
        span: Span,
    ) {
        if is_list {
            let idx = self.names.fresh("i");
            let elem_expr = Expr::name(src, span).index(Expr::name(&idx, span));
            let loop_body = self.within(|g| {
                match pat {
                    Pat::Bind(local) => {
                        let name = g.names.local(local);
                        g.push(StmtKind::Local(name, Some(elem_expr)), span);
                        g.to(body, &Dest::Drop);
                    }
                    Pat::Wild | Pat::Lit(Lit::Unit) => {
                        g.to(body, &Dest::Drop);
                    }
                    _ => {
                        let el = g.local("el", elem_expr);
                        let mut checks = Vec::new();
                        g.checks(pat, &Place::Value(Expr::name(&el, span)), span, &mut checks);
                        g.emit_checks(&checks, Sink::Declare, span, &mut |g| {
                            g.to(body, &Dest::Drop);
                        });
                    }
                }
                g.emit_each_post_step(stop, span);
            });
            let len = Expr::unary(UnOp::Len, Expr::name(src, span), span);
            self.block.push(Stmt::new(
                StmtKind::For(idx, Expr::number(1, span), len, loop_body),
                span,
            ));
            return;
        }

        let next_fn = self.local(
            "next",
            kernel_call("seqOpen", vec![Expr::name(src, span)], span),
        );
        let while_body = self.within(|g| {
            let pull = Expr::name(&next_fn, span).call(Vec::new());
            let done = Expr::name(&Name::new(KERNEL.to_owned()), span).field("seqDone");
            match pat {
                Pat::Bind(local) => {
                    let var = g.names.local(local);
                    g.push(StmtKind::Local(var.clone(), Some(pull)), span);
                    let mut brk = Block::default();
                    brk.end(LastKind::Break, span);
                    let is_done = Expr::binary(BinOp::Eq, Expr::name(&var, span), done, span);
                    g.push(StmtKind::If(vec![(is_done, brk)], None), span);
                    g.to(body, &Dest::Drop);
                }
                Pat::Wild | Pat::Lit(Lit::Unit) => {
                    let el = g.local("el", pull);
                    let mut brk = Block::default();
                    brk.end(LastKind::Break, span);
                    let is_done = Expr::binary(BinOp::Eq, Expr::name(&el, span), done, span);
                    g.push(StmtKind::If(vec![(is_done, brk)], None), span);
                    g.to(body, &Dest::Drop);
                }
                _ => {
                    let el = g.local("el", pull);
                    let mut brk = Block::default();
                    brk.end(LastKind::Break, span);
                    let is_done = Expr::binary(BinOp::Eq, Expr::name(&el, span), done, span);
                    g.push(StmtKind::If(vec![(is_done, brk)], None), span);
                    let mut checks = Vec::new();
                    g.checks(pat, &Place::Value(Expr::name(&el, span)), span, &mut checks);
                    g.emit_checks(&checks, Sink::Declare, span, &mut |g| {
                        g.to(body, &Dest::Drop);
                    });
                }
            }
            g.emit_each_post_step(stop, span);
        });
        self.push(
            StmtKind::While(Expr::new(ExprKind::Bool(true), span), while_body),
            span,
        );
    }

    fn emit_each_post_step(&mut self, stop: Option<&IrExpr>, span: Span) {
        if let Some(GenTarget::Strict {
            count,
            limit: Some(lim),
            ..
        }) = &self.opt.gen_target
        {
            let reached = Expr::binary(
                BinOp::Ge,
                Expr::name(count, span),
                Expr::name(lim, span),
                span,
            );
            let mut brk = Block::default();
            brk.end(LastKind::Break, span);
            self.push(StmtKind::If(vec![(reached, brk)], None), span);
        }
        if let Some(stop_expr) = stop {
            let cond = self.expr(stop_expr);
            let mut brk = Block::default();
            brk.end(LastKind::Break, stop_expr.span);
            self.push(StmtKind::If(vec![(cond, brk)], None), stop_expr.span);
        }
    }

    /// Records any pattern-bound IR locals whose declared type is `List`.
    pub(super) fn record_pat_list_types(&mut self, _pat: &Pat, binder_types: &[(String, TypeRef)]) {
        for (name, ty) in binder_types {
            if self.is_list_type(ty) {
                self.opt.list_locals.insert(name.clone());
            }
        }
    }

    /// Whether `ty` unfolds to the built-in `List` type.
    pub(super) fn is_list_type(&self, ty: &IrType) -> bool {
        self.is_list_type_bounded(ty, 16)
    }

    fn is_list_type_bounded(&self, ty: &IrType, rem: usize) -> bool {
        if rem == 0 {
            return false;
        }
        match ty {
            IrType::Named { module, name, .. } => {
                if self.known.is(Lang::List, module, name) {
                    return true;
                }
                let Some(decl) = self.types.get(&(module.as_str(), name.as_str())) else {
                    return false;
                };
                let Some(alias) = decl.alias.as_deref() else {
                    return false;
                };
                self.is_list_type_bounded(alias, rem - 1)
            }
            _ => false,
        }
    }

    /// Whether `e` is statically known to evaluate to a dense `List` table.
    pub(super) fn is_known_list(&self, e: &IrExpr) -> bool {
        match &e.kind {
            Ir::List(_)
            | Ir::Generate { strict: true, .. }
            | Ir::Binary(IrBinOp::ListConcat, ..) => return true,
            Ir::Local(name) if self.opt.list_locals.contains(name) => return true,
            _ => {}
        }
        e.ty.as_deref().is_some_and(|ty| self.is_list_type(ty))
    }
}
