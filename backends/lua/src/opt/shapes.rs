//! Shape inference helpers for Lua multi-return workers and local
//! scalarization (#837).

use std::collections::BTreeMap;

use flick_ir::{Constructor, Expr, ExprKind, Rep, Stmt};

use super::scalarize::{MultiReturnSpec, ScalarizeShape};

/// Infers a uniform [`ScalarizeShape`] across every return branch of `e`.
pub(crate) fn infer_return_shape(
    e: &Expr,
    self_mod: &str,
    self_name: &str,
    opt_ctors: Option<&(Constructor, Constructor)>,
) -> Option<ScalarizeShape> {
    let mut found: Option<ScalarizeShape> = None;
    collect_branch_shapes(e, Some((self_mod, self_name)), opt_ctors, None, &mut found)
        .then_some(found)
        .flatten()
}

/// Infers a uniform [`ScalarizeShape`] for a local binding's initializer `e`.
pub(crate) fn infer_value_shape(
    e: &Expr,
    opt_ctors: Option<&(Constructor, Constructor)>,
    multi_returns: &BTreeMap<(String, String), MultiReturnSpec>,
) -> Option<ScalarizeShape> {
    let mut found: Option<ScalarizeShape> = None;
    collect_branch_shapes(e, None, opt_ctors, Some(multi_returns), &mut found)
        .then_some(found)
        .flatten()
}

fn collect_branch_shapes(
    e: &Expr,
    self_fn: Option<(&str, &str)>,
    opt_ctors: Option<&(Constructor, Constructor)>,
    multi_returns: Option<&BTreeMap<(String, String), MultiReturnSpec>>,
    acc: &mut Option<ScalarizeShape>,
) -> bool {
    match &e.kind {
        ExprKind::Block(_, res) => {
            collect_branch_shapes(res, self_fn, opt_ctors, multi_returns, acc)
        }
        ExprKind::If(_, t, f) => {
            collect_branch_shapes(t, self_fn, opt_ctors, multi_returns, acc)
                && collect_branch_shapes(f, self_fn, opt_ctors, multi_returns, acc)
        }
        ExprKind::Match(_, arms) if !arms.is_empty() => arms
            .iter()
            .all(|a| collect_branch_shapes(&a.body, self_fn, opt_ctors, multi_returns, acc)),
        ExprKind::Tuple(items) if items.len() >= 2 => {
            merge_shape(acc, ScalarizeShape::Tuple(items.len()))
        }
        ExprKind::Record(fields) if !fields.is_empty() => {
            let mut labels: Vec<String> = fields.iter().map(|(l, _)| l.clone()).collect();
            labels.sort();
            labels.dedup();
            labels.len() == fields.len() && merge_shape(acc, ScalarizeShape::Record(labels))
        }
        ExprKind::Con(c) => {
            if let Some((some, none)) = opt_ctors
                && c.module == none.module
                && c.name == none.name
            {
                return merge_shape(
                    acc,
                    ScalarizeShape::Option {
                        some: some.clone(),
                        none: none.clone(),
                    },
                );
            }
            false
        }
        ExprKind::App { .. } => {
            let (head, args) = e.pure_spine();
            if let ExprKind::Con(c) = &head.kind
                && c.rep == Rep::Tagged
                && c.dicts == 0
                && args.len() == c.arity
            {
                if let Some((some, none)) = opt_ctors
                    && c.module == some.module
                    && c.name == some.name
                {
                    return merge_shape(
                        acc,
                        ScalarizeShape::Option {
                            some: some.clone(),
                            none: none.clone(),
                        },
                    );
                }
                if c.arity >= 1 {
                    return merge_shape(acc, ScalarizeShape::SingleCtor(c.clone()));
                }
            }
            if let ExprKind::Global { module, name, .. } = &head.kind {
                if self_fn.is_some_and(|(sm, sn)| sm == module && sn == name) {
                    return true;
                }
                if let Some(mrs) = multi_returns
                    && let Some(spec) = mrs.get(&(module.clone(), name.clone()))
                    && args.len() == spec.arity
                {
                    return merge_shape(acc, spec.shape.clone());
                }
            }
            false
        }
        _ => false,
    }
}

fn merge_shape(acc: &mut Option<ScalarizeShape>, next: ScalarizeShape) -> bool {
    match acc {
        None => {
            *acc = Some(next);
            true
        }
        Some(existing) => *existing == next,
    }
}

/// Checks whether every reassignment to `var binding` in `(stmts, res)`
/// produces `shape` (or updates `binding` itself as a record).
pub(crate) fn all_var_assigns_match(
    binding: &str,
    stmts: &[Stmt],
    res: &Expr,
    shape: &ScalarizeShape,
    opt_ctors: Option<&(Constructor, Constructor)>,
    multi_returns: &BTreeMap<(String, String), MultiReturnSpec>,
) -> bool {
    let mut ok = true;
    for s in stmts {
        check_stmt_assigns(binding, s, shape, opt_ctors, multi_returns, &mut ok);
    }
    check_expr_assigns(binding, res, shape, opt_ctors, multi_returns, &mut ok);
    ok
}

fn check_stmt_assigns(
    binding: &str,
    stmt: &Stmt,
    shape: &ScalarizeShape,
    opt_ctors: Option<&(Constructor, Constructor)>,
    multi_returns: &BTreeMap<(String, String), MultiReturnSpec>,
    ok: &mut bool,
) {
    match stmt {
        Stmt::Assign(target, value) if target == binding => {
            let matches_update = matches!(
                (&value.kind, shape),
                (ExprKind::Update(base, fields), ScalarizeShape::Record(labels))
                    if matches!(&base.kind, ExprKind::Local(n) | ExprKind::Var(n) if n == binding)
                        && fields.iter().all(|(l, _)| labels.iter().any(|k| k == l))
            );
            if !matches_update
                && infer_value_shape(value, opt_ctors, multi_returns).as_ref() != Some(shape)
            {
                *ok = false;
            }
            check_expr_assigns(binding, value, shape, opt_ctors, multi_returns, ok);
        }
        Stmt::Let { value, .. }
        | Stmt::Var { value, .. }
        | Stmt::Assign(_, value)
        | Stmt::Expr(value)
        | Stmt::Fun { value, .. } => {
            check_expr_assigns(binding, value, shape, opt_ctors, multi_returns, ok);
        }
    }
}

fn check_expr_assigns(
    binding: &str,
    e: &Expr,
    shape: &ScalarizeShape,
    opt_ctors: Option<&(Constructor, Constructor)>,
    multi_returns: &BTreeMap<(String, String), MultiReturnSpec>,
    ok: &mut bool,
) {
    if let ExprKind::Block(stmts, res) = &e.kind {
        for s in stmts {
            check_stmt_assigns(binding, s, shape, opt_ctors, multi_returns, ok);
        }
        check_expr_assigns(binding, res, shape, opt_ctors, multi_returns, ok);
        return;
    }
    e.each_child(&mut |c| check_expr_assigns(binding, c, shape, opt_ctors, multi_returns, ok));
}
