//! Lua `List.map` / `List.filter` traversal lowering and metamethod-barrier
//! checks (#836).
//!
//! - Matches built-in list combinators strictly by `@lang` role (`Lang::ListMap`,
//!   `Lang::ListFilter`), NEVER by textual name, so user-defined or shadowed
//!   `map` / `filter` functions keep their normal fallback paths.
//! - Lowers eligible `List.map (fun x -> body) xs` and `List.filter (fun x -> pred) xs`
//!   into strict `ExprKind::Generate { strict: true, sync: false, limit: None }`
//!   traversals, preserving source order, field reads, captured locals, and
//!   nested `Option` payloads.
//! - Strictly declines fusion across foreign metamethod barriers (`__index` on
//!   opaque host types, sensitive foreign calls, or `Handle` boundaries) and
//!   across non-total stages where intermediate failures or divergence could
//!   reorder.

use std::collections::BTreeSet;
use std::mem;

use flick_backend_support::Known;
use flick_ir::{
    Expr, ExprKind, IrType, ItemKind, Lang, Lit, Module, Pat, Span, Stage, Stmt, TypeRef,
};

/// Marks untyped `xs` arguments of `@lang list_map` / `@lang list_filter` calls
/// with `List` before shared IR projection/fusion passes rewrite the call.
pub(crate) fn stamp_list_combinator_sources(module: &mut Module, known: &Known<'_>) {
    let Some((lm, ln)) = known.get(Lang::List) else {
        return;
    };
    let list_ty = TypeRef::new(IrType::Named {
        module: lm.to_owned(),
        name: ln.to_owned(),
        args: vec![TypeRef::new(IrType::Tuple(Vec::new()))],
    });
    for item in &mut module.items {
        let stamp = |body: &mut Expr| stamp_expr_list_sources(body, known, &list_ty);
        match &mut item.kind {
            ItemKind::Value { body, .. } | ItemKind::Destructure { body, .. } => stamp(body),
            ItemKind::Instance { methods, .. } => {
                for (_, m) in methods {
                    stamp(m);
                }
            }
            ItemKind::Foreign(_) | ItemKind::Constructor(_) | ItemKind::Service { .. } => {}
        }
    }
}

fn stamp_expr_list_sources(e: &mut Expr, known: &Known<'_>, list_ty: &TypeRef) {
    e.each_child_mut(&mut |c| stamp_expr_list_sources(c, known, list_ty));
    if let ExprKind::App {
        func,
        arg: xs,
        stage: Stage::Pure,
        ..
    } = &mut e.kind
        && xs.ty.is_none()
        && let ExprKind::App {
            func: head,
            stage: Stage::Pure,
            arg_first: false,
            ..
        } = &func.kind
        && let ExprKind::Global { module, name, .. } = &head.kind
        && (known.is(Lang::ListMap, module, name) || known.is(Lang::ListFilter, module, name))
    {
        xs.ty = Some(list_ty.clone());
    }
}

/// Lowers eligible `List.map` and `List.filter` calls with pure inline lambdas
/// into strict list-traversal `Generate` nodes, and performs barrier-checked
/// strict list fusion where proven safe. Returns how many traversals were
/// lowered.
pub(crate) fn lower_list_traversals(
    module: &mut Module,
    known: &Known<'_>,
    sensitive_foreigns: &BTreeSet<(String, String)>,
    sensitive_values: &BTreeSet<(String, String)>,
    opaque_types: &BTreeSet<(String, String)>,
) -> usize {
    let mut fresh = 0_usize;
    let mut count = 0_usize;
    for item in &mut module.items {
        let mut run = |body: &mut Expr| {
            rewrite_expr(
                body,
                known,
                sensitive_foreigns,
                sensitive_values,
                opaque_types,
                &mut fresh,
                &mut count,
            );
        };
        match &mut item.kind {
            ItemKind::Value { body, .. } | ItemKind::Destructure { body, .. } => run(body),
            ItemKind::Instance { methods, .. } => {
                for (_, m) in methods {
                    run(m);
                }
            }
            ItemKind::Foreign(_) | ItemKind::Constructor(_) | ItemKind::Service { .. } => {}
        }
    }
    count
}

fn rewrite_expr(
    e: &mut Expr,
    known: &Known<'_>,
    sensitive_foreigns: &BTreeSet<(String, String)>,
    sensitive_values: &BTreeSet<(String, String)>,
    opaque_types: &BTreeSet<(String, String)>,
    fresh: &mut usize,
    count: &mut usize,
) {
    e.each_child_mut(&mut |c| {
        rewrite_expr(
            c,
            known,
            sensitive_foreigns,
            sensitive_values,
            opaque_types,
            fresh,
            count,
        );
    });
    if try_lower_list_combinator(
        e,
        known,
        sensitive_foreigns,
        sensitive_values,
        opaque_types,
        fresh,
    ) {
        *count += 1;
    }
}

#[allow(clippy::too_many_lines, reason = "list combinator lowering and fusion")]
fn try_lower_list_combinator(
    e: &mut Expr,
    known: &Known<'_>,
    sensitive_foreigns: &BTreeSet<(String, String)>,
    sensitive_values: &BTreeSet<(String, String)>,
    opaque_types: &BTreeSet<(String, String)>,
    fresh: &mut usize,
) -> bool {
    let span = e.span;
    let out_ty = e.ty.clone();
    let ExprKind::App {
        func,
        arg: xs,
        stage: Stage::Pure,
        ..
    } = &mut e.kind
    else {
        return false;
    };
    let ExprKind::App {
        func: head,
        arg: f,
        stage: Stage::Pure,
        arg_first: false,
    } = &mut func.kind
    else {
        return false;
    };
    let ExprKind::Global {
        module,
        name,
        type_args,
    } = &head.kind
    else {
        return false;
    };
    let is_map = known.is(Lang::ListMap, module, name);
    let is_filter = known.is(Lang::ListFilter, module, name);
    if !is_map && !is_filter {
        return false;
    }
    // Only inline pure 1-parameter lambdas with simple irrefutable patterns
    // and no early `?` unwrap (`exits`) or handler boundaries.
    let ExprKind::Lambda { params, body } = &f.kind else {
        return false;
    };
    let [param] = params.as_slice() else {
        return false;
    };
    if param.stage != Stage::Pure || !is_simple_pat(&param.pat) || has_unwrap_or_barrier(body) {
        return false;
    }

    // Check if `xs` is ALREADY a strict `Generate` (for contract-preserving
    // fusion). Only fuse when BOTH sides have no metamethod/sensitive barrier
    // AND at least one side is proven total (preserving intermediate failure
    // and divergence order!).
    if matches!(
        &xs.kind,
        ExprKind::Generate {
            strict: true,
            sync: false,
            limit: None,
            ..
        }
    ) {
        if has_lua_barrier(xs, sensitive_foreigns, sensitive_values, opaque_types)
            || has_lua_barrier(body, sensitive_foreigns, sensitive_values, opaque_types)
        {
            return false;
        }
        // Only fuse when the outer callback is pure/total (cannot fail or
        // diverge) OR the inner generator is pure/total, and single-yield.
        let inner_total = is_strict_gen_total(xs, opaque_types);
        let cb_total = is_total_pure(body, opaque_types);
        if (inner_total || cb_total) && yields_count_gen(xs) == 1 {
            let mut generate = mem::replace(&mut **xs, unit_expr(span));
            let pat = param.pat.clone();
            let binder_types = param.binder_types.clone();
            let cb_body = (**body).clone();
            if let ExprKind::Generate { body: gen_body, .. } = &mut generate.kind {
                fuse_yield(gen_body, is_map, &pat, &binder_types, &cb_body, fresh);
            }
            generate.ty = out_ty;
            *e = generate;
            return true;
        }
        // Otherwise still lower the outer `List.map`/`List.filter` into its
        // own sequential strict loop (materializing the inner list first so
        // strict failure order is 100% preserved!).
    }

    let elem_ty = match type_args.as_slice() {
        [a, ..] => Some(a.clone()),
        _ => list_elem_ty(xs.ty.as_ref()),
    };
    let mut source = mem::replace(&mut **xs, unit_expr(span));
    if source.ty.is_none()
        && let Some((lm, ln)) = known.get(Lang::List)
    {
        let item_ty = elem_ty
            .clone()
            .unwrap_or_else(|| TypeRef::new(IrType::Tuple(Vec::new())));
        source.ty = Some(TypeRef::new(IrType::Named {
            module: lm.to_owned(),
            name: ln.to_owned(),
            args: vec![item_ty],
        }));
    }
    let pat = param.pat.clone();
    let binder_types = if !param.binder_types.is_empty() {
        param.binder_types.clone()
    } else if let (Pat::Bind(n), Some(t)) = (&pat, elem_ty.clone()) {
        vec![(n.clone(), t)]
    } else {
        Vec::new()
    };
    let body_expr = (**body).clone();

    let loop_body = if is_map {
        Expr::new(ExprKind::Yield(Box::new(body_expr)), span)
    } else {
        // `List.filter`: bind element so `pred` and `Yield` read the same local
        // without duplicating side effects.
        let v = if let Pat::Bind(n) = &pat {
            n.clone()
        } else {
            *fresh += 1;
            format!("$flt{fresh}")
        };
        Expr::new(
            ExprKind::If(
                Box::new(body_expr),
                Box::new(Expr::new(
                    ExprKind::Yield(Box::new(Expr::with_ty(
                        ExprKind::Local(v),
                        span,
                        elem_ty.clone(),
                    ))),
                    span,
                )),
                Box::new(unit_expr(span)),
            ),
            span,
        )
    };
    let each_pat = if !is_map && !matches!(pat, Pat::Bind(_)) {
        // Preserve wild/unit pat if filter predicate ignored its arg.
        let v = format!("$flt{fresh}");
        Pat::Bind(v)
    } else {
        pat
    };
    let each = Expr::new(
        ExprKind::Each {
            stop: None,
            pat: each_pat,
            binder_types,
            source: Box::new(source),
            body: Box::new(loop_body),
        },
        span,
    );
    *e = Expr::with_ty(
        ExprKind::Generate {
            body: Box::new(each),
            strict: true,
            sync: false,
            limit: None,
        },
        span,
        out_ty,
    );
    true
}

fn fuse_yield(
    e: &mut Expr,
    is_map: bool,
    pat: &Pat,
    binder_types: &[(String, TypeRef)],
    cb_body: &Expr,
    fresh: &mut usize,
) {
    match &mut e.kind {
        ExprKind::Yield(val) => {
            let at = val.span;
            let elem_ty = val.ty.clone();
            let yielded = mem::replace(&mut **val, unit_expr(at));
            let bt = if !binder_types.is_empty() {
                binder_types.to_vec()
            } else if let (Pat::Bind(n), Some(t)) = (pat, elem_ty.clone()) {
                vec![(n.clone(), t)]
            } else {
                Vec::new()
            };
            if is_map {
                let mapped = Expr::with_ty(
                    ExprKind::Block(
                        vec![Stmt::let_typed(pat.clone(), bt, yielded)],
                        Box::new(cb_body.clone()),
                    ),
                    at,
                    cb_body.ty.clone(),
                );
                *e = Expr::new(ExprKind::Yield(Box::new(mapped)), at);
            } else {
                let v = if let Pat::Bind(n) = pat {
                    n.clone()
                } else {
                    *fresh += 1;
                    format!("$flt{fresh}")
                };
                let keep = Expr::new(
                    ExprKind::If(
                        Box::new(cb_body.clone()),
                        Box::new(Expr::new(
                            ExprKind::Yield(Box::new(Expr::with_ty(
                                ExprKind::Local(v.clone()),
                                at,
                                elem_ty.clone(),
                            ))),
                            at,
                        )),
                        Box::new(unit_expr(at)),
                    ),
                    at,
                );
                let stmt = Stmt::let_typed(Pat::Bind(v), bt, yielded);
                *e = Expr::new(ExprKind::Block(vec![stmt], Box::new(keep)), at);
            }
        }
        ExprKind::Generate { .. } | ExprKind::Lambda { .. } => {}
        _ => e.each_child_mut(&mut |c| fuse_yield(c, is_map, pat, binder_types, cb_body, fresh)),
    }
}

/// True if `e` touches any Lua metamethod-observable read (field read on an
/// opaque/generic type), sensitive foreign binding, or `Handle`.
pub(crate) fn has_lua_barrier(
    e: &Expr,
    sensitive_foreigns: &BTreeSet<(String, String)>,
    sensitive_values: &BTreeSet<(String, String)>,
    opaque_types: &BTreeSet<(String, String)>,
) -> bool {
    match &e.kind {
        ExprKind::Handle(_) | ExprKind::Perform { .. } | ExprKind::Await(_) => return true,
        ExprKind::Global { module, name, .. } => {
            let key = (module.clone(), name.clone());
            if sensitive_foreigns.contains(&key) || sensitive_values.contains(&key) {
                return true;
            }
        }
        ExprKind::Field(base, _)
            if !opaque_types.is_empty()
                && base
                    .ty
                    .as_deref()
                    .is_none_or(|ty| type_may_be_opaque(ty, opaque_types, 0)) =>
        {
            return true;
        }
        _ => {}
    }
    let mut found = false;
    e.each_child(&mut |c| {
        found |= has_lua_barrier(c, sensitive_foreigns, sensitive_values, opaque_types);
    });
    found
}

fn type_may_be_opaque(ty: &IrType, opaque: &BTreeSet<(String, String)>, depth: usize) -> bool {
    if depth >= 24 {
        return true;
    }
    match ty {
        IrType::Named { module, name, args } => {
            opaque.contains(&(module.clone(), name.clone()))
                || args
                    .iter()
                    .any(|a| type_may_be_opaque(a, opaque, depth + 1))
        }
        IrType::App { head, args } => {
            type_may_be_opaque(head, opaque, depth + 1)
                || args
                    .iter()
                    .any(|a| type_may_be_opaque(a, opaque, depth + 1))
        }
        IrType::Tuple(items) => items
            .iter()
            .any(|i| type_may_be_opaque(i, opaque, depth + 1)),
        IrType::Record { fields, .. } => fields
            .iter()
            .any(|(_, v)| type_may_be_opaque(v, opaque, depth + 1)),
        IrType::Forall { body, .. } | IrType::Exists { body, .. } => {
            type_may_be_opaque(body, opaque, depth + 1)
        }
        IrType::Var(_) => true,
        IrType::Fun { .. } => false,
    }
}

fn is_simple_pat(pat: &Pat) -> bool {
    matches!(pat, Pat::Bind(_) | Pat::Wild | Pat::Lit(Lit::Unit))
}

fn has_unwrap_or_barrier(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Unwrap(_) | ExprKind::Handle(_) | ExprKind::LoopExit { .. } => return true,
        ExprKind::Lambda { .. } | ExprKind::Task(_) => return false,
        _ => {}
    }
    let mut found = false;
    e.each_child(&mut |c| found |= has_unwrap_or_barrier(c));
    found
}

fn is_strict_gen_total(e: &Expr, opaque: &BTreeSet<(String, String)>) -> bool {
    let ExprKind::Generate { body, .. } = &e.kind else {
        return false;
    };
    is_gen_body_total(body, opaque)
}

fn is_gen_body_total(e: &Expr, opaque: &BTreeSet<(String, String)>) -> bool {
    match &e.kind {
        ExprKind::Yield(v) => is_total_pure(v, opaque),
        ExprKind::Each { source, body, .. } => {
            is_total_pure(source, opaque) && is_gen_body_total(body, opaque)
        }
        ExprKind::If(c, t, f) => {
            is_total_pure(c, opaque) && is_gen_body_total(t, opaque) && is_gen_body_total(f, opaque)
        }
        ExprKind::Block(stmts, tail) => {
            stmts.iter().all(|s| match s {
                Stmt::Let { value, .. }
                | Stmt::Var { value, .. }
                | Stmt::Assign(_, value)
                | Stmt::Expr(value) => is_total_pure(value, opaque),
                Stmt::Fun { .. } => false,
            }) && is_gen_body_total(tail, opaque)
        }
        _ => is_total_pure(e, opaque),
    }
}

/// Conservative totality predicate: no calls, no loops, no opaque field reads,
/// no partial ops.
fn is_total_pure(e: &Expr, opaque: &BTreeSet<(String, String)>) -> bool {
    match &e.kind {
        ExprKind::Lit(_)
        | ExprKind::Local(_)
        | ExprKind::Global { .. }
        | ExprKind::Con(_)
        | ExprKind::Label(_)
        | ExprKind::Lambda { .. } => true,
        ExprKind::Tuple(items) | ExprKind::List(items) => {
            items.iter().all(|i| is_total_pure(i, opaque))
        }
        ExprKind::Record(fields) => fields.iter().all(|(_, v)| is_total_pure(v, opaque)),
        ExprKind::Field(inner, _) => {
            is_total_pure(inner, opaque)
                && (opaque.is_empty()
                    || inner
                        .ty
                        .as_deref()
                        .is_some_and(|t| !type_may_be_opaque(t, opaque, 0)))
        }
        ExprKind::Not(inner) | ExprKind::Neg(_, inner) => is_total_pure(inner, opaque),
        ExprKind::Binary(op, l, r) => {
            !matches!(
                op,
                flick_ir::BinOp::Arith(
                    flick_ir::Arith::Div | flick_ir::Arith::Rem | flick_ir::Arith::Pow,
                    flick_ir::Num::BigInt
                )
            ) && is_total_pure(l, opaque)
                && is_total_pure(r, opaque)
        }
        ExprKind::If(c, t, f) => {
            is_total_pure(c, opaque) && is_total_pure(t, opaque) && is_total_pure(f, opaque)
        }
        ExprKind::Block(stmts, res) => {
            stmts.iter().all(|s| match s {
                Stmt::Let { value, .. } | Stmt::Expr(value) => is_total_pure(value, opaque),
                _ => false,
            }) && is_total_pure(res, opaque)
        }
        ExprKind::App { .. } => {
            let (head, args) = e.pure_spine();
            matches!(head.kind, ExprKind::Con(_))
                && args.into_iter().all(|a| is_total_pure(a, opaque))
        }
        _ => false,
    }
}

fn yields_count_gen(e: &Expr) -> usize {
    let ExprKind::Generate { body, .. } = &e.kind else {
        return 0;
    };
    yields_count(body)
}

fn yields_count(e: &Expr) -> usize {
    match &e.kind {
        ExprKind::Yield(_) => 1,
        ExprKind::Generate { .. } | ExprKind::Lambda { .. } => 0,
        _ => {
            let mut n = 0;
            e.each_child(&mut |c| n += yields_count(c));
            n
        }
    }
}

fn list_elem_ty(ty: Option<&TypeRef>) -> Option<TypeRef> {
    match ty.map(|t| &**t) {
        Some(IrType::Named { args, .. }) if args.len() == 1 => Some(args[0].clone()),
        _ => None,
    }
}

fn unit_expr(span: Span) -> Expr {
    Expr::new(ExprKind::Lit(Lit::Unit), span)
}
