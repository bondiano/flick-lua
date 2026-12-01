//! Runtime IR lowering: cold tasks, `await`, effect operations (`Perform`),
//! service tags, proved-synchronous vs `control` handlers (`Handle`), lexical
//! owner evidence (`Within`, `ReadOwnerEvidence`, `WithOwnerEvidence`), and
//! stage `Lift`.

use flick_ir::{
    Arm, Dict, Expr as IrExpr, ExprKind as Ir, Handler, Lift, OpArm, OpClass, Span, Stage,
    operation_arity,
};

use super::super::ast::{Expr, ExprKind, Field, Function, LastKind, Name};
use super::super::names::KERNEL;
use super::ops::kernel_call;
use super::{Dest, Lowering};

impl Lowering<'_> {
    /// Cold task construction: `K.rt_task(function() return <body> end)`.
    /// Never memoizes or evaluates eagerly; each `await` executes fresh.
    pub(super) fn lower_task(&mut self, body: &IrExpr, span: Span) -> Expr {
        let thunk = self.thunk_returning(body, span);
        kernel_call("rt_task", vec![thunk], span)
    }

    /// Executes a task in the live dynamic context and lexical owner.
    pub(super) fn lower_await(&mut self, inner: &IrExpr, span: Span) -> Expr {
        let task = self.expr(inner);
        kernel_call("rt_await", vec![task], span)
    }

    /// Interned service tag (`K.rt_service("Module.Service")`).
    pub(super) fn lower_service_tag(key: &str, span: Span) -> Expr {
        kernel_call("rt_service", vec![Expr::str(key, span)], span)
    }

    /// First-class unapplied `E.op` (or 0-arity direct perform).
    pub(super) fn lower_perform(
        &mut self,
        effect: &str,
        op: &str,
        stages: &[Stage],
        dicts: &[Dict],
        span: Span,
    ) -> Expr {
        let tag = Self::lower_service_tag(effect, span);
        let arity = operation_arity(stages);
        let dicts_expr = self.dicts_table(dicts, span);
        if arity == 0 {
            let empty = Expr::new(ExprKind::Table(Vec::new()), span);
            return kernel_call(
                "rt_perform",
                vec![tag, Expr::str(op, span), dicts_expr, empty],
                span,
            );
        }
        let mut args = vec![tag, Expr::str(op, span), Expr::number(arity, span)];
        if !dicts.is_empty() {
            args.push(dicts_expr);
        }
        kernel_call("rt_perform_fn", args, span)
    }

    /// Direct applied `E.op a1 ... aN` without intermediate curried closures.
    pub(super) fn perform_application(&mut self, e: &IrExpr) -> Option<Expr> {
        let mut args = Vec::new();
        let mut head = e;
        while let Ir::App {
            func,
            arg,
            arg_first: false,
            ..
        } = &head.kind
        {
            args.push(&**arg);
            head = func;
        }
        let (head, dicts) = match &head.kind {
            Ir::Dicts(inner, dicts) => (&**inner, dicts.as_slice()),
            _ => (head, &[][..]),
        };
        let Ir::Perform { effect, op, stages } = &head.kind else {
            return None;
        };
        let arity = operation_arity(stages);
        if arity == 0 || args.len() != arity {
            return None;
        }
        args.reverse();
        let values = self.ordered(&args);
        let tag = Self::lower_service_tag(effect, e.span);
        let dicts_expr = self.dicts_table(dicts, e.span);
        let args_table = Expr::new(
            ExprKind::Table(values.into_iter().map(Field::Item).collect()),
            e.span,
        );
        Some(kernel_call(
            "rt_perform",
            vec![tag, Expr::str(op, e.span), dicts_expr, args_table],
            e.span,
        ))
    }

    /// Lowers a `Handler` (`try ... with` or `provide S impl`).
    ///
    /// Uses `SyncAnalysis::is_proved_sync_handler` to choose `K.rt_handle_sync`
    /// (zero coroutine allocation, pooled context frames) whenever the handler
    /// has no `OpClass::Control` arm and its body cannot suspend; otherwise
    /// emits `K.rt_handle_control` (one-shot delimited continuation coroutine).
    pub(super) fn lower_handle(&mut self, handler: &Handler, span: Span) -> Expr {
        let installs = self.handler_installs(handler, span);
        let body_fn = self.thunk_returning(&handler.body, span);
        let ret_fn = match &handler.ret {
            Some(ret) => self.expr(ret),
            None => Expr::new(ExprKind::Nil, span),
        };
        let err_fn = self.error_handler_fn(&handler.errors, span);
        let helper = if self.sync.is_proved_sync_handler(handler) {
            "rt_handle_sync"
        } else {
            "rt_handle_control"
        };
        kernel_call(helper, vec![installs, body_fn, ret_fn, err_fn], span)
    }

    /// `within owner { body }`: switches the active lexical owner for `body`.
    pub(super) fn lower_within(&mut self, owner: &str, body: &IrExpr, span: Span) -> Expr {
        let owner_expr = Expr::name(&self.names.local(owner), span);
        let thunk = self.thunk_returning(body, span);
        kernel_call("rt_within", vec![owner_expr, thunk], span)
    }

    /// Reads inert lexical owner evidence at execution time (never hoisted).
    pub(super) fn lower_read_owner_ev(span: Span) -> Expr {
        kernel_call("rt_read_owner_ev", Vec::new(), span)
    }

    /// Evaluates `ev` under previous evidence, then runs `body` with `ev`.
    pub(super) fn lower_with_owner_ev(&mut self, ev: &IrExpr, body: &IrExpr, span: Span) -> Expr {
        let ev_expr = self.expr(ev);
        let thunk = self.thunk_returning(body, span);
        kernel_call("rt_with_owner_ev", vec![ev_expr, thunk], span)
    }

    /// Pure/Sync/Runtime functions share the same Lua calling convention, so
    /// stage lifting is a zero-cost identity.
    pub(super) fn lower_lift(&mut self, inner: &IrExpr, _lift: &Lift) -> Expr {
        self.expr(inner)
    }

    fn handler_installs(&mut self, handler: &Handler, span: Span) -> Expr {
        if handler.effects.is_empty() {
            return Expr::new(ExprKind::Nil, span);
        }
        let mut entries = Vec::with_capacity(handler.effects.len());
        for handled in &handler.effects {
            let tag = Self::lower_service_tag(&handled.effect, span);
            let mut ops = Vec::with_capacity(handled.operations.len());
            for op in &handled.operations {
                let desc = self.op_descriptor(op, span);
                ops.push(Field::Pair(Expr::str(&op.name, span), desc));
            }
            let entry = Expr::new(
                ExprKind::Table(vec![
                    Field::Item(tag),
                    Field::Item(Expr::new(ExprKind::Table(ops), span)),
                    Field::Item(Expr::new(ExprKind::Bool(true), span)),
                ]),
                span,
            );
            entries.push(Field::Item(entry));
        }
        Expr::new(ExprKind::Table(entries), span)
    }

    fn op_descriptor(&mut self, op: &OpArm, span: Span) -> Expr {
        let class = match op.class {
            OpClass::Tail => "tail",
            OpClass::Abort => "abort",
            OpClass::Control => "control",
        };
        let func = self.expr(&op.function);
        Expr::new(
            ExprKind::Table(vec![
                Field::Pair(Expr::str("class", span), Expr::str(class, span)),
                Field::Pair(Expr::str("fn", span), func),
            ]),
            span,
        )
    }

    fn error_handler_fn(&mut self, arms: &[Arm], span: Span) -> Expr {
        if arms.is_empty() {
            return Expr::new(ExprKind::Nil, span);
        }
        let err = self.names.fresh("err");
        let body = self.function_body(|g| {
            for arm in arms {
                g.arm(&err, arm, &Dest::Return, span);
            }
            let unmatched = Expr::name(&Name::new(KERNEL.to_owned()), span).field("rt_unmatched");
            g.block.end(LastKind::Return(unmatched), span);
        });
        Expr::new(
            ExprKind::Function(Box::new(Function {
                params: vec![err],
                body,
                span,
            })),
            span,
        )
    }

    fn dicts_table(&mut self, dicts: &[Dict], span: Span) -> Expr {
        if dicts.is_empty() {
            return Expr::new(ExprKind::Nil, span);
        }
        let items = dicts
            .iter()
            .map(|d| Field::Item(self.dict(d, span)))
            .collect();
        Expr::new(ExprKind::Table(items), span)
    }

    pub(super) fn thunk_returning(&mut self, expr: &IrExpr, span: Span) -> Expr {
        let body = self.function_body(|g| g.to(expr, &Dest::Return));
        Expr::new(
            ExprKind::Function(Box::new(Function {
                params: Vec::new(),
                body,
                span,
            })),
            span,
        )
    }
}
