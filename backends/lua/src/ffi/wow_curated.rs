//! Curated `WoW` API signatures, secret-value promotion, and observation
//! mapping for `api-snapshot.json`.

use crate::observations::schema::{
    CallerContext, CombatPolicy, KNOWN_REQUIRED_OBSERVATIONS, LookupMode, MetamethodMode,
    ReentrancyMode,
};

use super::surface::{
    FfiError, LuaParam, LuaType, NominalType, RetentionPolicy, ReturnShape, SecretObservation,
    SymbolObservations, pascal_case,
};
use super::type_expr::{TypeScope, wrap_optional};
use super::wow_snap::WowBindingDecl;

pub(super) fn resolve_wow_signature(
    b: &WowBindingDecl,
    may_return_secret: bool,
    scope: &mut TypeScope,
) -> (Vec<LuaParam>, ReturnShape, Option<RetentionPolicy>) {
    if b.params.is_some() || b.returns.is_some() {
        let mut params = Vec::new();
        for p in b.params.as_deref().unwrap_or(&[]) {
            let mut ty = parse_wow_type(&p.ty, scope);
            if p.optional {
                ty = wrap_optional(ty);
            }
            let optional = matches!(ty, LuaType::Optional(_));
            params.push(LuaParam {
                name: p.name.clone(),
                ty,
                optional,
            });
        }
        let mut ret = match b.returns.as_deref().unwrap_or(&[]) {
            [] => ReturnShape::Void,
            [one] => {
                let ty = parse_wow_type(one, scope);
                if ty == LuaType::Unit {
                    ReturnShape::Void
                } else {
                    ReturnShape::Single(ty)
                }
            }
            many => ReturnShape::Multi(many.iter().map(|r| parse_wow_type(r, scope)).collect()),
        };
        if may_return_secret {
            let secret_ty = secret_handle(scope);
            ret = promote_secret_return(ret, &secret_ty);
        }
        return (params, ret, None);
    }

    curated_wow_signature(&b.symbol, may_return_secret, scope)
}

fn parse_wow_type(raw: &str, scope: &mut TypeScope) -> LuaType {
    let ty = scope.parse_type(raw);
    if let LuaType::Handle { name, region } = &ty {
        let secret = name.contains("Secret");
        scope
            .handles
            .entry(name.clone())
            .or_insert_with(|| NominalType {
                name: name.clone(),
                region_scoped: region.is_some(),
                secret,
                doc: None,
            });
    }
    ty
}

fn secret_handle(scope: &mut TypeScope) -> LuaType {
    let name = ensure_wow_handle(scope, "SecretValue", true);
    LuaType::Handle { name, region: None }
}

fn promote_secret_return(ret: ReturnShape, secret_ty: &LuaType) -> ReturnShape {
    match ret {
        ReturnShape::Single(LuaType::Handle { ref name, .. }) if name.contains("Secret") => ret,
        ReturnShape::Single(LuaType::Optional(_)) => {
            ReturnShape::Single(LuaType::Optional(Box::new(secret_ty.clone())))
        }
        ReturnShape::Void | ReturnShape::Single(_) => ReturnShape::Single(secret_ty.clone()),
        ReturnShape::Multi(items) => ReturnShape::Multi(
            items
                .into_iter()
                .map(|it| match it {
                    LuaType::Handle { ref name, .. } if name.contains("Secret") => it,
                    _ => secret_ty.clone(),
                })
                .collect(),
        ),
        other => other,
    }
}

pub(super) fn ensure_wow_handle(scope: &mut TypeScope, raw_name: &str, secret: bool) -> String {
    let name = pascal_case(raw_name, "Wow");
    let entry = scope
        .handles
        .entry(name.clone())
        .or_insert_with(|| NominalType {
            name: name.clone(),
            region_scoped: false,
            secret,
            doc: None,
        });
    if secret {
        entry.secret = true;
    }
    name
}

fn wow_param(name: &str, ty: LuaType) -> LuaParam {
    let optional = matches!(ty, LuaType::Optional(_));
    LuaParam {
        name: name.to_owned(),
        ty,
        optional,
    }
}

/// Fallback curated signatures for `packages/wow/api-snapshot.json` entries that omit `params`/`returns`.
fn curated_wow_signature(
    symbol: &str,
    may_return_secret: bool,
    scope: &mut TypeScope,
) -> (Vec<LuaParam>, ReturnShape, Option<RetentionPolicy>) {
    if let Some(found) = curated_wow_ui_or_timer(symbol, scope) {
        return found;
    }
    match symbol {
        "GetBuildInfo" => (
            Vec::new(),
            ReturnShape::Multi(vec![LuaType::Str, LuaType::Str, LuaType::Str, LuaType::Int]),
            None,
        ),
        "GetTime" => (Vec::new(), ReturnShape::Single(LuaType::Float), None),
        "GetZoneText" | "GetRealZoneText" | "GetSubZoneText" | "GetRealmName" => {
            (Vec::new(), ReturnShape::Single(LuaType::Str), None)
        }
        "C_AddOns.GetAddOnMetadata" => (
            vec![
                wow_param("addon", LuaType::Str),
                wow_param("field", LuaType::Str),
            ],
            ReturnShape::Single(LuaType::Optional(Box::new(LuaType::Str))),
            None,
        ),
        "C_AddOns.IsAddOnLoaded" => (
            vec![wow_param("addon", LuaType::Str)],
            ReturnShape::Multi(vec![LuaType::Bool, LuaType::Bool]),
            None,
        ),
        "UnitName" => {
            let sv = secret_handle(scope);
            (
                vec![wow_param("unit", LuaType::Str)],
                ReturnShape::Multi(vec![sv.clone(), sv]),
                None,
            )
        }
        "UnitAffectingCombat" => (
            vec![wow_param("unit", LuaType::Str)],
            ReturnShape::Single(secret_handle(scope)),
            None,
        ),
        "issecretvalue" | "canaccessvalue" | "issecrettable" | "canaccesstable" => (
            vec![wow_param("value", secret_handle(scope))],
            ReturnShape::Single(LuaType::Bool),
            None,
        ),
        "canaccesssecrets" => (Vec::new(), ReturnShape::Single(LuaType::Bool), None),
        "C_PaperDollInfo.CanCursorCanGoInSlot" => (
            vec![wow_param("slot_id", LuaType::Int)],
            ReturnShape::Single(LuaType::Bool),
            None,
        ),
        _ => {
            let ret = if may_return_secret {
                ReturnShape::Single(secret_handle(scope))
            } else {
                ReturnShape::Single(LuaType::Bool)
            };
            (Vec::new(), ret, None)
        }
    }
}

fn curated_wow_ui_or_timer(
    symbol: &str,
    scope: &mut TypeScope,
) -> Option<(Vec<LuaParam>, ReturnShape, Option<RetentionPolicy>)> {
    let unit_cb = || LuaType::Callback {
        params: Vec::new(),
        result: Box::new(LuaType::Unit),
        region_param: None,
    };
    match symbol {
        "CreateFrame" => {
            let frame = LuaType::Handle {
                name: ensure_wow_handle(scope, "Frame", false),
                region: None,
            };
            Some((
                vec![
                    wow_param("frame_type", LuaType::Str),
                    wow_param("name", LuaType::Optional(Box::new(LuaType::Str))),
                    wow_param("parent", LuaType::Optional(Box::new(frame.clone()))),
                    wow_param("template", LuaType::Optional(Box::new(LuaType::Str))),
                ],
                ReturnShape::Single(frame),
                None,
            ))
        }
        "C_UI.GetUIParent" => {
            let frame = LuaType::Handle {
                name: ensure_wow_handle(scope, "Frame", false),
                region: None,
            };
            Some((Vec::new(), ReturnShape::Single(frame), None))
        }
        "C_Timer.After" => Some((
            vec![
                wow_param("seconds", LuaType::Float),
                wow_param("callback", unit_cb()),
            ],
            ReturnShape::Void,
            Some(RetentionPolicy::Owner),
        )),
        "C_Timer.NewTimer" => {
            let th = LuaType::Handle {
                name: ensure_wow_handle(scope, "TimerHandle", false),
                region: None,
            };
            Some((
                vec![
                    wow_param("seconds", LuaType::Float),
                    wow_param("callback", unit_cb()),
                ],
                ReturnShape::Single(th),
                Some(RetentionPolicy::Owner),
            ))
        }
        "C_Timer.NewTicker" => {
            let th = LuaType::Handle {
                name: ensure_wow_handle(scope, "TimerHandle", false),
                region: None,
            };
            Some((
                vec![
                    wow_param("seconds", LuaType::Float),
                    wow_param("callback", unit_cb()),
                    wow_param("iterations", LuaType::Optional(Box::new(LuaType::Int))),
                ],
                ReturnShape::Single(th),
                Some(RetentionPolicy::Owner),
            ))
        }
        _ => None,
    }
}

pub(super) fn build_wow_observations(
    path: &str,
    b: &WowBindingDecl,
    security: &str,
    may_return_secret: bool,
    protected_in_combat: bool,
    has_secret_param: bool,
    retention: Option<RetentionPolicy>,
) -> Result<SymbolObservations, FfiError> {
    let lookup = match b.lookup.as_deref().unwrap_or("dynamic") {
        "dynamic" => LookupMode::Dynamic,
        "snapshot" => LookupMode::Snapshot,
        "stable" => LookupMode::Stable,
        other => {
            return Err(FfiError::new(format!(
                "invalid `lookup` `{other}` on `{}` in `{path}`",
                b.symbol
            )));
        }
    };
    let metamethod = match b.metamethod.as_deref().unwrap_or("observable") {
        "observable" => MetamethodMode::Observable,
        "raw" => MetamethodMode::None,
        other => {
            return Err(FfiError::new(format!(
                "invalid `metamethod` `{other}` on `{}` in `{path}`",
                b.symbol
            )));
        }
    };
    let reentrancy = match b.reentrancy.as_deref().unwrap_or("reentrant") {
        "reentrant" => ReentrancyMode::Reentrant,
        "non_reentrant" => ReentrancyMode::None,
        other => {
            return Err(FfiError::new(format!(
                "invalid `reentrancy` `{other}` on `{}` in `{path}`",
                b.symbol
            )));
        }
    };
    let mut caller = match b.caller_context.as_deref().unwrap_or("normal") {
        "normal" => CallerContext::Normal,
        "sensitive" => CallerContext::Sensitive,
        "intrinsic" => CallerContext::Intrinsic,
        "restricted_snippet" => CallerContext::RestrictedSnippet,
        other => {
            return Err(FfiError::new(format!(
                "invalid `caller_context` `{other}` on `{}` in `{path}`",
                b.symbol
            )));
        }
    };
    if matches!(
        security,
        "protected" | "protected_guarded" | "combat_restricted" | "secret_predicate"
    ) && caller == CallerContext::Normal
    {
        caller = CallerContext::Sensitive;
    }

    let combat = match (security, protected_in_combat) {
        ("protected", _) => CombatPolicy::Protected,
        ("protected_guarded", _) | (_, true) => CombatPolicy::RuntimeCheck,
        _ => CombatPolicy::None,
    };

    for req in &b.required_observations {
        if !KNOWN_REQUIRED_OBSERVATIONS.contains(&req.as_str()) {
            return Err(FfiError::new(format!(
                "unknown required observation `{req}` on `{}` in `{path}`",
                b.symbol
            )));
        }
    }

    let secret_sink = b.secret_sink || (security == "secret_predicate" && has_secret_param);
    Ok(SymbolObservations {
        yields: b.may_yield || b.suspends,
        pure_call: false,
        retention,
        lookup,
        metamethod,
        reentrancy,
        caller,
        combat,
        secret: SecretObservation {
            result: may_return_secret,
            sink: secret_sink,
            args: b.secret_args.clone(),
        },
        required: b.required_observations.clone(),
    })
}
