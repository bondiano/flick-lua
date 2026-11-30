//! Blizzard Midnight combat-state secret value checking for `flick/lua`.
//!
//! Secret types are declared as opaque nominal host types annotated with
//! `@lua "secret"` (using Flick's backend type-form attribute pipeline).
//! Secret values may flow untouched through Flick code into approved sinks
//! (`secret_sink` / `secret_arg i`), while illegal generic observations
//! (`==`, `!=`, `===`, `!==`, `<`, arithmetic, hashing, formatting,
//! serialization, derived/manual `Eq`/`Ord`/`Hash`/`Show` instances,
//! polymorphic equality bypasses, and unapproved foreign sinks) are rejected
//! with `P012` at their exact source spans.

mod expr;

use std::collections::{BTreeMap, BTreeSet};

use flick_backend::{Diagnostic, Span as WireSpan};
use flick_ir::{BinOp, Binding, Expr, ExprKind, Foreign, IrType, ItemKind, Program, TypeDecl};

use crate::observations::LuaObservations;
use crate::reach::Reached;
use crate::refusal;

const MAX_TYPE_DEPTH: usize = 32;

/// Set of `(module, type_name)` declared with `@lua "secret"`.
#[derive(Debug, Clone, Default)]
pub(crate) struct SecretTypes {
    pub(super) types: BTreeSet<(String, String)>,
}

impl SecretTypes {
    /// Collects all `@lua "secret"` types and validates every `@lua "..."`
    /// type-form attribute in `program` (failing closed on unknown forms,
    /// non-opaque secret types, static combat capabilities, and restricted
    /// snippets).
    pub(crate) fn collect_and_validate(program: &Program, errors: &mut Vec<Diagnostic>) -> Self {
        let mut types = BTreeSet::new();
        for module in &program.modules {
            for decl in &module.types {
                validate_type_forms(&module.name, decl, &mut types, errors);
            }
        }
        Self { types }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    pub(crate) fn is_secret_named(&self, module: &str, name: &str) -> bool {
        self.types.iter().any(|(m, n)| m == module && n == name)
    }

    /// True if `ty` is or structurally contains any `@lua "secret"` type.
    pub(crate) fn contains_secret(&self, ty: &IrType) -> bool {
        if self.types.is_empty() {
            return false;
        }
        self.contains_depth(ty, 0)
    }

    fn contains_depth(&self, ty: &IrType, depth: usize) -> bool {
        if depth >= MAX_TYPE_DEPTH {
            return false;
        }
        match ty {
            IrType::Named { module, name, args } => {
                self.is_secret_named(module, name)
                    || args.iter().any(|a| self.contains_depth(a, depth + 1))
            }
            IrType::App { head, args } => {
                self.contains_depth(head, depth + 1)
                    || args.iter().any(|a| self.contains_depth(a, depth + 1))
            }
            IrType::Tuple(items) => items.iter().any(|i| self.contains_depth(i, depth + 1)),
            IrType::Record { fields, .. } => fields
                .iter()
                .any(|(_, v)| self.contains_depth(v, depth + 1)),
            IrType::Fun { param, result, .. } => {
                self.contains_depth(param, depth + 1) || self.contains_depth(result, depth + 1)
            }
            IrType::Forall { body, .. } | IrType::Exists { body, .. } => {
                self.contains_depth(body, depth + 1)
            }
            IrType::Var(_) => false,
        }
    }
}

fn validate_type_forms(
    module: &str,
    decl: &TypeDecl,
    secrets: &mut BTreeSet<(String, String)>,
    errors: &mut Vec<Diagnostic>,
) {
    for form in &decl.foreign_forms {
        if form.attr != "lua" {
            continue;
        }
        match form.form.as_str() {
            "secret" => {
                if !decl.constructors.is_empty() || decl.alias.is_some() || decl.error {
                    push_unique(
                        errors,
                        format!(
                            "`@lua \"secret\"` on `{module}.{}` requires an opaque nominal type \
                             with no constructors and no alias",
                            decl.name
                        ),
                        None,
                    );
                } else {
                    secrets.insert((module.to_owned(), decl.name.clone()));
                }
            }
            "combat_capability" | "stale_combat_capability" => {
                push_unique(
                    errors,
                    format!(
                        "`@lua \"{}\"` on `{module}.{}` is refused: static combat capabilities \
                         can become stale and never bypass runtime combat/taint checks",
                        form.form, decl.name
                    ),
                    None,
                );
            }
            "restricted_snippet" => {
                push_unique(
                    errors,
                    format!(
                        "`@lua \"restricted_snippet\"` on `{module}.{}` is refused: \
                         ordinary Flick code cannot be emitted as a WoW restricted secure snippet",
                        decl.name
                    ),
                    None,
                );
            }
            other => {
                push_unique(
                    errors,
                    format!(
                        "unknown `@lua \"{other}\"` type-form attribute on `{module}.{}`: \
                         expected `@lua \"secret\"`",
                        decl.name
                    ),
                    None,
                );
            }
        }
    }
}

pub(super) fn wire_span(span: flick_ir::Span) -> WireSpan {
    WireSpan {
        file: span.file.index(),
        start: span.start,
        end: span.end,
    }
}

pub(super) fn push_unique(errors: &mut Vec<Diagnostic>, message: String, span: Option<WireSpan>) {
    if !errors
        .iter()
        .any(|d| d.message == message && d.span.as_ref() == span.as_ref())
    {
        errors.push(refusal(message, span, vec![]));
    }
}

/// Checks every reached item in `program` for illegal generic observations of
/// `@lua "secret"` values, reporting diagnostics at exact source locations.
pub(crate) fn check(
    program: &Program,
    reached: &Reached,
    secrets: &SecretTypes,
    errors: &mut Vec<Diagnostic>,
) {
    if secrets.is_empty() {
        return;
    }
    let poly_eq = collect_poly_eq_items(program);
    let foreigns = collect_foreigns(program);
    for &(mi, ii) in reached.keys() {
        let module = &program.modules[mi];
        let item = &module.items[ii];
        match &item.kind {
            ItemKind::Instance { info, methods } => {
                check_instance(info, item.span, secrets, errors);
                for (_, body) in methods {
                    expr::check_expr(body, secrets, &poly_eq, &foreigns, errors);
                }
            }
            ItemKind::Foreign(f) => {
                check_foreign_sinks(f, item.span, secrets, errors);
                if let Some(catch) = &f.catch {
                    expr::check_expr(catch, secrets, &poly_eq, &foreigns, errors);
                }
            }
            ItemKind::Value { body, .. } | ItemKind::Destructure { body, .. } => {
                expr::check_expr(body, secrets, &poly_eq, &foreigns, errors);
            }
            ItemKind::Constructor(_) | ItemKind::Service { .. } => {}
        }
    }
}

fn collect_foreigns(program: &Program) -> BTreeMap<(&str, &str), &Foreign> {
    let mut out = BTreeMap::new();
    for m in &program.modules {
        for item in &m.items {
            if let ItemKind::Foreign(f) = &item.kind {
                out.insert((m.name.as_str(), f.name.as_str()), f);
            }
        }
    }
    out
}

/// Collects polymorphic functions whose bodies perform builtin equality
/// (`==`/`!=`/`===`/`!==`) on a quantified type parameter (bypassing `Eq`),
/// returning the set of observed `type_params` indices per `(module, name)`.
fn collect_poly_eq_items(program: &Program) -> BTreeMap<(String, String), Vec<usize>> {
    let mut out = BTreeMap::new();
    for m in &program.modules {
        for item in &m.items {
            if let ItemKind::Value {
                name,
                type_params,
                body,
                ..
            } = &item.kind
                && !type_params.is_empty()
            {
                let mut vars = BTreeSet::new();
                find_eq_type_vars(body, &mut vars);
                if !vars.is_empty() {
                    let indices: Vec<usize> = type_params
                        .iter()
                        .enumerate()
                        .filter_map(|(i, tp)| vars.contains(tp.as_str()).then_some(i))
                        .collect();
                    if !indices.is_empty() {
                        out.insert((m.name.clone(), name.clone()), indices);
                    }
                }
            }
        }
    }
    out
}

fn find_eq_type_vars<'a>(e: &'a Expr, out: &mut BTreeSet<&'a str>) {
    if let ExprKind::Binary(BinOp::Eq | BinOp::NotEq | BinOp::Same | BinOp::NotSame, l, r) = &e.kind
    {
        if let Some(ty) = l.ty.as_deref() {
            collect_type_vars(ty, out);
        }
        if let Some(ty) = r.ty.as_deref() {
            collect_type_vars(ty, out);
        }
    }
    e.each_child(&mut |c| find_eq_type_vars(c, out));
}

fn collect_type_vars<'a>(ty: &'a IrType, out: &mut BTreeSet<&'a str>) {
    match ty {
        IrType::Var(v) => {
            out.insert(v.as_str());
        }
        IrType::Named { args, .. } => {
            for a in args {
                collect_type_vars(a, out);
            }
        }
        IrType::App { head, args } => {
            collect_type_vars(head, out);
            for a in args {
                collect_type_vars(a, out);
            }
        }
        IrType::Tuple(items) => {
            for i in items {
                collect_type_vars(i, out);
            }
        }
        IrType::Record { fields, .. } => {
            for (_, v) in fields {
                collect_type_vars(v, out);
            }
        }
        IrType::Fun { param, result, .. } => {
            collect_type_vars(param, out);
            collect_type_vars(result, out);
        }
        IrType::Forall { body, .. } | IrType::Exists { body, .. } => collect_type_vars(body, out),
    }
}

/// Refuses `Eq`, `Ord`, `Hash`, `Show`, `Codec`, `Json`, `Fln` instances
/// (derived or manual) over a `@lua "secret"` type.
fn check_instance(
    info: &flick_ir::InstanceInfo,
    span: flick_ir::Span,
    secrets: &SecretTypes,
    errors: &mut Vec<Diagnostic>,
) {
    let forbidden_class = matches!(
        info.class.1.as_str(),
        "Eq" | "Ord" | "Hash" | "Show" | "Codec" | "ToJson" | "FromJson"
    );
    if !forbidden_class {
        return;
    }
    let mentions_secret = secrets
        .types
        .iter()
        .any(|(_, name)| info.name.contains(name.as_str()));
    if mentions_secret {
        push_unique(
            errors,
            format!(
                "illegal observation of secret value: cannot implement or derive `{}` (`{}`)",
                info.class.1, info.name
            ),
            Some(wire_span(span)),
        );
    }
}

/// Refuses passing a secret-typed parameter into a foreign binding that is not
/// explicitly marked as an approved secret sink (`secret_sink` / `secret_arg i`).
fn check_foreign_sinks(
    foreign: &Foreign,
    span: flick_ir::Span,
    secrets: &SecretTypes,
    errors: &mut Vec<Diagnostic>,
) {
    // Kernel internal helpers are checked via expression observation sites below.
    if let Binding::Module { from, .. } = &foreign.binding
        && from.starts_with("flick:")
    {
        return;
    }
    let Some(ty) = foreign.ty.as_deref() else {
        return;
    };
    let obs = LuaObservations::parse(foreign);
    let (params, _) = ty.fun_stages();
    for (i, (param, _)) in params.iter().take(foreign.arity).enumerate() {
        if secrets.contains_secret(param) && !obs.accepts_secret_arg(i) {
            push_unique(
                errors,
                format!(
                    "secret value passed to unapproved foreign binding `{}` (parameter {i}): \
                     mark approved host sinks with `secret_sink` or `secret_arg {i}`",
                    foreign.name
                ),
                Some(wire_span(span)),
            );
        }
    }
}
