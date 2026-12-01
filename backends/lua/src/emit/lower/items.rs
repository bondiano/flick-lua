//! Top-level items, each the assignment of its value to the module's table.
//!
//! In release mode, eligible multi-argument functions also emit uncurried
//! workers (`M.f__w`), eligible functions returning non-escaping shapes emit
//! multi-return workers (`M.f__mr`), self-tail-recursive workers emit flat
//! `while true do` loops, and canonical instances emit direct method entries
//! (`M.__dm_<inst>__<method>`).

use crate::observations::CallerContext;
use flick_backend_support::names::instance;
use flick_backend_support::tail;
use flick_ir::{
    Expr as IrExpr, ExprKind as Ir, InstanceInfo, ItemKind, Lit, Param, Pat, Span, default_method,
};

use super::super::ast::{
    BinOp, Block, Expr, ExprKind, Field, Function, LastKind, Name, Stmt, StmtKind,
};
use super::super::names::Namer;
use super::pattern::Sink;
use super::{Dest, Lowering};
use crate::opt::lower_scalar::TailLoopCtx;
use crate::opt::{DirectMethodInfo, MultiReturnSpec, ScalarizeShape, WorkerInfo};

impl Lowering<'_> {
    /// The statements that define an item; those its value needs are in a
    /// `do` block of their own, so the chunk's locals stay few.
    pub(super) fn item_kind(&mut self, kind: &ItemKind, span: Span) {
        let block = self.within(|g| g.definition(kind, span));
        let has_local = block
            .stmts
            .iter()
            .any(|s| !matches!(s.kind, StmtKind::Assign(..)));
        if block.stmts.len() > 1 && has_local {
            self.push(StmtKind::Do(block), span);
        } else {
            self.inline(block);
        }
    }

    fn definition(&mut self, kind: &ItemKind, span: Span) {
        match kind {
            ItemKind::Value {
                name, dicts, body, ..
            } => self.define_value(name, dicts, body, span),
            ItemKind::Destructure { pattern, body, .. } => {
                let value = self.expr(body);
                let subject = self.subject(value);
                self.destructure_to(pattern, Expr::name(&subject, span), Sink::Module, span);
            }
            ItemKind::Constructor(c) => {
                let value = self.constructor(c, span);
                self.define(&c.name, value, span);
            }
            ItemKind::Instance { info, methods } => self.instance(info, methods, span),
            ItemKind::Foreign(f) => match self.host_function(self.module, f) {
                Ok(host) => {
                    // `caller intrinsic` bindings emit directly at saturated call sites
                    // with no module-level wrapper function.
                    if host.obs.caller != CallerContext::Intrinsic {
                        let value = self.host_value(&host, span);
                        self.define(&f.name, value, span);
                    }
                }
                Err(why) => {
                    let what = format!("the foreign function `{}.{}`", self.module, f.name);
                    self.unsupported(span, &what, why);
                }
            },
            ItemKind::Service { name, key } => {
                let tag = Self::lower_service_tag(key, span);
                self.define(name, tag, span);
            }
        }
    }

    fn define_value(&mut self, name: &str, dicts: &[String], body: &IrExpr, span: Span) {
        if self.release && dicts.is_empty() {
            let key = (self.module.to_owned(), name.to_owned());
            let mr_spec = self.opt.plan.scalarize.multi_returns.get(&key).cloned();
            let worker = self.opt.plan.workers.workers.get(&key).cloned();
            let unary_tail = self.opt.plan.workers.unary_tail_loops.contains(&key);

            if let Some(spec) = mr_spec {
                self.emit_multi_return_worker(&spec, body, span);
            }
            if let Some(worker) = worker {
                self.emit_top_worker(name, &worker, body, span);
                return;
            }
            if unary_tail
                && let Ir::Lambda {
                    params,
                    body: inner,
                } = &body.kind
            {
                let target = tail::target(self.module, name);
                let f = self.uncurried_function(params, inner, Some(target), None, span);
                self.define(name, Expr::new(ExprKind::Function(Box::new(f)), span), span);
                return;
            }
        }
        let value = if dicts.is_empty() {
            self.expr(body)
        } else {
            self.dictionaries_of(dicts, body, span)
        };
        self.define(name, value, span);
    }

    /// Emits `M.<name>__w = function(p1, p2, ...) ... end` and, when needed,
    /// the curried delegate `M.<name> = function(p1) return function(p2) return M.<name>__w(p1, p2) end end`.
    fn emit_top_worker(&mut self, name: &str, worker: &WorkerInfo, body: &IrExpr, span: Span) {
        let Ir::Lambda {
            params,
            body: inner,
        } = &body.kind
        else {
            let value = self.expr(body);
            self.define(name, value, span);
            return;
        };
        let tail_target = worker
            .self_tail_loop
            .then(|| tail::target(self.module, name));
        let func = self.uncurried_function(params, inner, tail_target, None, span);
        self.define(
            &worker.worker_field,
            Expr::new(ExprKind::Function(Box::new(func)), span),
            span,
        );
        if worker.needs_curried {
            let target_expr = self.table(self.module, span).field(&worker.worker_field);
            let curried = self.curried_delegate(target_expr, worker.arity, span);
            self.define(name, curried, span);
        }
    }

    /// Emits `M.<name>__mr = function(p1, ...) ... end` returning scalarized
    /// multiple Lua values without constructing an intermediate table.
    fn emit_multi_return_worker(&mut self, spec: &MultiReturnSpec, body: &IrExpr, span: Span) {
        let Ir::Lambda {
            params,
            body: inner,
        } = &body.kind
        else {
            return;
        };
        let func = self.uncurried_function(params, inner, None, Some(spec.shape.clone()), span);
        self.define(
            &spec.mr_field,
            Expr::new(ExprKind::Function(Box::new(func)), span),
            span,
        );
    }

    /// Builds an uncurried Lua `Function` taking all `params` at once,
    /// optionally wrapped in a self-tail-loop or multi-return delivery mode.
    pub(super) fn uncurried_function(
        &mut self,
        params: &[Param],
        body: &IrExpr,
        tail_target: Option<tail::Target>,
        mr_shape: Option<ScalarizeShape>,
        span: Span,
    ) -> Function {
        let mut heads = Vec::with_capacity(params.len());
        let mut patterns = Vec::new();
        for p in params {
            self.record_pat_list_types(&p.pat, &p.binder_types);
            if let (Pat::Bind(local), Some(ty)) = (&p.pat, p.ty.as_deref())
                && self.is_list_type(ty)
            {
                self.opt.list_locals.insert(local.clone());
            }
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
            g.opt.mr_return = mr_shape;
            if let Some(target) = tail_target {
                let binds = tail::binds(params);
                g.opt.tail_loop = Some(TailLoopCtx {
                    target,
                    arity: params.len(),
                    params: heads.clone(),
                    binds,
                });
                let iter_body = g.within(|g| {
                    for (pat, name) in &patterns {
                        g.destructure(pat, name, span);
                    }
                    g.to(body, &Dest::Return);
                });
                let mut outer = Block::default();
                outer.push(Stmt::new(
                    StmtKind::Repeat(iter_body, Expr::new(ExprKind::Bool(true), span)),
                    span,
                ));
                g.push(
                    StmtKind::While(Expr::new(ExprKind::Bool(true), span), outer),
                    span,
                );
            } else {
                for (pat, name) in &patterns {
                    g.destructure(pat, name, span);
                }
                g.to(body, &Dest::Return);
            }
        });
        Function {
            params: heads,
            body,
            span,
        }
    }

    /// Builds a curried wrapper `function(a1) return function(a2) return callee(a1, a2) end end`.
    pub(super) fn curried_delegate(&mut self, callee: Expr, arity: usize, span: Span) -> Expr {
        let args: Vec<Name> = (0..arity).map(|_| self.names.fresh("a")).collect();
        let call = callee.call(args.iter().map(|n| Expr::name(n, span)).collect());
        let mut iter = args.into_iter().rev();
        let last = iter.next().unwrap_or_else(Namer::unused);
        let mut body = Block::default();
        body.end(LastKind::Return(call), span);
        let mut f = Function {
            params: vec![last],
            body,
            span,
        };
        for param in iter {
            let mut outer = Block::default();
            outer.end(
                LastKind::Return(Expr::new(ExprKind::Function(Box::new(f)), span)),
                span,
            );
            f = Function {
                params: vec![param],
                body: outer,
                span,
            };
        }
        Expr::new(ExprKind::Function(Box::new(f)), span)
    }

    /// `M.name = value`.
    fn define(&mut self, name: &str, value: Expr, span: Span) {
        let target = self.table(self.module, span).field(name);
        self.push(StmtKind::Assign(target, value), span);
    }

    /// An instance's dictionary; with a context, a function of the
    /// context's dictionaries that builds it. In release mode, eligible
    /// canonical instances also emit direct method entries (`M.__dm_*`).
    fn instance(&mut self, info: &InstanceInfo, methods: &[(String, IrExpr)], span: Span) {
        if methods.is_empty() && info.derived.is_some() {
            let what = format!("the derived instance `{}`", info.name);
            self.unsupported(
                span,
                &what,
                "the Lua runtime that derives it is not implemented",
            );
            return;
        }
        if self.release {
            self.emit_direct_instance_methods(info, methods, span);
        }
        let value = if info.context.is_empty() {
            self.dictionary(info, methods, span)
        } else {
            let mark = self.givens.len();
            let mut params = Vec::with_capacity(info.context.len());
            for given in &info.context {
                let name = self.names.fresh("dict");
                self.givens.push((given.clone(), name.clone()));
                params.push(name);
            }
            let body = self.function_body(|g| {
                let dict = g.dictionary(info, methods, span);
                g.block.end(LastKind::Return(dict), span);
            });
            self.givens.truncate(mark);
            Expr::new(
                ExprKind::Function(Box::new(Function { params, body, span })),
                span,
            )
        };
        self.define(&instance(&info.name), value, span);
    }

    fn emit_direct_instance_methods(
        &mut self,
        info: &InstanceInfo,
        methods: &[(String, IrExpr)],
        span: Span,
    ) {
        for (method, body) in methods {
            let key = (self.module.to_owned(), info.name.clone(), method.clone());
            let Some(dm) = self.opt.plan.workers.direct_methods.get(&key).cloned() else {
                continue;
            };
            self.emit_one_direct_method(info, &dm, body, span);
        }
    }

    fn emit_one_direct_method(
        &mut self,
        info: &InstanceInfo,
        dm: &DirectMethodInfo,
        body: &IrExpr,
        span: Span,
    ) {
        if dm.has_context {
            let mark = self.givens.len();
            let mut params = Vec::with_capacity(info.context.len());
            for given in &info.context {
                let name = self.names.fresh("dict");
                self.givens.push((given.clone(), name.clone()));
                params.push(name);
            }
            let fn_body = self.function_body(|g| g.to(body, &Dest::Return));
            self.givens.truncate(mark);
            let value = Expr::new(
                ExprKind::Function(Box::new(Function {
                    params,
                    body: fn_body,
                    span,
                })),
                span,
            );
            self.define(&dm.direct_field, value, span);
            return;
        }
        if let Some(wf) = &dm.worker_field
            && let Ir::Lambda {
                params,
                body: inner,
            } = &body.kind
        {
            let func = self.uncurried_function(params, inner, None, None, span);
            self.define(
                wf,
                Expr::new(ExprKind::Function(Box::new(func)), span),
                span,
            );
            let callee = self.table(self.module, span).field(wf);
            let curried = self.curried_delegate(callee, dm.worker_arity, span);
            self.define(&dm.direct_field, curried, span);
            return;
        }
        let value = self.expr(body);
        self.define(&dm.direct_field, value, span);
    }

    /// The table of an instance's methods. Its superclasses and the
    /// methods it takes from the class's defaults are read through
    /// `__index`, computed at each read: a default takes the dictionary
    /// itself, which is complete only once built.
    fn dictionary(
        &mut self,
        info: &InstanceInfo,
        methods: &[(String, IrExpr)],
        span: Span,
    ) -> Expr {
        let entries = if self.release && info.context.is_empty() {
            methods
                .iter()
                .map(|(name, m)| {
                    let key = (self.module.to_owned(), info.name.clone(), name.clone());
                    let v = match self.opt.plan.workers.direct_methods.get(&key) {
                        Some(dm) => self.table(self.module, span).field(&dm.direct_field),
                        None => self.expr(m),
                    };
                    Field::Pair(Expr::str(name, span), v)
                })
                .collect()
        } else {
            let exprs: Vec<&IrExpr> = methods.iter().map(|(_, m)| m).collect();
            let values = self.ordered(&exprs);
            (methods.iter().zip(values))
                .map(|((name, _), v)| Field::Pair(Expr::str(name, span), v))
                .collect()
        };
        let table = Expr::new(ExprKind::Table(entries), span);
        if info.supers.is_empty() && info.defaults.is_empty() {
            return table;
        }
        let (dict, key) = (self.names.fresh("dict"), self.names.fresh("key"));
        let body = self.function_body(|g| {
            for (class, d) in &info.supers {
                let value = g.dict(d, span);
                g.answer(&key, &format!("${class}"), value, span);
            }
            let (module, class) = &info.class;
            for (name, own, extra) in &info.defaults {
                let default = g.table(module, span).field(&default_method(class, name));
                let mut args = vec![Expr::name(&dict, span)];
                args.extend(extra.iter().map(|d| g.dict(d, span)));
                let value = if *own == 0 {
                    default.call(args)
                } else {
                    let own: Vec<Name> = (0..*own).map(|_| g.names.fresh("dict")).collect();
                    args.extend(own.iter().map(|o| Expr::name(o, span)));
                    let mut body = Block::default();
                    body.end(LastKind::Return(default.call(args)), span);
                    Expr::new(
                        ExprKind::Function(Box::new(Function {
                            params: own,
                            body,
                            span,
                        })),
                        span,
                    )
                };
                g.answer(&key, name, value, span);
            }
        });
        let index = Expr::new(
            ExprKind::Function(Box::new(Function {
                params: vec![dict, key],
                body,
                span,
            })),
            span,
        );
        let meta = Expr::new(
            ExprKind::Table(vec![Field::Pair(Expr::str("__index", span), index)]),
            span,
        );
        Expr::name(&Name::new("setmetatable".to_owned()), span).call(vec![table, meta])
    }

    /// `if key == name then return value end`.
    fn answer(&mut self, key: &Name, name: &str, value: Expr, span: Span) {
        let test = Expr::binary(
            BinOp::Eq,
            Expr::name(key, span),
            Expr::str(name, span),
            span,
        );
        let mut then = Block::default();
        then.end(LastKind::Return(value), span);
        self.push(StmtKind::If(vec![(test, then)], None), span);
    }
}
