//! Explicit Lua escape and ABI boundary analysis (#837).
//!
//! Classifies temporary local allocations (`Record`, `Tuple`, `Option`/ADT,
//! and loop-embedded `Closure`s) as [`EscapeStatus::NonEscaping`] or
//! [`EscapeStatus::Escaping`] with an exact [`EscapeReason`] and source `Span`.
//! Every boundary that can observe storage, identity, host metatables, secret
//! payloads, GADT evidence, reentrancy, or generic/foreign ABI forces
//! canonical materialization.

use std::collections::{BTreeMap, BTreeSet};

use flick_backend_support::Known;
use flick_ffi::ffi::observations::ReentrancyMode;
use flick_ir::{
    Constructor, Expr, ExprKind, Foreign, IrType, ItemKind, Lang, Pat, Program, Rep, Stmt,
};

use crate::observations::LuaObservations;
use crate::secrets::SecretTypes;

use super::escape_scan::{check_value_payload_reasons, scan_local_uses};
use super::hoist::scan_closure_body;
use super::report::{AllocationKind, EscapeReason, EscapeStatus};
use super::scalarize::ScalarizeShape;

/// Program-level facts consulted by escape classification.
pub(crate) struct EscapeContext<'p> {
    pub known: Known<'p>,
    pub secrets: SecretTypes,
    pub opaque_types: BTreeSet<(String, String)>,
    pub sensitive_foreigns: BTreeSet<(String, String)>,
    pub sensitive_values: BTreeSet<(String, String)>,
    pub foreigns: BTreeMap<(String, String), &'p Foreign>,
    pub host_exports: BTreeSet<(String, String)>,
}

impl<'p> EscapeContext<'p> {
    pub(crate) fn new(
        program: &'p Program,
        sensitive_foreigns: BTreeSet<(String, String)>,
        sensitive_values: BTreeSet<(String, String)>,
        opaque_types: BTreeSet<(String, String)>,
    ) -> Self {
        let mut dummy_errors = Vec::new();
        let secrets = SecretTypes::collect_and_validate(program, &mut dummy_errors);
        let mut foreigns = BTreeMap::new();
        let mut host_exports = BTreeSet::new();
        for module in &program.modules {
            for h in &module.exports.host {
                host_exports.insert((module.name.clone(), h.name.clone()));
            }
            for item in &module.items {
                if let ItemKind::Foreign(f) = &item.kind {
                    foreigns.insert((module.name.clone(), f.name.clone()), f);
                }
            }
        }
        Self {
            known: Known::of(&program.lang),
            secrets,
            opaque_types,
            sensitive_foreigns,
            sensitive_values,
            foreigns,
            host_exports,
        }
    }

    /// Checks whether a type itself forces canonical materialization (secret,
    /// GADT existential, opaque host table, or generic type variable).
    pub(crate) fn type_escape_reason(&self, ty: &IrType) -> Option<EscapeReason> {
        if self.secrets.contains_secret(ty) {
            return Some(EscapeReason::SecretPayload);
        }
        if type_has_exists(ty, 0) {
            return Some(EscapeReason::GadtEvidence);
        }
        if !self.opaque_types.is_empty() && type_has_opaque(ty, &self.opaque_types, 0) {
            return Some(EscapeReason::HostTableOrMetatable);
        }
        if type_has_var(ty, 0) {
            return Some(EscapeReason::GenericBoundary);
        }
        None
    }

    pub(crate) fn is_foreign(&self, module: &str, name: &str) -> bool {
        self.foreigns
            .contains_key(&(module.to_owned(), name.to_owned()))
    }

    pub(crate) fn is_reentrant_foreign(&self, module: &str, name: &str) -> bool {
        let Some(f) = self.foreigns.get(&(module.to_owned(), name.to_owned())) else {
            return false;
        };
        if let flick_ir::Binding::Module { from, .. } = &f.binding
            && from.starts_with("flick:")
        {
            return false;
        }
        LuaObservations::parse(f).reentrancy == ReentrancyMode::Reentrant
    }

    pub(crate) fn expr_touches_host_or_sensitive(&self, e: &Expr) -> bool {
        if let ExprKind::Global { module, name, .. } = &e.kind {
            let key = (module.clone(), name.clone());
            if self.sensitive_foreigns.contains(&key) || self.sensitive_values.contains(&key) {
                return true;
            }
        }
        if matches!(e.kind, ExprKind::Handle(_)) {
            return true;
        }
        let mut found = false;
        e.each_child(&mut |c| found |= self.expr_touches_host_or_sensitive(c));
        found
    }

    /// Classifies a local `let` or `var` binding `binding` of candidate `shape`
    /// across the remainder of its enclosing block `(stmts_after, result)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn classify_local(
        &self,
        binding: &str,
        value: &Expr,
        shape: &ScalarizeShape,
        is_var: bool,
        stmts_after: &[Stmt],
        result: &Expr,
        item_is_host_export: bool,
    ) -> EscapeStatus {
        if let Some(ty) = value.ty.as_deref()
            && let Some(reason) = self.type_escape_reason(ty)
        {
            return EscapeStatus::Escaping(reason);
        }
        if let Some(reason) = check_value_payload_reasons(self, value) {
            return EscapeStatus::Escaping(reason);
        }
        scan_local_uses(
            self,
            binding,
            shape,
            is_var,
            stmts_after,
            result,
            item_is_host_export,
        )
    }

    /// Classifies a `Lambda` found inside a loop body for closure hoisting.
    pub(crate) fn classify_loop_closure(
        &self,
        lambda: &Expr,
        loop_bound: &BTreeSet<String>,
        mutable_vars: &BTreeSet<String>,
        identity_observed: bool,
    ) -> EscapeStatus {
        let ExprKind::Lambda { params, body } = &lambda.kind else {
            return EscapeStatus::Escaping(EscapeReason::UnknownCallee);
        };
        if identity_observed {
            return EscapeStatus::Escaping(EscapeReason::AliasedOrHistory);
        }
        if let Some(ty) = lambda.ty.as_deref()
            && self.secrets.contains_secret(ty)
        {
            return EscapeStatus::Escaping(EscapeReason::SecretPayload);
        }
        let mut own_bound = BTreeSet::new();
        for p in params {
            collect_pat_binders(&p.pat, &mut own_bound);
        }
        let mut reason = None;
        scan_closure_body(
            self,
            body,
            &own_bound,
            loop_bound,
            mutable_vars,
            &mut reason,
        );
        match reason {
            Some(r) => EscapeStatus::Escaping(r),
            None => EscapeStatus::NonEscaping,
        }
    }
}

pub(crate) fn collect_pat_binders(pat: &Pat, out: &mut BTreeSet<String>) {
    match pat {
        Pat::Bind(n) => {
            out.insert(n.clone());
        }
        Pat::Tuple(items) | Pat::Con(_, items) | Pat::Or(items) => {
            for p in items {
                collect_pat_binders(p, out);
            }
        }
        Pat::List(items, rest) => {
            for p in items {
                collect_pat_binders(p, out);
            }
            if let Some(r) = rest {
                collect_pat_binders(r, out);
            }
        }
        Pat::Record(fields) => {
            for (_, p) in fields {
                collect_pat_binders(p, out);
            }
        }
        Pat::Wild | Pat::Lit(_) => {}
    }
}

pub(crate) fn pat_has_gadt(pat: &Pat) -> bool {
    match pat {
        Pat::Con(c, args) => c.dicts > 0 || args.iter().any(pat_has_gadt),
        Pat::Tuple(items) | Pat::Or(items) => items.iter().any(pat_has_gadt),
        Pat::List(items, rest) => {
            items.iter().any(pat_has_gadt) || rest.as_deref().is_some_and(pat_has_gadt)
        }
        Pat::Record(fields) => fields.iter().any(|(_, p)| pat_has_gadt(p)),
        Pat::Wild | Pat::Bind(_) | Pat::Lit(_) => false,
    }
}

fn type_has_exists(ty: &IrType, depth: usize) -> bool {
    if depth >= 24 {
        return true;
    }
    match ty {
        IrType::Exists { .. } => true,
        IrType::Named { args, .. } => args.iter().any(|a| type_has_exists(a, depth + 1)),
        IrType::App { head, args } => {
            type_has_exists(head, depth + 1) || args.iter().any(|a| type_has_exists(a, depth + 1))
        }
        IrType::Tuple(items) => items.iter().any(|i| type_has_exists(i, depth + 1)),
        IrType::Record { fields, .. } => fields.iter().any(|(_, v)| type_has_exists(v, depth + 1)),
        IrType::Fun { param, result, .. } => {
            type_has_exists(param, depth + 1) || type_has_exists(result, depth + 1)
        }
        IrType::Forall { body, .. } => type_has_exists(body, depth + 1),
        IrType::Var(_) => false,
    }
}

fn type_has_var(ty: &IrType, depth: usize) -> bool {
    if depth >= 24 {
        return true;
    }
    match ty {
        IrType::Var(_) => true,
        IrType::Named { args, .. } => args.iter().any(|a| type_has_var(a, depth + 1)),
        IrType::App { head, args } => {
            type_has_var(head, depth + 1) || args.iter().any(|a| type_has_var(a, depth + 1))
        }
        IrType::Tuple(items) => items.iter().any(|i| type_has_var(i, depth + 1)),
        IrType::Record { fields, .. } => fields.iter().any(|(_, v)| type_has_var(v, depth + 1)),
        IrType::Fun { param, result, .. } => {
            type_has_var(param, depth + 1) || type_has_var(result, depth + 1)
        }
        IrType::Forall { body, .. } | IrType::Exists { body, .. } => type_has_var(body, depth + 1),
    }
}

fn type_has_opaque(ty: &IrType, opaque: &BTreeSet<(String, String)>, depth: usize) -> bool {
    if depth >= 24 {
        return true;
    }
    match ty {
        IrType::Named { module, name, args } => {
            opaque.contains(&(module.clone(), name.clone()))
                || args.iter().any(|a| type_has_opaque(a, opaque, depth + 1))
        }
        IrType::App { head, args } => {
            type_has_opaque(head, opaque, depth + 1)
                || args.iter().any(|a| type_has_opaque(a, opaque, depth + 1))
        }
        IrType::Tuple(items) => items.iter().any(|i| type_has_opaque(i, opaque, depth + 1)),
        IrType::Record { fields, .. } => fields
            .iter()
            .any(|(_, v)| type_has_opaque(v, opaque, depth + 1)),
        IrType::Fun { param, result, .. } => {
            type_has_opaque(param, opaque, depth + 1) || type_has_opaque(result, opaque, depth + 1)
        }
        IrType::Forall { body, .. } | IrType::Exists { body, .. } => {
            type_has_opaque(body, opaque, depth + 1)
        }
        IrType::Var(_) => false,
    }
}

/// Maps a [`ScalarizeShape`] to its report [`AllocationKind`].
pub(crate) fn allocation_kind(shape: &ScalarizeShape) -> AllocationKind {
    match shape {
        ScalarizeShape::Record(_) => AllocationKind::Record,
        ScalarizeShape::Tuple(_) => AllocationKind::Tuple,
        ScalarizeShape::Option { .. } | ScalarizeShape::SingleCtor(_) => AllocationKind::AdtOption,
    }
}

/// Resolves the built-in `Option` (`Some`, `None`) constructors from `program`
/// strictly by `@lang` roles.
pub(crate) fn option_constructors(
    program: &Program,
    known: &Known<'_>,
) -> Option<(Constructor, Constructor)> {
    let (some_m, some_n) = known.get(Lang::Some)?;
    let (none_m, none_n) = known.get(Lang::None)?;
    let mut some = None;
    let mut none = None;
    for module in &program.modules {
        for item in &module.items {
            let ItemKind::Constructor(c) = &item.kind else {
                continue;
            };
            if module.name == some_m
                && c.name == some_n
                && c.rep == Rep::Tagged
                && c.arity == 1
                && c.dicts == 0
            {
                some = Some(c.clone());
            } else if module.name == none_m
                && c.name == none_n
                && c.rep == Rep::Tagged
                && c.arity == 0
                && c.dicts == 0
            {
                none = Some(c.clone());
            }
        }
    }
    Some((some?, none?))
}
