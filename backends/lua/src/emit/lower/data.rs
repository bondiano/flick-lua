//! Data: constructors, records, module values and dictionaries, the `Some`
//! that `?` takes apart, plus release direct-worker / direct-method dispatch
//! and scalarized pattern/match lowering (#836, #837).

use std::iter;

use flick_backend_support::names::{instance, tag};
use flick_ir::{
    Arm, Constructor, Dict, Expr as IrExpr, ExprKind as Ir, ItemKind, Lang, Pat, Rep, Span, Stage,
};

use super::super::ast::{
    Block, Expr, ExprKind, Field, Function, LastKind, Name, Stmt, StmtKind, UnOp,
};
use super::ops::kernel_call;
use super::pattern::{Place, Sink};
use super::{Dest, Lowering};
use crate::opt::ScalarizeShape;
use crate::opt::lower_scalar::ScalarSlots;

/// The key of the `i`th dictionary a tagged value holds.
pub(super) fn held_key(i: usize) -> String {
    format!("${}", i + 1)
}

impl<'p> Lowering<'p> {
    /// A constructor applied to all its fields, at pure stages in order.
    pub(super) fn constructed(&mut self, e: &IrExpr) -> Option<Expr> {
        let mut args = Vec::new();
        let mut head = e;
        while let Ir::App {
            func,
            arg,
            stage: Stage::Pure,
            arg_first: false,
        } = &head.kind
        {
            args.push(&**arg);
            head = func;
        }
        let Ir::Con(c) = &head.kind else {
            return None;
        };
        if c.dicts > 0 || args.len() != c.arity {
            return None;
        }
        args.reverse();
        let values = self.ordered(&args);
        Some(match c.rep {
            Rep::Tagged => self.tagged(c, values.into_iter().map(Field::Item), e.span),
            _ => values.into_iter().next()?,
        })
    }

    /// Release direct method access from statically resolved `Dict::Instance`
    /// evidence ONLY; dynamic/local/packed/structural dictionaries return `None`.
    pub(super) fn direct_method_expr(
        &mut self,
        dict: &Dict,
        method: &str,
        span: Span,
    ) -> Option<Expr> {
        if !self.release {
            return None;
        }
        let Dict::Instance { module, name, args } = dict else {
            return None;
        };
        let key = (module.clone(), name.clone(), method.to_owned());
        let info = self.opt.plan.workers.direct_methods.get(&key)?.clone();
        let direct = self.table(module, span).field(&info.direct_field);
        if args.is_empty() {
            Some(direct)
        } else {
            let dict_args = args.iter().map(|d| self.dict(d, span)).collect();
            Some(direct.call(dict_args))
        }
    }

    /// Release direct uncurried call to a known top-level worker (`M.f__w`),
    /// local multi-arg worker (`f__w`), or direct multi-arg instance method
    /// (`M.__dm_*__w`), preserving left-to-right pure-prefix evaluation order.
    pub(super) fn worker_application(&mut self, e: &IrExpr) -> Option<Expr> {
        if !self.release {
            return None;
        }
        let mut args = Vec::new();
        let mut head = e;
        let mut last = true;
        while let Ir::App {
            func,
            arg,
            stage,
            arg_first: false,
        } = &head.kind
        {
            if *stage != Stage::Pure && !last {
                return None;
            }
            last = false;
            args.push(&**arg);
            head = func;
        }
        if args.len() < 2 {
            return None;
        }
        args.reverse();
        let span = e.span;
        match &head.kind {
            Ir::Global { module, name, .. } => {
                let key = (module.clone(), name.clone());
                let w = self.opt.plan.workers.workers.get(&key)?.clone();
                if args.len() != w.arity {
                    return None;
                }
                let values = self.ordered(&args);
                let callee = self.table(module, span).field(&w.worker_field);
                Some(Expr {
                    span,
                    ..callee.call(values)
                })
            }
            Ir::Local(name) => {
                let (worker_name, arity) = self.opt.local_workers.get(name)?.clone();
                if args.len() != arity {
                    return None;
                }
                let values = self.ordered(&args);
                Some(Expr {
                    span,
                    ..Expr::name(&worker_name, span).call(values)
                })
            }
            Ir::Method {
                dict:
                    Dict::Instance {
                        module,
                        name,
                        args: dict_args,
                    },
                name: method,
                ..
            } if dict_args.is_empty() => {
                let key = (module.clone(), name.clone(), method.clone());
                let dm = self.opt.plan.workers.direct_methods.get(&key)?.clone();
                let wf = dm.worker_field?;
                if args.len() != dm.worker_arity {
                    return None;
                }
                let values = self.ordered(&args);
                let callee = self.table(module, span).field(&wf);
                Some(Expr {
                    span,
                    ..callee.call(values)
                })
            }
            _ => None,
        }
    }

    /// Lowers a `match` whose scrutinee is a scalarized local (`slots`).
    pub(super) fn scalar_match(
        &mut self,
        slots: &ScalarSlots,
        arms: &[Arm],
        dest: &Dest,
        span: Span,
    ) {
        let body = self.within(|g| {
            for arm in arms {
                g.scalar_arm(slots, arm, dest, span);
            }
        });
        match dest {
            Dest::Return => self.inline(body),
            Dest::Into(_) | Dest::Drop => {
                let once = Expr::new(ExprKind::Bool(true), span);
                self.push(StmtKind::Repeat(body, once), span);
            }
        }
    }

    fn scalar_arm(&mut self, slots: &ScalarSlots, arm: &Arm, dest: &Dest, span: Span) {
        let mut checks = Vec::new();
        self.scalar_pat_checks(slots, &arm.pat, span, &mut checks);
        self.emit_checks(&checks, Sink::Declare, span, &mut |g| {
            if let Some(guard) = &arm.guard {
                let c = g.expr(guard);
                let body = g.within(|g| {
                    g.to(&arm.body, dest);
                    if !matches!(dest, Dest::Return) {
                        g.block.end(LastKind::Break, arm.body.span);
                    }
                });
                g.push(StmtKind::If(vec![(c, body)], None), guard.span);
            } else {
                g.to(&arm.body, dest);
                if !matches!(dest, Dest::Return) {
                    g.block.end(LastKind::Break, arm.body.span);
                }
            }
        });
    }

    fn scalar_pat_checks<'q>(
        &mut self,
        slots: &ScalarSlots,
        pat: &'q Pat,
        span: Span,
        out: &mut Vec<super::pattern::Check<'q>>,
    ) {
        use super::pattern::Check;
        match (slots, pat) {
            (
                ScalarSlots::Option {
                    tag,
                    val,
                    some,
                    none,
                },
                Pat::Con(c, args),
            ) => {
                if c.module == some.module && c.name == some.name {
                    out.push(Check::Cond(Expr::name(tag, span)));
                    if let Some(arg) = args.first() {
                        self.checks(arg, &Place::Value(Expr::name(val, span)), span, out);
                    }
                } else if c.module == none.module && c.name == none.name {
                    out.push(Check::Cond(Expr::unary(
                        UnOp::Not,
                        Expr::name(tag, span),
                        span,
                    )));
                }
            }
            (ScalarSlots::Tuple(names), Pat::Tuple(pats))
            | (ScalarSlots::SingleCtor { slots: names, .. }, Pat::Con(_, pats)) => {
                for (name, p) in names.iter().zip(pats) {
                    self.checks(p, &Place::Value(Expr::name(name, span)), span, out);
                }
            }
            (ScalarSlots::Record(pairs), Pat::Record(fields)) => {
                for (label, p) in fields {
                    if let Some((_, name)) = pairs.iter().find(|(l, _)| l == label) {
                        self.checks(p, &Place::Value(Expr::name(name, span)), span, out);
                    }
                }
            }
            (_, Pat::Or(alts)) => {
                let mut branches = Vec::with_capacity(alts.len());
                for alt in alts {
                    let mut c = Vec::new();
                    self.scalar_pat_checks(slots, alt, span, &mut c);
                    branches.push(c);
                }
                out.push(Check::Or(branches));
            }
            _ => {}
        }
    }

    /// Lowers `let pat = scalar_local` directly from `slots`.
    pub(super) fn scalar_destructure(&mut self, pat: &Pat, slots: &ScalarSlots, span: Span) {
        let mut checks = Vec::new();
        self.scalar_pat_checks(slots, pat, span, &mut checks);
        for check in &checks {
            if let super::pattern::Check::Bind(name, place) = check {
                self.bind(Sink::Declare, name, place, span);
            }
        }
    }

    /// Forwarding helpers for `crate::opt::lower_*`.
    pub(crate) fn is_constructor_pub(
        &mut self,
        c: &Constructor,
        subject: &Expr,
        span: Span,
    ) -> Expr {
        self.is_constructor(c, subject, span)
    }

    pub(crate) fn tagged_pub(
        &self,
        c: &Constructor,
        items: impl Iterator<Item = Field>,
        span: Span,
    ) -> Expr {
        self.tagged(c, items, span)
    }

    pub(crate) fn destructure_pub(&mut self, pat: &Pat, subject: &Name, span: Span) {
        self.destructure(pat, subject, span);
    }

    pub(crate) fn match_expr_pub(
        &mut self,
        scrutinee: &IrExpr,
        arms: &[Arm],
        dest: &Dest,
        span: Span,
    ) {
        self.match_expr(scrutinee, arms, dest, span);
    }

    /// The table of a tagged constructor's value.
    fn tagged(&self, c: &Constructor, items: impl Iterator<Item = Field>, span: Span) -> Expr {
        let tag = Field::Pair(Expr::str("_tag", span), Expr::str(&self.tag_of(c), span));
        Expr::new(
            ExprKind::Table(iter::once(tag).chain(items).collect()),
            span,
        )
    }

    /// A constructor as a value: a function of its dictionaries, then one
    /// of each field, or the value itself without either.
    pub(super) fn constructor(&mut self, c: &Constructor, span: Span) -> Expr {
        let function = |params: Vec<Name>, value: Expr| {
            let mut body = Block::default();
            body.end(LastKind::Return(value), span);
            Expr::new(
                ExprKind::Function(Box::new(Function { params, body, span })),
                span,
            )
        };
        match &c.rep {
            Rep::Literal(literal) => Self::enum_literal(literal, span),
            Rep::Unboxed | Rep::Typeof(_) => {
                let x = self.names.fresh("x");
                function(vec![x.clone()], Expr::name(&x, span))
            }
            Rep::Tagged => {
                let fields: Vec<Name> = (0..c.arity).map(|_| self.names.fresh("f")).collect();
                let dicts: Vec<Name> = (0..c.dicts).map(|_| self.names.fresh("dict")).collect();
                let held = dicts
                    .iter()
                    .enumerate()
                    .map(|(i, n)| Field::Pair(Expr::str(&held_key(i), span), Expr::name(n, span)));
                let items = (fields.iter().map(|n| Field::Item(Expr::name(n, span)))).chain(held);
                let mut value = self.tagged(c, items, span);
                for field in fields.into_iter().rev() {
                    value = function(vec![field], value);
                }
                if !dicts.is_empty() {
                    value = function(dicts, value);
                }
                value
            }
        }
    }

    /// The tag of a tagged constructor's values, as the JS target writes it.
    pub(super) fn tag_of(&self, c: &Constructor) -> String {
        let package = self.packages.get(c.module.as_str()).copied().flatten();
        tag(c, package)
    }

    /// A top-level value of a module, read from its table.
    pub(super) fn global(&mut self, module: &str, name: &str, span: Span) -> Expr {
        if let Some(ItemKind::Foreign(f)) = self.items.get(&(module, name))
            && let Err(why) = self.host_function(module, f)
        {
            let what = format!("`{module}.{}`", f.source_name.as_ref().unwrap_or(&f.name));
            return self.unsupported(span, &what, why);
        }
        self.table(module, span).field(name)
    }

    /// The dictionary a constraint resolved to.
    pub(super) fn dict(&mut self, dict: &Dict, span: Span) -> Expr {
        match dict {
            Dict::Instance { module, name, args } => {
                let head = self.table(module, span).field(&instance(name));
                if args.is_empty() {
                    head
                } else {
                    let args = args.iter().map(|d| self.dict(d, span)).collect();
                    head.call(args)
                }
            }
            Dict::Given(shown) => match self.givens.iter().rev().find(|(g, _)| g == shown) {
                Some((_, name)) => Expr::name(name, span),
                None => self.refuse(
                    span,
                    format!("malformed IR: no dictionary `{shown}` in scope"),
                ),
            },
            Dict::Value { module, name } => self.global(module, name, span),
            Dict::Opened { binder, field } => {
                Expr::name(&self.names.local(binder), span).field(field)
            }
            Dict::Field(local) => Expr::name(&self.names.local(local), span),
            Dict::Super { dict, class } => self.dict(dict, span).field(&format!("${class}")),
            Dict::Site { place, definition } => Expr::new(
                ExprKind::Table(vec![
                    Field::Pair(Expr::str("place", span), Expr::str(place, span)),
                    Field::Pair(Expr::str("definition", span), Expr::str(definition, span)),
                ]),
                span,
            ),
            Dict::Primitive { labels, .. } => Expr::new(
                ExprKind::Table(
                    labels
                        .iter()
                        .map(|l| Field::Item(Expr::str(l, span)))
                        .collect(),
                ),
                span,
            ),
            Dict::Structural { class, fields } => {
                let dicts = fields
                    .iter()
                    .map(|d| Field::Item(self.dict(d, span)))
                    .collect();
                let table = Expr::new(ExprKind::Table(dicts), span);
                kernel_call("structural", vec![Expr::str(class, span), table], span)
            }
            Dict::Error => self.refuse(span, "malformed IR: an unresolved dictionary".to_owned()),
        }
    }

    /// A record or a dictionary: its fields in the order written.
    pub(super) fn record(&mut self, fields: &[(String, IrExpr)], span: Span) -> Expr {
        let exprs: Vec<&IrExpr> = fields.iter().map(|(_, v)| v).collect();
        let values = self.ordered(&exprs);
        let pairs = (fields.iter().zip(values))
            .map(|((label, _), v)| Field::Pair(Expr::str(label, span), v))
            .collect();
        Expr::new(ExprKind::Table(pairs), span)
    }

    /// An internal same-shape update: copy the base, then replace its fields.
    pub(super) fn update(
        &mut self,
        base: &IrExpr,
        fields: &[(String, IrExpr)],
        span: Span,
    ) -> Expr {
        if let Ir::Local(bn) | Ir::Var(bn) = &base.kind
            && let Some(ScalarSlots::Record(base_slots)) = self.opt.scalar_env.get(bn).cloned()
        {
            return self.scalar_update_to_table(&base_slots, fields, span);
        }
        let mut exprs = vec![base];
        exprs.extend(fields.iter().map(|(_, v)| v));
        let mut values = self.ordered(&exprs).into_iter();
        let base = values.next().expect("the base");
        let copy = self.local("r", Expr::new(ExprKind::Table(Vec::new()), span));
        let (key, value) = (self.names.fresh("k"), self.names.fresh("x"));
        let mut body = Block::default();
        let target = Expr::name(&copy, span).index(Expr::name(&key, span));
        body.push(Stmt::new(
            StmtKind::Assign(target, Expr::name(&value, span)),
            span,
        ));
        self.push(StmtKind::Pairs(key, value, base, body), span);
        for ((label, _), v) in fields.iter().zip(values) {
            let target = Expr::name(&copy, span).field(label);
            self.push(StmtKind::Assign(target, v), span);
        }
        Expr::name(&copy, span)
    }

    /// Both operands are evaluated before their fields are copied, right last.
    pub(super) fn record_overlay(&mut self, left: &IrExpr, right: &IrExpr, span: Span) -> Expr {
        let values = self.ordered(&[left, right]);
        let copy = self.local("r", Expr::new(ExprKind::Table(Vec::new()), span));
        for value in values {
            let (key, field) = (self.names.fresh("k"), self.names.fresh("v"));
            let mut body = Block::default();
            body.push(Stmt::new(
                StmtKind::Assign(
                    Expr::name(&copy, span).index(Expr::name(&key, span)),
                    Expr::name(&field, span),
                ),
                span,
            ));
            self.push(StmtKind::Pairs(key, field, value, body), span);
        }
        Expr::name(&copy, span)
    }

    /// `o?`: the field of a `Some`; a `None` is returned from the function.
    pub(super) fn unwrap(&mut self, option: &IrExpr, span: Span) -> Expr {
        if let Ir::Local(n) | Ir::Var(n) = &option.kind
            && let Some(slots) = self.opt.scalar_env.get(n).cloned()
        {
            return self.scalar_unwrap(&slots, span);
        }
        let (none, some) = (
            self.lang_constructor(Lang::None),
            self.lang_constructor(Lang::Some),
        );
        let (Some(none), Some(some)) = (none, some) else {
            return self.refuse(
                span,
                "malformed IR: `?` without `None` and `Some`".to_owned(),
            );
        };
        if self.functions == 0 {
            return self.refuse(span, "malformed IR: `?` outside a function".to_owned());
        }
        let value = self.expr(option);
        let subject = self.subject(value);
        let test = self.is_constructor(none, &Expr::name(&subject, span), span);
        let mut early = Block::default();
        if matches!(self.opt.mr_return, Some(ScalarizeShape::Option { .. })) {
            early.end(
                LastKind::Return(Expr::new(ExprKind::Raw("false, false".into()), span)),
                span,
            );
        } else {
            early.end(LastKind::Return(Expr::name(&subject, span)), span);
        }
        self.push(StmtKind::If(vec![(test, early)], None), span);
        Self::field_of(some, 0, Expr::name(&subject, span))
    }

    /// The constructor of a lang item, if the program has it.
    fn lang_constructor(&self, lang: Lang) -> Option<&'p Constructor> {
        let (module, name) = self.known.get(lang)?;
        self.constructors.get(&(module, name)).copied()
    }
}
