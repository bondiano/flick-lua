//! Scalarized local & multi-return Lua AST lowering (#837).
//!
//! Delivers private non-escaping `Record`, `Tuple`, `Option`, and single-ctor
//! ADT values directly into plain Lua locals or multiple Lua return values
//! (`return _r1, _r2`) without allocating intermediate tables.

use std::collections::{BTreeMap, BTreeSet};
use std::iter;

use flick_backend_support::tail::Target as TailTarget;
use flick_ir::{Constructor, Expr as IrExpr, ExprKind as Ir, Span};

use crate::emit::ast::{Block, Expr, ExprKind, Field, LastKind, Name, StmtKind, UnOp};
use crate::emit::lower::{Dest, GenTarget, Lowering};
use crate::opt::scalarize::SpanKey;
use crate::opt::{LuaOptPlan, ScalarizeShape};

/// Per-item & per-function release optimization lowering state held on `Lowering`.
#[derive(Default)]
pub(crate) struct OptLowerState {
    pub current_item: String,
    pub plan: LuaOptPlan,
    pub local_workers: BTreeMap<String, (Name, usize)>,
    pub scalar_env: BTreeMap<String, ScalarSlots>,
    pub hoisted: BTreeMap<SpanKey, Name>,
    pub tail_loop: Option<TailLoopCtx>,
    pub mr_return: Option<ScalarizeShape>,
    pub scalar_dest: Option<(Name, ScalarSlots)>,
    pub gen_target: Option<GenTarget>,
    pub list_locals: BTreeSet<String>,
}

impl OptLowerState {
    pub(crate) fn reset_item(&mut self, item_name: String) {
        self.current_item = item_name;
        self.local_workers.clear();
        self.scalar_env.clear();
        self.hoisted.clear();
        self.tail_loop = None;
        self.mr_return = None;
        self.scalar_dest = None;
        self.gen_target = None;
        self.list_locals.clear();
    }
}

/// Scalarized plain Lua locals backing a non-escaping IR local binding.
#[derive(Debug, Clone)]
pub(crate) enum ScalarSlots {
    Record(Vec<(String, Name)>),
    Tuple(Vec<Name>),
    Option {
        tag: Name,
        val: Name,
        some: Constructor,
        none: Constructor,
    },
    SingleCtor {
        ctor: Constructor,
        slots: Vec<Name>,
    },
}

/// Active self-tail-loop context for a release worker function.
#[derive(Clone)]
pub(crate) struct TailLoopCtx {
    pub target: TailTarget,
    pub arity: usize,
    pub params: Vec<Name>,
    pub binds: Vec<Option<String>>,
}

impl Lowering<'_> {
    /// Declares plain Lua locals for a scalarized non-escaping binding.
    pub(crate) fn alloc_scalar_slots(
        &mut self,
        ir_name: &str,
        shape: &ScalarizeShape,
        is_var: bool,
        span: Span,
    ) -> ScalarSlots {
        let mut decl = |hint: &str| -> Name {
            let n = self.names.fresh(hint);
            if is_var {
                self.vars.insert(n.as_str().to_owned());
            }
            self.push(StmtKind::Local(n.clone(), None), span);
            n
        };
        match shape {
            ScalarizeShape::Record(labels) => ScalarSlots::Record(
                labels
                    .iter()
                    .map(|l| (l.clone(), decl(&format!("{ir_name}_{l}"))))
                    .collect(),
            ),
            ScalarizeShape::Tuple(k) => {
                ScalarSlots::Tuple((0..*k).map(|i| decl(&format!("{ir_name}_{i}"))).collect())
            }
            ScalarizeShape::Option { some, none } => ScalarSlots::Option {
                tag: decl(&format!("{ir_name}_ok")),
                val: decl(&format!("{ir_name}_v")),
                some: some.clone(),
                none: none.clone(),
            },
            ScalarizeShape::SingleCtor(c) => ScalarSlots::SingleCtor {
                ctor: c.clone(),
                slots: (0..c.arity)
                    .map(|i| decl(&format!("{ir_name}_{i}")))
                    .collect(),
            },
        }
    }

    /// Delivers `e` directly into scalarized locals `slots` without allocating
    /// an intermediate Lua table.
    pub(crate) fn deliver_to_scalar(&mut self, e: &IrExpr, slots: &ScalarSlots) {
        let span = e.span;
        match &e.kind {
            Ir::Block(stmts, res) => {
                for s in stmts {
                    self.stmt(s);
                }
                self.deliver_to_scalar(res, slots);
                return;
            }
            Ir::If(c, t, f) => {
                let c = self.expr(c);
                let then = self.within(|g| g.deliver_to_scalar(t, slots));
                let otherwise = self.within(|g| g.deliver_to_scalar(f, slots));
                let otherwise = (!otherwise.is_empty()).then_some(otherwise);
                self.push(StmtKind::If(vec![(c, then)], otherwise), span);
                return;
            }
            Ir::Match(s, arms) => {
                let sentinel = self.names.fresh("sc");
                let prev = self
                    .opt
                    .scalar_dest
                    .replace((sentinel.clone(), slots.clone()));
                self.match_expr_pub(s, arms, &Dest::Into(sentinel), span);
                self.opt.scalar_dest = prev;
                return;
            }
            Ir::Record(fields) if let ScalarSlots::Record(targets) = slots => {
                let exprs: Vec<&IrExpr> = fields.iter().map(|(_, v)| v).collect();
                let values = self.ordered(&exprs);
                let mut paired = Vec::with_capacity(targets.len());
                for ((label, _), val) in fields.iter().zip(values) {
                    if let Some((_, target)) = targets.iter().find(|(l, _)| l == label) {
                        paired.push((target.clone(), val));
                    }
                }
                self.assign_slots_safe(paired, span);
                return;
            }
            Ir::Update(base, fields)
                if let ScalarSlots::Record(targets) = slots
                    && let Ir::Local(bn) | Ir::Var(bn) = &base.kind
                    && let Some(ScalarSlots::Record(base_slots)) =
                        self.opt.scalar_env.get(bn).cloned() =>
            {
                let exprs: Vec<&IrExpr> = fields.iter().map(|(_, v)| v).collect();
                let values = self.ordered(&exprs);
                let mut paired = Vec::with_capacity(targets.len());
                for (label, target) in targets {
                    if let Some(pos) = fields.iter().position(|(l, _)| l == label) {
                        paired.push((target.clone(), values[pos].clone()));
                    } else if let Some((_, src)) = base_slots.iter().find(|(l, _)| l == label)
                        && src != target
                    {
                        paired.push((target.clone(), Expr::name(src, span)));
                    }
                }
                self.assign_slots_safe(paired, span);
                return;
            }
            Ir::Tuple(items) if let ScalarSlots::Tuple(targets) = slots => {
                let refs: Vec<&IrExpr> = items.iter().collect();
                let values = self.ordered(&refs);
                let paired = targets.iter().cloned().zip(values).collect();
                self.assign_slots_safe(paired, span);
                return;
            }
            Ir::Con(c)
                if let ScalarSlots::Option { tag, val, none, .. } = slots
                    && c.module == none.module
                    && c.name == none.name =>
            {
                let f = Expr::new(ExprKind::Bool(false), span);
                self.push(StmtKind::Assign(Expr::name(tag, span), f.clone()), span);
                self.push(StmtKind::Assign(Expr::name(val, span), f), span);
                return;
            }
            Ir::App { .. } if self.try_deliver_scalar_app(e, slots) => return,
            _ => {}
        }
        let val = self.expr(e);
        self.deliver_scalar_from_value(val, slots);
    }

    fn try_deliver_scalar_app(&mut self, e: &IrExpr, slots: &ScalarSlots) -> bool {
        let span = e.span;
        let (head, args) = e.pure_spine();
        match (&head.kind, slots) {
            (Ir::Con(c), ScalarSlots::Option { tag, val, some, .. })
                if c.module == some.module && c.name == some.name && args.len() == 1 =>
            {
                let inner = self.expr(args[0]);
                self.push(
                    StmtKind::Assign(Expr::name(tag, span), Expr::new(ExprKind::Bool(true), span)),
                    span,
                );
                self.push(StmtKind::Assign(Expr::name(val, span), inner), span);
                true
            }
            (Ir::Con(c), ScalarSlots::SingleCtor { ctor, slots: dsts })
                if c.module == ctor.module && c.name == ctor.name && args.len() == dsts.len() =>
            {
                let values = self.ordered(&args);
                let paired = dsts.iter().cloned().zip(values).collect();
                self.assign_slots_safe(paired, span);
                true
            }
            (Ir::Global { module, name, .. }, _) => {
                let key = (module.clone(), name.clone());
                let Some(spec) = self.opt.plan.scalarize.multi_returns.get(&key).cloned() else {
                    return false;
                };
                if args.len() != spec.arity || !slots_match_shape(slots, &spec.shape) {
                    return false;
                }
                let callee_expr = self.table(module, span).field(&spec.mr_field);
                let callee_local = self.local("mr", callee_expr);
                let values = self.ordered(&args);
                let arg_locals: Vec<Name> =
                    values.into_iter().map(|v| self.local("a", v)).collect();
                let lhs = slot_names(slots)
                    .into_iter()
                    .map(|n| n.as_str().to_owned())
                    .collect::<Vec<_>>()
                    .join(", ");
                let rhs_args = arg_locals
                    .iter()
                    .map(Name::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                self.push(
                    StmtKind::Raw(format!("{lhs} = {}({rhs_args})", callee_local.as_str())),
                    span,
                );
                true
            }
            _ => false,
        }
    }

    fn assign_slots_safe(&mut self, paired: Vec<(Name, Expr)>, span: Span) {
        let needs_temp =
            paired.len() > 1 && paired.iter().any(|(t, _)| self.vars.contains(t.as_str()));
        let finals = if needs_temp {
            paired
                .into_iter()
                .map(|(target, val)| {
                    let tmp = self.local("s", val);
                    (target, Expr::name(&tmp, span))
                })
                .collect()
        } else {
            paired
        };
        for (target, val) in finals {
            self.push(StmtKind::Assign(Expr::name(&target, span), val), span);
        }
    }

    /// Fallback unpacking of a canonical Lua value into `slots`.
    pub(crate) fn deliver_scalar_from_value(&mut self, value: Expr, slots: &ScalarSlots) {
        let span = value.span;
        let subj = self.subject(value);
        let subj_e = || Expr::name(&subj, span);
        match slots {
            ScalarSlots::Record(pairs) => {
                for (label, target) in pairs {
                    self.push(
                        StmtKind::Assign(Expr::name(target, span), subj_e().field(label)),
                        span,
                    );
                }
            }
            ScalarSlots::Tuple(targets) | ScalarSlots::SingleCtor { slots: targets, .. } => {
                for (i, target) in targets.iter().enumerate() {
                    self.push(
                        StmtKind::Assign(
                            Expr::name(target, span),
                            subj_e().index(Expr::number(i + 1, span)),
                        ),
                        span,
                    );
                }
            }
            ScalarSlots::Option { tag, val, some, .. } => {
                let is_some = self.is_constructor_pub(some, &subj_e(), span);
                self.push(StmtKind::Assign(Expr::name(tag, span), is_some), span);
                self.push(
                    StmtKind::Assign(Expr::name(val, span), subj_e().index(Expr::number(1, span))),
                    span,
                );
            }
        }
    }

    /// Delivers a tail expression inside a multi-return worker `M.f__mr`.
    pub(crate) fn deliver_multi_return(&mut self, e: &IrExpr, shape: &ScalarizeShape) {
        let span = e.span;
        match (&e.kind, shape) {
            (Ir::Tuple(items), ScalarizeShape::Tuple(k)) if items.len() == *k => {
                let refs: Vec<&IrExpr> = items.iter().collect();
                let values = self.ordered(&refs);
                self.return_multi_values(values, span);
                return;
            }
            (Ir::Record(fields), ScalarizeShape::Record(labels)) => {
                let refs: Vec<&IrExpr> = fields.iter().map(|(_, v)| v).collect();
                let values = self.ordered(&refs);
                let locals: Vec<Name> = values.into_iter().map(|v| self.local("r", v)).collect();
                let ordered_names: Vec<Name> = labels
                    .iter()
                    .filter_map(|label| {
                        fields
                            .iter()
                            .position(|(l, _)| l == label)
                            .map(|i| locals[i].clone())
                    })
                    .collect();
                self.return_multi_names(&ordered_names, span);
                return;
            }
            (Ir::Con(c), ScalarizeShape::Option { none, .. })
                if c.module == none.module && c.name == none.name =>
            {
                self.block.end(
                    LastKind::Return(Expr::new(ExprKind::Raw("false, false".into()), span)),
                    span,
                );
                return;
            }
            (Ir::App { .. }, _) => {
                let (head, args) = e.pure_spine();
                match (&head.kind, shape) {
                    (Ir::Con(c), ScalarizeShape::Option { some, .. })
                        if c.module == some.module && c.name == some.name && args.len() == 1 =>
                    {
                        let inner = self.expr(args[0]);
                        self.return_multi_values(
                            vec![Expr::new(ExprKind::Bool(true), span), inner],
                            span,
                        );
                        return;
                    }
                    (Ir::Con(c), ScalarizeShape::SingleCtor(sc))
                        if c.module == sc.module && c.name == sc.name && args.len() == sc.arity =>
                    {
                        let values = self.ordered(&args);
                        self.return_multi_values(values, span);
                        return;
                    }
                    (Ir::Global { module, name, .. }, _) => {
                        let key = (module.clone(), name.clone());
                        if let Some(spec) = self.opt.plan.scalarize.multi_returns.get(&key).cloned()
                            && args.len() == spec.arity
                            && &spec.shape == shape
                        {
                            let values = self.ordered(&args);
                            let callee = self.table(module, span).field(&spec.mr_field);
                            self.block.end(LastKind::Return(callee.call(values)), span);
                            return;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        let val = self.expr(e);
        let slots = self.alloc_scalar_slots("mr", shape, false, span);
        self.deliver_scalar_from_value(val, &slots);
        let names = slot_names(&slots);
        self.return_multi_names(&names, span);
    }

    fn return_multi_values(&mut self, values: Vec<Expr>, span: Span) {
        let names: Vec<Name> = values.into_iter().map(|v| self.local("r", v)).collect();
        self.return_multi_names(&names, span);
    }

    fn return_multi_names(&mut self, names: &[Name], span: Span) {
        let csv = names
            .iter()
            .map(Name::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        self.block
            .end(LastKind::Return(Expr::new(ExprKind::Raw(csv), span)), span);
    }

    /// Lowers `o?` on a scalarized `Option` local without touching `_tag`.
    pub(crate) fn scalar_unwrap(&mut self, slots: &ScalarSlots, span: Span) -> Expr {
        let ScalarSlots::Option { tag, val, none, .. } = slots else {
            return self.refuse(span, "malformed IR: `?` on non-Option scalar".to_owned());
        };
        if self.functions == 0 {
            return self.refuse(span, "malformed IR: `?` outside a function".to_owned());
        }
        let test = Expr::unary(UnOp::Not, Expr::name(tag, span), span);
        let mut early = Block::default();
        if matches!(self.opt.mr_return, Some(ScalarizeShape::Option { .. })) {
            early.end(
                LastKind::Return(Expr::new(ExprKind::Raw("false, false".into()), span)),
                span,
            );
        } else {
            let none_val = self.tagged_pub(none, iter::empty(), span);
            early.end(LastKind::Return(none_val), span);
        }
        self.push(StmtKind::If(vec![(test, early)], None), span);
        Expr::name(val, span)
    }

    /// Materializes an internal same-shape update of a scalarized record without `pairs()`.
    pub(crate) fn scalar_update_to_table(
        &mut self,
        base_slots: &[(String, Name)],
        fields: &[(String, IrExpr)],
        span: Span,
    ) -> Expr {
        let exprs: Vec<&IrExpr> = fields.iter().map(|(_, v)| v).collect();
        let values = self.ordered(&exprs);
        let pairs = base_slots
            .iter()
            .map(|(label, slot)| {
                let v = match fields.iter().position(|(l, _)| l == label) {
                    Some(i) => values[i].clone(),
                    None => Expr::name(slot, span),
                };
                Field::Pair(Expr::str(label, span), v)
            })
            .collect();
        Expr::new(ExprKind::Table(pairs), span)
    }
}

fn slot_names(slots: &ScalarSlots) -> Vec<Name> {
    match slots {
        ScalarSlots::Record(pairs) => pairs.iter().map(|(_, n)| n.clone()).collect(),
        ScalarSlots::Tuple(names) | ScalarSlots::SingleCtor { slots: names, .. } => names.clone(),
        ScalarSlots::Option { tag, val, .. } => vec![tag.clone(), val.clone()],
    }
}

fn slots_match_shape(slots: &ScalarSlots, shape: &ScalarizeShape) -> bool {
    match (slots, shape) {
        (ScalarSlots::Record(pairs), ScalarizeShape::Record(labels)) => {
            pairs.len() == labels.len() && pairs.iter().zip(labels).all(|((a, _), b)| a == b)
        }
        (ScalarSlots::Tuple(a), ScalarizeShape::Tuple(b)) => a.len() == *b,
        (ScalarSlots::Option { .. }, ScalarizeShape::Option { .. }) => true,
        (ScalarSlots::SingleCtor { ctor: a, .. }, ScalarizeShape::SingleCtor(b)) => {
            a.module == b.module && a.name == b.name
        }
        _ => false,
    }
}
