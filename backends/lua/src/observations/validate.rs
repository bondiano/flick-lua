//! Fail-closed validation for Lua host-binding observations, provenance,
//! restricted snippets, static combat capabilities, and intrinsic call sites.

use std::collections::BTreeSet;

use super::schema::{
    CallerContext, CombatPolicy, KNOWN_REQUIRED_OBSERVATIONS, LookupMode, ProfileProvenance,
};
use flick_backend::{Diagnostic, Span as WireSpan};
use flick_ir::{AdapterArg, Binding, Expr, ExprKind, Foreign, IrType, ItemKind, Program, TypeRef};

use super::LuaObservations;
use crate::profiles::{HostProfile, PROFILES};
use crate::reach::Reached;
use crate::refusal;
use crate::secrets::SecretTypes;
use crate::value_abi;

fn wire_span(span: flick_ir::Span) -> WireSpan {
    WireSpan {
        file: span.file.index(),
        start: span.start,
        end: span.end,
    }
}

fn push_unique(errors: &mut Vec<Diagnostic>, message: String, span: Option<WireSpan>) {
    if !errors
        .iter()
        .any(|d| d.message == message && d.span.as_ref() == span.as_ref())
    {
        errors.push(refusal(message, span, vec![]));
    }
}

/// Validates reviewed Lua observations, profile/version provenance, restricted
/// snippets, stale combat capabilities, and unknown required metadata on `foreign`.
pub(crate) fn validate_foreign(
    foreign: &Foreign,
    binding_span: flick_ir::Span,
    profile: &HostProfile,
    active_platform: &str,
    ty_parts: Option<&(Vec<(&TypeRef, flick_ir::Stage)>, &IrType)>,
    secrets: &SecretTypes,
    errors: &mut Vec<Diagnostic>,
) {
    let obs = LuaObservations::parse(foreign);
    let word_span = |name: &str| {
        foreign
            .adapter
            .word(name)
            .map_or_else(|| wire_span(binding_span), |w| wire_span(w.span))
    };

    // 1. Restricted secure snippets are never emitted from ordinary Flick code.
    if obs.caller == CallerContext::RestrictedSnippet {
        push_unique(
            errors,
            format!(
                "`{}` targets a restricted secure snippet (`caller restricted_snippet`): \
                 ordinary Flick code cannot be emitted as a WoW restricted secure snippet",
                foreign.name
            ),
            Some(word_span("caller")),
        );
    }

    // 2. Static combat capabilities can go stale and never bypass runtime checks.
    if obs.combat == CombatPolicy::StaticCapability {
        push_unique(
            errors,
            format!(
                "`{}` declares a stale/static combat capability (`combat static_capability`): \
                 static capabilities never bypass runtime combat/taint checks",
                foreign.name
            ),
            Some(word_span("combat")),
        );
    }

    // 3. Unknown mandatory/required metadata fails closed (never silently dropped).
    for (req, span) in &obs.requires {
        if !KNOWN_REQUIRED_OBSERVATIONS.contains(&req.as_str()) {
            push_unique(
                errors,
                format!(
                    "unknown required foreign metadata `{req}` on `{}`: \
                     `flick/lua` refuses unknown mandatory observations conservatively",
                    foreign.name
                ),
                Some(wire_span(*span)),
            );
        }
    }

    // 4. Profile/version provenance check (`provenance` or profile-pinned `reviewed`).
    if let Some((raw, span)) = &obs.provenance {
        validate_provenance(
            &foreign.name,
            raw,
            wire_span(*span),
            profile,
            active_platform,
            errors,
        );
    }
    if let Some(word) = foreign.adapter.word("reviewed")
        && let [AdapterArg::String(reviewed)] = word.args.as_slice()
        && looks_like_lua_profile_provenance(reviewed)
    {
        validate_provenance(
            &foreign.name,
            reviewed,
            wire_span(word.span),
            profile,
            active_platform,
            errors,
        );
    }

    // 5. Conflicting observation contracts.
    if matches!(obs.lookup, LookupMode::Snapshot | LookupMode::Stable) {
        validate_lookup_conflicts(foreign, &obs, word_span("lookup"), errors);
    }

    // 6. Intrinsic caller-site bindings refuse observable wrappers (`variadic`, `catch`).
    if obs.caller == CallerContext::Intrinsic {
        validate_intrinsic_wrappers(foreign, &word_span, errors);
    }

    // 7. Secret metadata consistency against the binding signature.
    if let Some((params, result)) = ty_parts {
        validate_secret_metadata(foreign, &obs, &word_span, params, result, secrets, errors);
    }
}

fn validate_lookup_conflicts(
    foreign: &Foreign,
    obs: &LuaObservations,
    span: WireSpan,
    errors: &mut Vec<Diagnostic>,
) {
    let lspan = Some(span);
    if !matches!(foreign.binding, Binding::Global { .. })
        || value_abi::is_method_call(&foreign.adapter)
    {
        push_unique(
            errors,
            format!(
                "`lookup` snapshot/stable alias on `{}` requires a non-method global binding",
                foreign.name
            ),
            lspan,
        );
    }
    if obs.is_caller_sensitive() {
        push_unique(
            errors,
            format!(
                "`{}` cannot combine `lookup snapshot`/`stable` with caller-sensitive context",
                foreign.name
            ),
            lspan,
        );
    }
    if matches!(
        obs.combat,
        CombatPolicy::RuntimeCheck | CombatPolicy::Protected
    ) {
        push_unique(
            errors,
            format!(
                "`{}` cannot combine `lookup snapshot`/`stable` with combat-guarded calls",
                foreign.name
            ),
            lspan,
        );
    }
    if obs.metamethod_explicit_observable {
        push_unique(
            errors,
            format!(
                "`{}` cannot combine `lookup snapshot`/`stable` with `metamethod observable`",
                foreign.name
            ),
            lspan,
        );
    }
}

fn validate_intrinsic_wrappers(
    foreign: &Foreign,
    word_span: &dyn Fn(&str) -> WireSpan,
    errors: &mut Vec<Diagnostic>,
) {
    if foreign.adapter.has_word("variadic") {
        push_unique(
            errors,
            format!(
                "`{}` declares `caller intrinsic` and cannot use `variadic` (the `K.call_var` wrapper is observable)",
                foreign.name
            ),
            Some(word_span("variadic")),
        );
    }
    if foreign.catch.is_some() {
        push_unique(
            errors,
            format!(
                "`{}` declares `caller intrinsic` and cannot use `catch` (a `pcall` wrapper changes caller context)",
                foreign.name
            ),
            Some(word_span("caller")),
        );
    }
}

fn validate_secret_metadata(
    foreign: &Foreign,
    obs: &LuaObservations,
    word_span: &dyn Fn(&str) -> WireSpan,
    params: &[(&TypeRef, flick_ir::Stage)],
    result: &IrType,
    secrets: &SecretTypes,
    errors: &mut Vec<Diagnostic>,
) {
    if obs.secret_result && !secrets.contains_secret(result) {
        push_unique(
            errors,
            format!(
                "`secret_result` on `{}` requires a return type containing an opaque `@lua \"secret\"` type",
                foreign.name
            ),
            Some(word_span("secret_result")),
        );
    }
    if obs.secret_sink
        && !params
            .iter()
            .take(foreign.arity)
            .any(|(p, _)| secrets.contains_secret(p))
    {
        push_unique(
            errors,
            format!(
                "`secret_sink` on `{}` requires at least one parameter containing an opaque `@lua \"secret\"` type",
                foreign.name
            ),
            Some(word_span("secret_sink")),
        );
    }
    for word in foreign.adapter.words_named("secret_arg") {
        let span = Some(wire_span(word.span));
        let Some(idx) = (match word.args.as_slice() {
            [AdapterArg::Int(i)] => usize::try_from(*i).ok(),
            _ => None,
        }) else {
            continue;
        };
        if idx >= foreign.arity
            || !params
                .get(idx)
                .is_some_and(|(p, _)| secrets.contains_secret(p))
        {
            push_unique(
                errors,
                format!(
                    "`secret_arg {idx}` on `{}` must name a parameter whose type contains an opaque `@lua \"secret\"` type",
                    foreign.name
                ),
                span,
            );
        }
    }
}

fn looks_like_lua_profile_provenance(raw: &str) -> bool {
    let head = raw.split_whitespace().next().unwrap_or("");
    let Some((prefix, _)) = head.split_once('@') else {
        return false;
    };
    PROFILES
        .iter()
        .any(|p| prefix == p.id || prefix == p.platform || prefix == format!("lua/{}", p.platform))
        || prefix.starts_with("lua/")
        || prefix.starts_with("wow-")
        || prefix.starts_with("love")
}

fn validate_provenance(
    name: &str,
    raw: &str,
    span: WireSpan,
    profile: &HostProfile,
    active_platform: &str,
    errors: &mut Vec<Diagnostic>,
) {
    match ProfileProvenance::parse(raw) {
        Err(why) => push_unique(errors, format!("{why} on `{name}`"), Some(span)),
        Ok(prov) if profile.is_custom_host() => {
            let matches_custom = prov.profile == active_platform
                || prov.profile == format!("lua/{active_platform}")
                || prov.profile == format!("host-{active_platform}");
            if !matches_custom {
                push_unique(
                    errors,
                    format!(
                        "stale or mismatched profile/version provenance `{}` on `{name}`: \
                         active host is `lua/{active_platform}`",
                        prov.format()
                    ),
                    Some(span),
                );
            }
        }
        Ok(prov)
            if !prov.matches_host(
                profile.id,
                profile.platform,
                profile.version,
                profile.short_version,
            ) =>
        {
            push_unique(
                errors,
                format!(
                    "stale or mismatched profile/version provenance `{}` on `{name}`: \
                     active profile is `{}@{}` (build `{}`)",
                    prov.format(),
                    profile.id,
                    profile.short_version,
                    profile.version
                ),
                Some(span),
            );
        }
        Ok(_) => {}
    }
}

/// Ensures every reached `caller intrinsic` foreign binding is invoked only at
/// full saturated call sites (never referenced as a first-class wrapped value).
pub(crate) fn validate_intrinsic_uses(
    program: &Program,
    reached: &Reached,
    errors: &mut Vec<Diagnostic>,
) {
    let mut intrinsics: BTreeSet<(&str, &str, usize)> = BTreeSet::new();
    for module in &program.modules {
        for item in &module.items {
            if let ItemKind::Foreign(f) = &item.kind
                && LuaObservations::parse(f).caller == CallerContext::Intrinsic
            {
                intrinsics.insert((module.name.as_str(), f.name.as_str(), f.taken()));
            }
        }
    }
    if intrinsics.is_empty() {
        return;
    }
    for &(mi, ii) in reached.keys() {
        let item = &program.modules[mi].items[ii];
        item.each_body(&mut |body| check_intrinsic_expr(body, &intrinsics, errors));
    }
}

fn check_intrinsic_expr(
    e: &Expr,
    intrinsics: &BTreeSet<(&str, &str, usize)>,
    errors: &mut Vec<Diagnostic>,
) {
    // Check if `e` is a saturated application of an intrinsic foreign binding.
    if matches!(e.kind, ExprKind::App { .. }) {
        let mut args = Vec::new();
        let mut head = e;
        while let ExprKind::App {
            func,
            arg,
            arg_first: false,
            ..
        } = &head.kind
        {
            args.push(&**arg);
            head = func;
        }
        if let ExprKind::Global { module, name, .. } = &head.kind
            && let Some(&(_, _, taken)) = intrinsics
                .iter()
                .find(|&&(m, n, _)| m == module.as_str() && n == name.as_str())
        {
            if args.len() == taken && taken > 0 {
                for arg in args {
                    check_intrinsic_expr(arg, intrinsics, errors);
                }
                return;
            }
            push_unique(
                errors,
                format!(
                    "`{module}.{name}` requires direct `caller intrinsic` call-site emission \
                     with all {taken} arguments (a partial-application wrapper is observable)"
                ),
                Some(wire_span(e.span)),
            );
            for arg in args {
                check_intrinsic_expr(arg, intrinsics, errors);
            }
            return;
        }
    }
    if let ExprKind::Global { module, name, .. } = &e.kind
        && intrinsics
            .iter()
            .any(|&(m, n, _)| m == module.as_str() && n == name.as_str())
    {
        push_unique(
            errors,
            format!(
                "`{module}.{name}` requires direct `caller intrinsic` call-site emission and \
                 cannot be used as a first-class value (a wrapper function is observable)"
            ),
            Some(wire_span(e.span)),
        );
        return;
    }
    e.each_child(&mut |child| check_intrinsic_expr(child, intrinsics, errors));
}
