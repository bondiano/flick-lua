//! Expression-level observation checking for `@lua "secret"` values.

use std::collections::BTreeMap;

use flick_backend::{Diagnostic, Span as WireSpan};
use flick_ir::{BinOp, Binding, Dict, Expr, ExprKind, Foreign, TypeRef};

use super::{SecretTypes, push_unique, wire_span};
use crate::observations::LuaObservations;

/// Built-in / stdlib observation functions that inspect, format, hash, compare,
/// or serialize values (including `SavedVariables` / Fln / Json / Codec / `HashMap` / `HashSet`).
fn forbidden_generic_observation(module: &str, name: &str) -> Option<&'static str> {
    match (module, name) {
        ("Prelude" | "Show", "show") => Some("formatting (`show`)"),
        ("Prelude" | "Hash", "hash") => Some("hashing (`hash`)"),
        ("Prelude" | "Ord", "compare") => Some("ordering (`compare`)"),
        ("Prelude" | "Eq", "eq" | "equals") => Some("equality (`eq`)"),
        ("HashMap", "insert" | "get" | "remove" | "contains" | "from_list" | "singleton") => {
            Some("hashing/keying in `HashMap`")
        }
        ("HashSet", "insert" | "contains" | "remove" | "from_list" | "singleton") => {
            Some("hashing/keying in `HashSet`")
        }
        ("Fln" | "Json" | "Codec", _) => Some("serialization (`Codec`/`Json`/`Fln`)"),
        (_, "let_assert" | "letAssert" | "debug") => Some("debug formatting (`let assert`)"),
        _ => None,
    }
}

pub(super) fn check_expr(
    e: &Expr,
    secrets: &SecretTypes,
    poly_eq: &BTreeMap<(String, String), Vec<usize>>,
    foreigns: &BTreeMap<(&str, &str), &Foreign>,
    errors: &mut Vec<Diagnostic>,
) {
    let span = Some(wire_span(e.span));
    match &e.kind {
        ExprKind::Binary(op, lhs, rhs) => {
            let touches_secret = lhs
                .ty
                .as_deref()
                .is_some_and(|t| secrets.contains_secret(t))
                || rhs
                    .ty
                    .as_deref()
                    .is_some_and(|t| secrets.contains_secret(t));
            if touches_secret {
                let kind = match op {
                    BinOp::Eq | BinOp::NotEq | BinOp::Same | BinOp::NotSame => {
                        format!("comparison (`{}`)", op.symbol())
                    }
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        format!("ordering comparison (`{}`)", op.symbol())
                    }
                    BinOp::Arith(..) => format!("arithmetic (`{}`)", op.symbol()),
                    BinOp::Concat | BinOp::ListConcat => {
                        format!("concatenation (`{}`)", op.symbol())
                    }
                    BinOp::And | BinOp::Or => format!("boolean operator (`{}`)", op.symbol()),
                };
                push_unique(
                    errors,
                    format!(
                        "illegal {kind} on secret value: secret values may flow only to approved sinks"
                    ),
                    span,
                );
            }
        }
        ExprKind::Neg(_, inner)
            if inner
                .ty
                .as_deref()
                .is_some_and(|t| secrets.contains_secret(t)) =>
        {
            push_unique(
                errors,
                "illegal unary arithmetic (`-`) on secret value: secret values may flow only to approved sinks"
                    .into(),
                span,
            );
        }
        ExprKind::Global {
            module,
            name,
            type_args,
        } => {
            check_global_secret(
                module, name, type_args, span, secrets, poly_eq, foreigns, errors,
            );
        }
        ExprKind::App { .. } => {
            check_app_on_secret(e, secrets, foreigns, errors);
        }
        ExprKind::Method { dict, .. } => {
            check_dict_secret(dict, span, secrets, errors);
        }
        ExprKind::Dicts(_, dicts) => {
            for d in dicts {
                check_dict_secret(d, span, secrets, errors);
            }
        }
        _ => {}
    }
    e.each_child(&mut |child| check_expr(child, secrets, poly_eq, foreigns, errors));
}

#[allow(clippy::too_many_arguments)]
fn check_global_secret(
    module: &str,
    name: &str,
    type_args: &[TypeRef],
    span: Option<WireSpan>,
    secrets: &SecretTypes,
    poly_eq: &BTreeMap<(String, String), Vec<usize>>,
    foreigns: &BTreeMap<(&str, &str), &Foreign>,
    errors: &mut Vec<Diagnostic>,
) {
    if let Some(indices) = poly_eq.get(&(module.to_owned(), name.to_owned())) {
        for &idx in indices {
            if type_args
                .get(idx)
                .is_some_and(|t| secrets.contains_secret(t))
            {
                push_unique(
                    errors,
                    format!(
                        "illegal generic equality observation on secret value via `{module}.{name}`"
                    ),
                    span,
                );
            }
        }
    }
    if let Some(kind) = forbidden_generic_observation(module, name) {
        let observed_arg = match (module, name) {
            // For HashMap, type_args[0] is the key type (hashed/compared);
            // storing a secret as the *value* (type_args[1]) does not observe it.
            ("HashMap", _) => type_args
                .first()
                .is_some_and(|t| secrets.contains_secret(t)),
            _ => type_args.iter().any(|t| secrets.contains_secret(t)),
        };
        if observed_arg {
            push_unique(
                errors,
                format!(
                    "illegal {kind} on secret value via `{module}.{name}`: \
                     secret values may flow only to approved sinks"
                ),
                span,
            );
        }
    }
    // Catch calls to `flick:rt` `letAssert` / `show` / `hash` / `equals` / `compare`
    // instantiated with a secret type.
    if let Some(f) = foreigns.get(&(module, name))
        && let Binding::Module { from, name: exp } = &f.binding
        && from.starts_with("flick:")
        && matches!(
            exp.as_str(),
            "letAssert"
                | "equals"
                | "compare"
                | "hash"
                | "show"
                | "hashMapInsert"
                | "hashMapGet"
                | "hashSetInsert"
                | "hashSetContains"
        )
        && type_args.iter().any(|t| secrets.contains_secret(t))
    {
        push_unique(
            errors,
            format!(
                "illegal kernel observation (`{from}:{exp}`) on secret value: \
                 secret values may flow only to approved sinks"
            ),
            span,
        );
    }
}

/// Checks full/partial applications of unapproved foreign functions or `letAssert`
/// whose argument expression carries a secret type (e.g., polymorphic foreign sink
/// like `print : a -> Unit` called with a `SecretHealth`).
fn check_app_on_secret(
    e: &Expr,
    secrets: &SecretTypes,
    foreigns: &BTreeMap<(&str, &str), &Foreign>,
    errors: &mut Vec<Diagnostic>,
) {
    let mut args = Vec::new();
    let mut head = e;
    while let ExprKind::App { func, arg, .. } = &head.kind {
        args.push(&**arg);
        head = func;
    }
    if let ExprKind::Dicts(inner, _) = &head.kind {
        head = inner;
    }
    let ExprKind::Global { module, name, .. } = &head.kind else {
        return;
    };
    args.reverse();
    let Some(f) = foreigns.get(&(module.as_str(), name.as_str())) else {
        return;
    };
    if let Binding::Module { from, name: exp } = &f.binding
        && from.starts_with("flick:")
    {
        if matches!(
            exp.as_str(),
            "letAssert" | "show" | "hash" | "equals" | "compare"
        ) && args
            .iter()
            .any(|a| a.ty.as_deref().is_some_and(|t| secrets.contains_secret(t)))
        {
            push_unique(
                errors,
                format!(
                    "illegal runtime observation (`{from}:{exp}`) on secret value: \
                     secret values may flow only to approved sinks"
                ),
                Some(wire_span(e.span)),
            );
        }
        return;
    }
    let obs = LuaObservations::parse(f);
    for (i, arg) in args.iter().enumerate() {
        if i < f.arity
            && arg
                .ty
                .as_deref()
                .is_some_and(|t| secrets.contains_secret(t))
            && !obs.accepts_secret_arg(i)
        {
            push_unique(
                errors,
                format!(
                    "secret value passed to unapproved foreign sink `{module}.{name}` (parameter {i}): \
                     mark approved sinks with `secret_sink` or `secret_arg {i}`"
                ),
                Some(wire_span(arg.span)),
            );
        }
    }
}

fn check_dict_secret(
    dict: &Dict,
    span: Option<WireSpan>,
    secrets: &SecretTypes,
    errors: &mut Vec<Diagnostic>,
) {
    match dict {
        Dict::Instance { name, args, .. } => {
            let forbidden = name.starts_with("Eq")
                || name.starts_with("Ord")
                || name.starts_with("Hash")
                || name.starts_with("Show")
                || name.starts_with("Codec")
                || name.contains("Eq$")
                || name.contains("Ord$")
                || name.contains("Hash$")
                || name.contains("Show$");
            if forbidden
                && secrets
                    .types
                    .iter()
                    .any(|(_, ty_name)| name.contains(ty_name.as_str()))
            {
                push_unique(
                    errors,
                    format!("illegal generic dictionary `{name}` observing a secret value"),
                    span,
                );
            }
            for a in args {
                check_dict_secret(a, span, secrets, errors);
            }
        }
        Dict::Structural { fields, .. } => {
            for f in fields {
                check_dict_secret(f, span, secrets, errors);
            }
        }
        Dict::Super { dict, .. } => check_dict_secret(dict, span, secrets, errors),
        _ => {}
    }
}
