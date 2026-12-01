//! Per-symbol Flick `foreign` item, scoped event listener, and observation
//! metadata lowering for `lua:ffi`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::observations::schema::{
    CallerContext, CombatPolicy, LookupMode, MetamethodMode, ReentrancyMode,
};

use super::codegen_types::{
    TypeLowerCtx, format_arrow_signature, mentions_word, render_return_shape, type_var_name,
    wrap_type_arg,
};
use super::surface::{
    BlockKind, CallTarget, EventStyle, ExportPolicy, LuaPolicy, LuaSignature, LuaSurface,
    LuaSymbol, LuaType, RetentionPolicy, ReturnShape, SymbolObservations, flick_ident, quote_flick,
};
use super::type_expr::apply_correlated_return_convention;

pub(super) struct ConvertedItem {
    pub(super) flick_name: String,
    pub(super) code: String,
    pub(super) signature_summary: String,
    pub(super) handles: BTreeSet<String>,
    pub(super) inline_enums: BTreeMap<String, Vec<String>>,
    pub(super) uses_lua_value: bool,
    pub(super) uses_event_conn: bool,
}

#[derive(Debug, Clone)]
pub(super) struct BlockedReason {
    pub(super) kind: BlockKind,
    pub(super) reason: String,
}

impl BlockedReason {
    pub(super) fn unsupported(reason: impl Into<String>) -> Self {
        Self {
            kind: BlockKind::Unsupported,
            reason: reason.into(),
        }
    }

    pub(super) fn policy(reason: impl Into<String>) -> Self {
        Self {
            kind: BlockKind::NeedsPolicy,
            reason: reason.into(),
        }
    }
}

pub(super) fn lower_symbol(
    sym: &LuaSymbol,
    exp_policy: Option<&ExportPolicy>,
    policy: &LuaPolicy,
    surface: &LuaSurface,
    prov_prefix: &str,
    is_verified: bool,
    has_host_package: bool,
) -> Vec<(String, Result<ConvertedItem, BlockedReason>)> {
    let base_name = exp_policy
        .and_then(|p| p.rename.as_deref())
        .map_or_else(|| sym.flick_name.clone(), flick_ident);

    if let CallTarget::Blocked(kind, reason) = &sym.target {
        return vec![(
            base_name,
            Err(BlockedReason {
                kind: *kind,
                reason: reason.clone(),
            }),
        )];
    }

    match sym.signatures.as_slice() {
        [] => vec![(
            base_name,
            Err(BlockedReason::unsupported(
                "symbol has no callable signature",
            )),
        )],
        [single] => vec![(
            base_name.clone(),
            lower_one_signature(
                sym,
                &base_name,
                single,
                exp_policy,
                policy,
                surface,
                prov_prefix,
                is_verified,
                has_host_package,
            ),
        )],
        many => {
            let arities: BTreeSet<usize> = many
                .iter()
                .map(|s| s.params.len() + usize::from(s.variadic.is_some()))
                .collect();
            if arities.len() < many.len() {
                return vec![(
                    base_name,
                    Err(BlockedReason::unsupported(format!(
                        "{} overloads share the same parameter count; disambiguate in `policy.toml` or wrap manually",
                        many.len()
                    ))),
                )];
            }
            many.iter()
                .map(|sig| {
                    let arity = sig.params.len() + usize::from(sig.variadic.is_some());
                    let overloaded = format!("{base_name}_{arity}");
                    (
                        overloaded.clone(),
                        lower_one_signature(
                            sym,
                            &overloaded,
                            sig,
                            exp_policy,
                            policy,
                            surface,
                            prov_prefix,
                            is_verified,
                            has_host_package,
                        ),
                    )
                })
                .collect()
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn lower_one_signature(
    sym: &LuaSymbol,
    flick_name: &str,
    sig: &LuaSignature,
    exp_policy: Option<&ExportPolicy>,
    policy: &LuaPolicy,
    surface: &LuaSurface,
    prov_prefix: &str,
    is_verified: bool,
    has_host_package: bool,
) -> Result<ConvertedItem, BlockedReason> {
    let obs = merge_observations(&sym.observations, exp_policy);
    if obs.caller == CallerContext::RestrictedSnippet {
        return Err(BlockedReason::unsupported(
            "restricted secure snippet APIs cannot be emitted from ordinary Flick code",
        ));
    }
    if obs.combat == CombatPolicy::StaticCapability {
        return Err(BlockedReason::unsupported(
            "static combat capabilities cannot bypass runtime combat/taint checks",
        ));
    }

    let mut ctx = TypeLowerCtx {
        strict: policy.strict,
        handles: BTreeSet::new(),
        inline_enums: BTreeMap::new(),
        type_vars: BTreeSet::new(),
        uses_lua_value: false,
        has_callback: false,
    };

    if let CallTarget::Event {
        receiver,
        event_name,
        connect_style,
    } = &sym.target
    {
        return lower_event_binding(
            sym,
            flick_name,
            sig,
            receiver.as_deref(),
            event_name,
            *connect_style,
            &obs,
            prov_prefix,
            is_verified,
            surface,
            has_host_package,
            &mut ctx,
        );
    }

    let mut param_types = Vec::new();
    let mut optional_indices = Vec::new();
    for (idx, p) in sig.params.iter().enumerate() {
        let rendered = ctx.render_type(&p.ty)?;
        if p.optional || matches!(p.ty, LuaType::Optional(_)) {
            optional_indices.push(idx);
        }
        param_types.push(rendered);
    }

    if let Some(var_elem) = &sig.variadic {
        let elem_rendered = ctx.render_type(var_elem)?;
        param_types.push(format!("List {}", wrap_type_arg(&elem_rendered)));
    }

    for tp in &sig.type_params {
        let tv = type_var_name(tp);
        if !param_types.iter().any(|pt| mentions_word(pt, &tv)) {
            return Err(BlockedReason::unsupported(format!(
                "generic type parameter `{tp}` does not appear in any parameter"
            )));
        }
    }

    if ctx.has_callback && obs.retention.is_none() {
        return Err(BlockedReason::policy(
            "callback parameter requires `retention = \"call\"` or `\"owner\"`",
        ));
    }

    let effective_ret = match exp_policy.and_then(|p| p.returns.as_deref()) {
        Some("nil_err") => apply_correlated_return_convention(sig.ret.clone(), "nil_err"),
        Some("ok_err") => apply_correlated_return_convention(sig.ret.clone(), "ok_err"),
        Some("nullable") => match &sig.ret {
            ReturnShape::Single(LuaType::Optional(_)) => sig.ret.clone(),
            ReturnShape::Single(inner) => {
                ReturnShape::Single(LuaType::Optional(Box::new(inner.clone())))
            }
            other => other.clone(),
        },
        _ => sig.ret.clone(),
    };

    let (result_type, result_meta) = render_return_shape(&effective_ret, &mut ctx)?;

    if obs.pure_call && (obs.yields || exp_policy.and_then(|p| p.catch.as_ref()).is_some()) {
        return Err(BlockedReason::unsupported(
            "`mode = \"pure\"` cannot be combined with yielding or `catch`",
        ));
    }

    let arity = param_types.len();
    let mode = if obs.yields {
        "async"
    } else if obs.pure_call {
        "pure"
    } else {
        "sync"
    };
    let error_ty = exp_policy.and_then(|p| p.error.as_deref()).unwrap_or("");
    let sig_str =
        format_arrow_signature(&param_types, mode, error_ty, &result_type, &ctx.type_vars);

    let mut meta_lines = vec![format!("arity {arity}")];
    if matches!(sym.target, CallTarget::Method { .. }) {
        meta_lines.push("method".into());
    }
    for idx in optional_indices {
        meta_lines.push(format!("optional {idx}"));
    }
    if sig.variadic.is_some() {
        meta_lines.push("variadic".into());
    }
    if let Some(rm) = result_meta {
        meta_lines.push(rm);
    }
    if let Some(catch_fn) = exp_policy.and_then(|p| p.catch.as_deref()) {
        meta_lines.push(format!("catch {catch_fn}"));
    }
    if obs.yields {
        meta_lines.push("yields".into());
    }
    if let Some(ret_pol) = obs.retention {
        meta_lines.push(format!("retention {}", ret_pol.as_str()));
    }
    append_observation_lines(
        &obs,
        &sym.target,
        prov_prefix,
        &sym.fingerprint,
        is_verified,
        emit_profile_provenance(surface, has_host_package),
        &mut meta_lines,
    );

    let full_prov = format!("{prov_prefix} {}", sym.fingerprint);
    let mode_kw = if mode == "pure" { "pure " } else { "" };
    let from_clause = match &sym.target {
        CallTarget::Global(g) => format!("global {}", quote_flick(g)),
        CallTarget::Module { module, export } => {
            format!("{} {}", quote_flick(module), quote_flick(export))
        }
        CallTarget::Method { method, .. } => format!("global {}", quote_flick(method)),
        CallTarget::Event { .. } | CallTarget::Blocked(..) => unreachable!(),
    };

    let mut code = String::new();
    if let Some(doc) = &sym.doc {
        let _ = writeln!(code, "/// {doc}");
    }
    let _ = writeln!(code, "/// {full_prov}");
    let _ = writeln!(code, "{flick_name} : {sig_str}");
    let _ = writeln!(code, "foreign {mode_kw}{flick_name} from {from_clause}");
    for line in &meta_lines {
        let _ = writeln!(code, "  {line}");
    }

    Ok(ConvertedItem {
        flick_name: flick_name.to_owned(),
        code,
        signature_summary: sig_str,
        handles: ctx.handles,
        inline_enums: ctx.inline_enums,
        uses_lua_value: ctx.uses_lua_value,
        uses_event_conn: false,
    })
}

#[allow(clippy::too_many_arguments)]
fn lower_event_binding(
    sym: &LuaSymbol,
    flick_name: &str,
    sig: &LuaSignature,
    receiver: Option<&str>,
    event_name: &str,
    connect_style: EventStyle,
    obs: &SymbolObservations,
    prov_prefix: &str,
    is_verified: bool,
    surface: &LuaSurface,
    has_host_package: bool,
    ctx: &mut TypeLowerCtx,
) -> Result<ConvertedItem, BlockedReason> {
    let retention = obs.retention.unwrap_or(RetentionPolicy::Owner);
    let skip = usize::from(receiver.is_some());
    let mut cb_param_types = Vec::new();
    for p in sig.params.iter().skip(skip) {
        cb_param_types.push(ctx.render_type(&p.ty)?);
    }
    let cb_sig = format_arrow_signature(&cb_param_types, "sync", "", "Unit", &BTreeSet::new());
    let cb_arg = format!("({cb_sig})");

    let (raw_params, public_sig, inline_lua, call_expr) = if let Some(cls) = receiver {
        ctx.handles.insert(cls.to_owned());
        let raw_p = vec![cls.to_owned(), cb_arg.clone()];
        let pub_sig = format!("{cls} -> {cb_arg} ->{{Scope s}} EventConnection");
        let lua_snippet = match connect_style {
            EventStyle::RobloxSignal => {
                format!("function(recv, cb) return recv.{event_name}:Connect(cb) end")
            }
            EventStyle::MethodCallback | EventStyle::GlobalBus => {
                format!("function(recv, cb) return recv:{event_name}(cb) end")
            }
        };
        (
            raw_p,
            pub_sig,
            lua_snippet,
            format!("_connect_{flick_name} recv cb"),
        )
    } else {
        let raw_p = vec![cb_arg.clone()];
        let pub_sig = format!("{cb_arg} ->{{Scope s}} EventConnection");
        let lua_snippet = format!("function(cb) return {event_name}:Connect(cb) end");
        (
            raw_p,
            pub_sig,
            lua_snippet,
            format!("_connect_{flick_name} cb"),
        )
    };

    let raw_name = format!("_connect_{flick_name}");
    let raw_sig =
        format_arrow_signature(&raw_params, "sync", "", "EventConnection", &BTreeSet::new());
    let mut meta_lines = vec![
        format!("arity {}", raw_params.len()),
        format!("retention {}", retention.as_str()),
    ];
    append_observation_lines(
        obs,
        &sym.target,
        prov_prefix,
        &sym.fingerprint,
        is_verified,
        emit_profile_provenance(surface, has_host_package),
        &mut meta_lines,
    );

    let full_prov = format!("{prov_prefix} {}", sym.fingerprint);
    let mut code = format!(
        "/// {full_prov}\n\
         {raw_name} : {raw_sig}\n\
         foreign {raw_name} from inline {}\n",
        quote_flick(&inline_lua)
    );
    for m in &meta_lines {
        let _ = writeln!(code, "  {m}");
    }
    if receiver.is_some() {
        let _ = write!(
            code,
            "\n/// Scoped event subscription for `{}`.\n{flick_name} : {public_sig}\nlet {flick_name} recv cb =\n  let conn = {call_expr}\n  Scope.defer (fun _ -> _disconnect_event conn)\n  conn\n",
            sym.symbol
        );
    } else {
        let _ = write!(
            code,
            "\n/// Scoped event subscription for `{}`.\n{flick_name} : {public_sig}\nlet {flick_name} cb =\n  let conn = {call_expr}\n  Scope.defer (fun _ -> _disconnect_event conn)\n  conn\n",
            sym.symbol
        );
    }

    Ok(ConvertedItem {
        flick_name: flick_name.to_owned(),
        code,
        signature_summary: public_sig,
        handles: ctx.handles.clone(),
        inline_enums: ctx.inline_enums.clone(),
        uses_lua_value: ctx.uses_lua_value,
        uses_event_conn: true,
    })
}

fn emit_profile_provenance(surface: &LuaSurface, has_host_package: bool) -> bool {
    has_host_package
        || surface
            .flavor
            .as_deref()
            .is_some_and(|f| matches!(f, "wow-retail" | "wow-forever" | "love-11.5" | "love"))
}

fn append_observation_lines(
    obs: &SymbolObservations,
    target: &CallTarget,
    prov_prefix: &str,
    fingerprint: &str,
    is_verified: bool,
    include_profile_provenance: bool,
    meta_lines: &mut Vec<String>,
) {
    let is_global_non_method = matches!(target, CallTarget::Global(_));
    let can_alias = is_global_non_method
        && obs.caller == CallerContext::Normal
        && obs.combat == CombatPolicy::None;
    if can_alias {
        match obs.lookup {
            LookupMode::Dynamic => {}
            LookupMode::Snapshot => meta_lines.push("lookup snapshot".into()),
            LookupMode::Stable => meta_lines.push("lookup stable".into()),
        }
    }
    if obs.metamethod == MetamethodMode::None {
        meta_lines.push("metamethod raw".into());
    }
    if obs.reentrancy == ReentrancyMode::None {
        meta_lines.push("reentrancy non_reentrant".into());
    }
    match obs.caller {
        CallerContext::Normal => {}
        CallerContext::Sensitive => meta_lines.push("caller sensitive".into()),
        CallerContext::Intrinsic => meta_lines.push("caller intrinsic".into()),
        CallerContext::RestrictedSnippet => meta_lines.push("caller restricted_snippet".into()),
    }
    match obs.combat {
        CombatPolicy::None => {}
        CombatPolicy::RuntimeCheck => meta_lines.push("combat runtime_check".into()),
        CombatPolicy::Protected => meta_lines.push("combat protected".into()),
        CombatPolicy::StaticCapability => meta_lines.push("combat static_capability".into()),
    }
    if obs.secret.result {
        meta_lines.push("secret_result".into());
    }
    if obs.secret.sink {
        meta_lines.push("secret_sink".into());
    }
    for &idx in &obs.secret.args {
        meta_lines.push(format!("secret_arg {idx}"));
    }
    for req in &obs.required {
        meta_lines.push(format!("requires {}", quote_flick(req)));
    }
    if is_verified {
        let prov = format!("{prov_prefix} {fingerprint}");
        if include_profile_provenance {
            meta_lines.push(format!("provenance {}", quote_flick(&prov)));
        }
        meta_lines.push(format!("reviewed {}", quote_flick(&prov)));
    }
}

fn merge_observations(
    base: &SymbolObservations,
    policy: Option<&ExportPolicy>,
) -> SymbolObservations {
    let mut out = base.clone();
    let Some(p) = policy else {
        return out;
    };
    if let Some(mode) = p.mode.as_deref() {
        match mode {
            "pure" => {
                out.pure_call = true;
                out.yields = false;
            }
            "async" => {
                out.yields = true;
                out.pure_call = false;
            }
            "sync" => {
                out.yields = false;
                out.pure_call = false;
            }
            _ => {}
        }
    }
    if let Some(ret) = p.retention.as_deref()
        && let Ok(parsed) = RetentionPolicy::parse(ret)
    {
        out.retention = Some(parsed);
    }
    if let Some(l) = p.lookup.as_deref() {
        out.lookup = match l {
            "snapshot" => LookupMode::Snapshot,
            "stable" => LookupMode::Stable,
            _ => LookupMode::Dynamic,
        };
    }
    if let Some(m) = p.metamethod.as_deref() {
        out.metamethod = if m == "raw" {
            MetamethodMode::None
        } else {
            MetamethodMode::Observable
        };
    }
    if let Some(r) = p.reentrancy.as_deref() {
        out.reentrancy = if r == "non_reentrant" {
            ReentrancyMode::None
        } else {
            ReentrancyMode::Reentrant
        };
    }
    if let Some(c) = p.caller.as_deref() {
        out.caller = match c {
            "sensitive" => CallerContext::Sensitive,
            "intrinsic" => CallerContext::Intrinsic,
            "restricted_snippet" => CallerContext::RestrictedSnippet,
            _ => CallerContext::Normal,
        };
    }
    if let Some(cb) = p.combat.as_deref() {
        out.combat = match cb {
            "runtime_check" => CombatPolicy::RuntimeCheck,
            "protected" => CombatPolicy::Protected,
            "static_capability" => CombatPolicy::StaticCapability,
            _ => CombatPolicy::None,
        };
    }
    if let Some(sr) = p.secret_result {
        out.secret.result = sr;
    }
    if let Some(ss) = p.secret_sink {
        out.secret.sink = ss;
    }
    if !p.secret_args.is_empty() {
        out.secret.args.clone_from(&p.secret_args);
    }
    for req in &p.requires {
        if !out.required.contains(req) {
            out.required.push(req.clone());
        }
    }
    out
}
