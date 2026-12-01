//! Expression and statement use-site scanning for Lua escape analysis (#837).

use flick_ir::{BinOp, Expr, ExprKind, Pat, Rep, Stmt};

use super::escape::{EscapeContext, pat_has_gadt};
use super::report::{EscapeReason, EscapeStatus};
use super::scalarize::ScalarizeShape;

/// Checks whether `value` constructs or carries GADT dictionary evidence,
/// secret payloads, or host-observable values.
pub(super) fn check_value_payload_reasons(
    ctx: &EscapeContext<'_>,
    value: &Expr,
) -> Option<EscapeReason> {
    if let Some(ty) = value.ty.as_deref()
        && let Some(r) = ctx.type_escape_reason(ty)
    {
        return Some(r);
    }
    match &value.kind {
        ExprKind::Con(c) if c.dicts > 0 => Some(EscapeReason::GadtEvidence),
        ExprKind::App { .. } => {
            let (head, args) = value.pure_spine();
            if let ExprKind::Con(c) = &head.kind {
                if c.dicts > 0 || c.rep != Rep::Tagged {
                    return Some(EscapeReason::GadtEvidence);
                }
                return args
                    .into_iter()
                    .find_map(|a| a.ty.as_deref().and_then(|t| ctx.type_escape_reason(t)));
            }
            matches!(head.kind, ExprKind::Dicts(_, _)).then_some(EscapeReason::GadtEvidence)
        }
        ExprKind::Record(fields) => fields
            .iter()
            .find_map(|(_, v)| v.ty.as_deref().and_then(|t| ctx.type_escape_reason(t))),
        ExprKind::Tuple(items) => items
            .iter()
            .find_map(|v| v.ty.as_deref().and_then(|t| ctx.type_escape_reason(t))),
        ExprKind::If(_, t, f) => {
            check_value_payload_reasons(ctx, t).or_else(|| check_value_payload_reasons(ctx, f))
        }
        ExprKind::Match(_, arms) => arms
            .iter()
            .find_map(|a| check_value_payload_reasons(ctx, &a.body)),
        ExprKind::Block(_, res) => check_value_payload_reasons(ctx, res),
        _ => None,
    }
}

/// Scans every use of `binding` in `(stmts_after, result)` and classifies
/// whether it stays non-escaping or escapes with a specific [`EscapeReason`].
pub(super) fn scan_local_uses(
    ctx: &EscapeContext<'_>,
    binding: &str,
    shape: &ScalarizeShape,
    is_var: bool,
    stmts_after: &[Stmt],
    result: &Expr,
    item_is_host_export: bool,
) -> EscapeStatus {
    let mut state = UseScan {
        ctx,
        binding,
        shape,
        is_var,
        item_is_host_export,
        uses: 0,
        inside_closure: false,
        seen_reentrant: false,
        reason: None,
    };
    for stmt in stmts_after {
        state.visit_stmt(stmt);
        if state.reason.is_some() {
            break;
        }
    }
    if state.reason.is_none() {
        state.visit_expr(result, ExprPos::Return);
    }
    if let Some(reason) = state.reason {
        EscapeStatus::Escaping(reason)
    } else if state.uses == 0 {
        EscapeStatus::Escaping(EscapeReason::AliasedOrHistory)
    } else {
        EscapeStatus::NonEscaping
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExprPos {
    Value,
    Return,
    Drop,
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "internal use-site scan state tracking distinct escape flags"
)]
struct UseScan<'a, 'p> {
    ctx: &'a EscapeContext<'p>,
    binding: &'a str,
    shape: &'a ScalarizeShape,
    is_var: bool,
    item_is_host_export: bool,
    uses: usize,
    inside_closure: bool,
    seen_reentrant: bool,
    reason: Option<EscapeReason>,
}

impl UseScan<'_, '_> {
    fn fail(&mut self, r: EscapeReason) {
        if self.reason.is_none() {
            self.reason = Some(r);
        }
    }

    fn is_target(&self, e: &Expr) -> bool {
        matches!(&e.kind, ExprKind::Local(n) | ExprKind::Var(n) if n == self.binding)
    }

    fn visit_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let { pat, value, .. } => {
                if self.is_target(value) {
                    if self.is_allowed_destructure(pat) {
                        self.uses += 1;
                    } else if pat_has_gadt(pat) {
                        self.fail(EscapeReason::GadtEvidence);
                    } else {
                        self.fail(EscapeReason::AliasedOrHistory);
                    }
                    return;
                }
                self.visit_expr(value, ExprPos::Value);
            }
            Stmt::Var { value, .. } => {
                if self.is_target(value) {
                    self.fail(EscapeReason::Persistence);
                    return;
                }
                self.visit_expr(value, ExprPos::Value);
            }
            Stmt::Assign(target, value) => {
                if target == self.binding {
                    self.visit_expr(value, ExprPos::Value);
                    return;
                }
                if self.is_target(value) {
                    self.fail(EscapeReason::Persistence);
                    return;
                }
                self.visit_expr(value, ExprPos::Value);
            }
            Stmt::Fun { value, .. } => {
                let prev = self.inside_closure;
                self.inside_closure = true;
                self.visit_expr(value, ExprPos::Value);
                self.inside_closure = prev;
            }
            Stmt::Expr(e) => self.visit_expr(e, ExprPos::Drop),
        }
    }

    fn is_allowed_destructure(&self, pat: &Pat) -> bool {
        if pat_has_gadt(pat) {
            return false;
        }
        match (self.shape, pat) {
            (ScalarizeShape::Tuple(k), Pat::Tuple(items)) => items.len() == *k,
            (ScalarizeShape::Record(labels), Pat::Record(fields)) => fields
                .iter()
                .all(|(l, _)| labels.iter().any(|known| known == l)),
            (ScalarizeShape::SingleCtor(c), Pat::Con(pc, args)) => {
                pc.module == c.module && pc.name == c.name && args.len() == c.arity
            }
            (_, Pat::Wild) => true,
            _ => false,
        }
    }

    #[allow(clippy::too_many_lines, reason = "exhaustive IR escape classification")]
    fn visit_expr(&mut self, e: &Expr, pos: ExprPos) {
        if self.reason.is_some() {
            return;
        }
        match &e.kind {
            ExprKind::Field(base, label) if self.is_target(base) => {
                if let ScalarizeShape::Record(labels) = self.shape
                    && labels.iter().any(|l| l == &label.label)
                {
                    if self.is_var && self.inside_closure {
                        self.fail(EscapeReason::CapturedMutableEnv);
                    } else if self.is_var && self.seen_reentrant {
                        self.fail(EscapeReason::ReentrantCallback);
                    } else {
                        self.uses += 1;
                    }
                    return;
                }
                self.fail(EscapeReason::HostTableOrMetatable);
            }
            ExprKind::Unwrap(inner) if self.is_target(inner) => {
                if matches!(self.shape, ScalarizeShape::Option { .. }) {
                    self.uses += 1;
                } else {
                    self.fail(EscapeReason::AliasedOrHistory);
                }
            }
            ExprKind::Match(scrutinee, arms) if self.is_target(scrutinee) => {
                if self.is_var && self.seen_reentrant {
                    self.fail(EscapeReason::ReentrantCallback);
                    return;
                }
                for arm in arms {
                    if pat_has_gadt(&arm.pat) {
                        self.fail(EscapeReason::GadtEvidence);
                        return;
                    }
                    if !self.is_allowed_match_pat(&arm.pat) {
                        self.fail(EscapeReason::AliasedOrHistory);
                        return;
                    }
                }
                self.uses += 1;
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.visit_expr(g, ExprPos::Value);
                    }
                    self.visit_expr(&arm.body, pos);
                }
            }
            ExprKind::Update(base, fields) if self.is_target(base) => {
                if let ScalarizeShape::Record(labels) = self.shape
                    && fields
                        .iter()
                        .all(|(l, _)| labels.iter().any(|known| known == l))
                {
                    self.uses += 1;
                    for (_, v) in fields {
                        self.visit_expr(v, ExprPos::Value);
                    }
                    return;
                }
                self.fail(EscapeReason::AliasedOrHistory);
            }
            ExprKind::Local(n) | ExprKind::Var(n) if n == self.binding => {
                if self.inside_closure {
                    self.fail(EscapeReason::RetainedCallback);
                } else if pos == ExprPos::Return {
                    let r = if self.item_is_host_export {
                        EscapeReason::ForeignBoundary
                    } else {
                        EscapeReason::Persistence
                    };
                    self.fail(r);
                } else {
                    self.fail(EscapeReason::AliasedOrHistory);
                }
            }
            ExprKind::Binary(op, l, r) => {
                if self.is_target(l) || self.is_target(r) {
                    let reason = match op {
                        BinOp::Same | BinOp::NotSame => EscapeReason::AliasedOrHistory,
                        BinOp::Eq | BinOp::NotEq => EscapeReason::GenericBoundary,
                        _ => EscapeReason::HostTableOrMetatable,
                    };
                    self.fail(reason);
                    return;
                }
                self.visit_expr(l, ExprPos::Value);
                self.visit_expr(r, ExprPos::Value);
            }
            ExprKind::App { .. } => self.visit_app(e),
            ExprKind::Lambda { body, .. } | ExprKind::Task(body) | ExprKind::Within(_, body) => {
                let prev = self.inside_closure;
                self.inside_closure = true;
                self.visit_expr(body, ExprPos::Return);
                self.inside_closure = prev;
            }
            ExprKind::Generate {
                strict: false,
                limit,
                body,
                ..
            } => {
                if let Some(lim) = limit {
                    self.visit_expr(lim, ExprPos::Value);
                }
                let prev = self.inside_closure;
                self.inside_closure = true;
                self.visit_expr(body, ExprPos::Value);
                self.inside_closure = prev;
            }
            ExprKind::Handle(h) => {
                self.seen_reentrant = true;
                let prev = self.inside_closure;
                self.inside_closure = true;
                self.visit_expr(&h.body, ExprPos::Return);
                if let Some(ret) = &h.ret {
                    self.visit_expr(ret, ExprPos::Value);
                }
                for arm in &h.errors {
                    self.visit_expr(&arm.body, ExprPos::Return);
                }
                for eff in &h.effects {
                    for op in &eff.operations {
                        self.visit_expr(&op.function, ExprPos::Value);
                    }
                }
                self.inside_closure = prev;
            }
            ExprKind::Perform { .. } | ExprKind::Await(_) => {
                self.seen_reentrant = true;
                e.each_child(&mut |c| self.visit_expr(c, ExprPos::Value));
            }
            ExprKind::Block(stmts, res) => {
                for s in stmts {
                    self.visit_stmt(s);
                    if self.reason.is_some() {
                        return;
                    }
                }
                self.visit_expr(res, pos);
            }
            ExprKind::If(c, t, f) => {
                self.visit_expr(c, ExprPos::Value);
                self.visit_expr(t, pos);
                self.visit_expr(f, pos);
            }
            ExprKind::Match(s, arms) => {
                self.visit_expr(s, ExprPos::Value);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.visit_expr(g, ExprPos::Value);
                    }
                    self.visit_expr(&arm.body, pos);
                }
            }
            ExprKind::List(items) | ExprKind::Tuple(items) => {
                for item in items {
                    if self.is_target(item) {
                        self.fail(EscapeReason::AliasedOrHistory);
                        return;
                    }
                    self.visit_expr(item, ExprPos::Value);
                }
            }
            ExprKind::Record(fields) | ExprKind::Dictionary(fields) => {
                for (_, v) in fields {
                    if self.is_target(v) {
                        self.fail(EscapeReason::AliasedOrHistory);
                        return;
                    }
                    self.visit_expr(v, ExprPos::Value);
                }
            }
            _ => e.each_child(&mut |c| self.visit_expr(c, ExprPos::Value)),
        }
    }

    fn visit_app(&mut self, e: &Expr) {
        let mut args = Vec::new();
        let mut head = e;
        while let ExprKind::App { func, arg, .. } = &head.kind {
            args.push(&**arg);
            head = func;
        }
        args.reverse();
        if let ExprKind::Global { module, name, .. } = &head.kind
            && self.ctx.is_reentrant_foreign(module, name)
        {
            self.seen_reentrant = true;
        }
        if args.iter().any(|a| self.is_target(a)) {
            let reason = match &head.kind {
                ExprKind::Global {
                    module,
                    name,
                    type_args,
                } => {
                    if self.ctx.is_foreign(module, name) {
                        if matches!(
                            name.as_str(),
                            "ref_make" | "ref_set" | "ref_modify" | "make" | "set"
                        ) {
                            EscapeReason::Persistence
                        } else {
                            EscapeReason::ForeignBoundary
                        }
                    } else if !type_args.is_empty() {
                        EscapeReason::GenericBoundary
                    } else {
                        EscapeReason::UnknownCallee
                    }
                }
                ExprKind::Dicts(_, _) | ExprKind::Method { .. } => EscapeReason::GenericBoundary,
                ExprKind::Con(c) if c.dicts > 0 => EscapeReason::GadtEvidence,
                ExprKind::Con(_) => EscapeReason::AliasedOrHistory,
                _ => EscapeReason::UnknownCallee,
            };
            self.fail(reason);
            return;
        }
        self.visit_expr(head, ExprPos::Value);
        for arg in args {
            self.visit_expr(arg, ExprPos::Value);
        }
    }

    fn is_allowed_match_pat(&self, pat: &Pat) -> bool {
        match (self.shape, pat) {
            (_, Pat::Wild) => true,
            (ScalarizeShape::Option { some, none }, Pat::Con(c, args)) => {
                (c.module == some.module && c.name == some.name && args.len() == 1)
                    || (c.module == none.module && c.name == none.name && args.is_empty())
            }
            (ScalarizeShape::SingleCtor(sc), Pat::Con(c, args)) => {
                c.module == sc.module && c.name == sc.name && args.len() == sc.arity
            }
            (ScalarizeShape::Tuple(k), Pat::Tuple(items)) => items.len() == *k,
            (ScalarizeShape::Record(labels), Pat::Record(fields)) => fields
                .iter()
                .all(|(l, _)| labels.iter().any(|known| known == l)),
            (_, Pat::Or(alts)) => alts.iter().all(|a| self.is_allowed_match_pat(a)),
            _ => false,
        }
    }
}
