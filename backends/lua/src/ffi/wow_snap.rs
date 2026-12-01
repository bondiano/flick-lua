//! Static parser for pinned World of Warcraft API snapshots (`api-snapshot.json`).
//!
//! Enforces client flavor, build version, source mirror/revision, combat
//! protection, Blizzard Midnight secret-value observations, callback retention,
//! and restricted-snippet refusals without executing Lua code.

use std::collections::{BTreeMap, BTreeSet};

use flick_backend::sha256;
use serde::Deserialize;
use serde_json::Value as JsonValue;

use super::guard::{reject_executable_json, reject_if_lua_script};
use super::surface::{
    BlockKind, CallTarget, DialectReq, EventStyle, FfiError, InputKind, LuaParam, LuaSignature,
    LuaSurface, LuaSymbol, LuaType, NominalType, RetentionPolicy, ReturnShape, SymbolObservations,
    flick_ident, pascal_case,
};
use super::type_expr::{TypeScope, apply_correlated_return_convention, wrap_optional};
use super::wow_curated::{build_wow_observations, ensure_wow_handle, resolve_wow_signature};

#[derive(Debug, Deserialize)]
struct WowSnapshot {
    #[serde(default)]
    schema_version: Option<u32>,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    package_version: Option<String>,
    #[serde(default)]
    input_revision: Option<String>,
    #[serde(default)]
    profiles: BTreeMap<String, WowProfilePin>,
    #[serde(default)]
    restricted_snippet_policy: Option<RestrictedSnippetPolicy>,
    #[serde(default)]
    types: Vec<WowTypeDecl>,
    #[serde(default)]
    bindings: Vec<WowBindingDecl>,
}

#[derive(Debug, Deserialize)]
struct WowProfilePin {
    #[serde(default)]
    environment: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    build: Option<String>,
    #[serde(default)]
    interface: Option<u32>,
    #[serde(default)]
    source_mirror: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RestrictedSnippetPolicy {
    #[serde(default)]
    refused_apis: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct WowTypeDecl {
    name: String,
    #[serde(default)]
    secret: bool,
    #[serde(default)]
    region_scoped: bool,
    #[serde(default)]
    doc: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WowBindingDecl {
    pub(super) symbol: String,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) kind: Option<String>,
    #[serde(default)]
    pub(super) flavors: Vec<String>,
    #[serde(default)]
    pub(super) security: Option<String>,
    #[serde(default)]
    pub(super) may_return_secret: Option<bool>,
    #[serde(default)]
    pub(super) protected_in_combat: Option<bool>,
    #[serde(default)]
    pub(super) secret_sink: bool,
    #[serde(default)]
    pub(super) secret_args: Vec<usize>,
    #[serde(default)]
    pub(super) caller_context: Option<String>,
    #[serde(default)]
    pub(super) retention: Option<String>,
    #[serde(default)]
    pub(super) reentrancy: Option<String>,
    #[serde(default)]
    pub(super) lookup: Option<String>,
    #[serde(default)]
    pub(super) metamethod: Option<String>,
    #[serde(default)]
    pub(super) may_yield: bool,
    #[serde(default)]
    pub(super) suspends: bool,
    #[serde(default)]
    pub(super) params: Option<Vec<WowParamDecl>>,
    #[serde(default)]
    pub(super) returns: Option<Vec<String>>,
    #[serde(default)]
    pub(super) return_convention: Option<String>,
    #[serde(default)]
    pub(super) required_observations: Vec<String>,
    #[serde(default)]
    pub(super) notes: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WowParamDecl {
    pub(super) name: String,
    #[serde(rename = "type")]
    pub(super) ty: String,
    #[serde(default)]
    pub(super) optional: bool,
}

/// Parses a pinned `WoW` `api-snapshot.json` file into [`LuaSurface`].
pub(crate) fn parse_wow_snapshot(
    path: &str,
    text: &str,
    name_override: Option<&str>,
    flavor_override: Option<&str>,
) -> Result<LuaSurface, FfiError> {
    let raw_json: JsonValue = serde_json::from_str(text).map_err(|e| {
        if let Some(exec) = reject_if_lua_script(path, text) {
            return exec;
        }
        FfiError::new(format!("invalid WoW snapshot JSON in `{path}`: {e}")).at(path, 0, 0)
    })?;
    reject_executable_json(path, &raw_json)?;

    let snap: WowSnapshot = serde_json::from_value(raw_json).map_err(|e| {
        FfiError::new(format!("malformed WoW snapshot schema in `{path}`: {e}")).at(path, 0, 0)
    })?;
    let _ = (snap.schema_version, &snap.package_version);

    let (chosen_flavor, version, build, revision) =
        select_wow_profile(path, &snap, flavor_override)?;

    let refused_set: BTreeSet<&str> = snap
        .restricted_snippet_policy
        .as_ref()
        .map_or_default(|p| p.refused_apis.iter().map(String::as_str).collect());

    let mut scope = TypeScope::default();
    for td in &snap.types {
        let hname = pascal_case(&td.name, "Wow");
        scope.handles.insert(
            hname.clone(),
            NominalType {
                name: hname,
                region_scoped: td.region_scoped,
                secret: td.secret,
                doc: td.doc.clone(),
            },
        );
    }

    let mut symbols = Vec::new();
    for b in &snap.bindings {
        if b.flavors.is_empty() {
            return Err(FfiError::new(format!(
                "missing required `flavors` list on WoW binding `{}` in `{path}`",
                b.symbol
            ))
            .at(path, 0, 0));
        }
        if !b.flavors.iter().any(|f| f == &chosen_flavor) {
            continue;
        }
        symbols.push(convert_wow_binding(
            path,
            b,
            &refused_set,
            &mut scope,
            &revision,
        )?);
    }
    append_refused_snippet_apis(&snap, &revision, &mut symbols);

    let pkg = name_override
        .map(str::to_owned)
        .or(snap.package)
        .unwrap_or_else(|| "wow".to_owned());

    Ok(LuaSurface {
        kind: InputKind::WowSnapshot,
        source_path: path.to_owned(),
        source_sha256: sha256(text.as_bytes()),
        package: pkg,
        flavor: Some(chosen_flavor.clone()),
        version: Some(version),
        build: Some(build),
        input_revision: Some(revision),
        dialect: DialectReq::Lua51,
        when_condition: format!("lua && {chosen_flavor}"),
        host_tags: vec![chosen_flavor],
        types: scope.handles,
        enums: scope.enums,
        symbols,
    })
}

fn append_refused_snippet_apis(snap: &WowSnapshot, revision: &str, symbols: &mut Vec<LuaSymbol>) {
    let Some(policy) = &snap.restricted_snippet_policy else {
        return;
    };
    for api in &policy.refused_apis {
        if symbols.iter().any(|s| s.symbol == *api) {
            continue;
        }
        symbols.push(
            LuaSymbol {
                symbol: api.clone(),
                flick_name: flick_ident(api),
                target: CallTarget::Blocked(
                    BlockKind::Unsupported,
                    format!(
                        "Blizzard restricted-environment snippet API `{api}` is refused for ordinary Flick code"
                    ),
                ),
                signatures: Vec::new(),
                observations: SymbolObservations::default(),
                fingerprint: String::new(),
                doc: None,
            }
            .with_computed_fingerprint(Some(revision)),
        );
    }
}

fn select_wow_profile(
    path: &str,
    snap: &WowSnapshot,
    flavor_override: Option<&str>,
) -> Result<(String, String, String, String), FfiError> {
    if snap.profiles.is_empty() {
        return Err(FfiError::new(format!(
            "missing required `profiles` table in WoW API snapshot `{path}`"
        ))
        .at(path, 0, 0));
    }
    let chosen_flavor = match flavor_override {
        Some(flv) => {
            if !snap.profiles.contains_key(flv) {
                let available: Vec<&str> = snap.profiles.keys().map(String::as_str).collect();
                return Err(FfiError::new(format!(
                    "WoW snapshot `{path}` has no profile `{flv}`; available flavors: {}",
                    available.join(", ")
                ))
                .at(path, 0, 0));
            }
            flv.to_owned()
        }
        None if snap.profiles.contains_key("wow-retail") => "wow-retail".to_owned(),
        None => snap
            .profiles
            .keys()
            .next()
            .expect("non-empty profiles")
            .clone(),
    };
    let pin = &snap.profiles[&chosen_flavor];
    let _ = (&pin.environment, pin.interface);
    let version = pin
        .version
        .clone()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            FfiError::new(format!(
                "missing required `version` on profile `{chosen_flavor}` in `{path}`"
            ))
            .at(path, 0, 0)
        })?;
    let build = pin
        .build
        .clone()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            FfiError::new(format!(
                "missing required `build` on profile `{chosen_flavor}` in `{path}`"
            ))
            .at(path, 0, 0)
        })?;
    let revision = snap
        .input_revision
        .clone()
        .or_else(|| {
            pin.source_mirror
                .as_deref()
                .and_then(|u| u.rsplit('/').next().map(str::to_owned))
        })
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            FfiError::new(format!(
                "missing required `input_revision` or `source_mirror` on profile `{chosen_flavor}` in `{path}`"
            ))
            .at(path, 0, 0)
        })?;
    Ok((chosen_flavor, version, build, revision))
}

fn convert_wow_binding(
    path: &str,
    b: &WowBindingDecl,
    refused_set: &BTreeSet<&str>,
    scope: &mut TypeScope,
    revision: &str,
) -> Result<LuaSymbol, FfiError> {
    let (security, may_return_secret, protected_in_combat) = require_wow_security(path, b)?;
    let is_restricted_snippet = refused_set.contains(b.symbol.as_str())
        || security == "restricted_snippet"
        || b.caller_context.as_deref() == Some("restricted_snippet");

    let flick_name = b
        .name
        .as_deref()
        .map_or_else(|| flick_ident(&b.symbol), flick_ident);

    if is_restricted_snippet {
        return Ok(LuaSymbol {
            symbol: b.symbol.clone(),
            flick_name,
            target: CallTarget::Blocked(
                BlockKind::Unsupported,
                format!(
                    "Blizzard restricted-environment snippet API `{}` is refused for ordinary Flick code",
                    b.symbol
                ),
            ),
            signatures: Vec::new(),
            observations: SymbolObservations::default(),
            fingerprint: String::new(),
            doc: b.notes.clone(),
        }
        .with_computed_fingerprint(Some(revision)));
    }

    let (mut params, mut ret, inferred_retention) =
        resolve_wow_signature(b, may_return_secret, scope);
    let target = resolve_wow_target(path, b, scope, &mut params)?;

    if let Some(conv) = b.return_convention.as_deref() {
        if conv == "nullable" {
            if let ReturnShape::Single(inner) = ret {
                ret = ReturnShape::Single(wrap_optional(inner));
            }
        } else if matches!(conv, "nil_err" | "ok_err") {
            ret = apply_correlated_return_convention(ret, conv);
        }
    }

    let has_callback = matches!(target, CallTarget::Event { .. })
        || params
            .iter()
            .any(|p| matches!(p.ty, LuaType::Callback { .. }));
    let explicit_retention = match &b.retention {
        Some(r) => Some(
            RetentionPolicy::parse(r)
                .map_err(|e| FfiError::new(format!("`{}` in `{path}`: {e}", b.symbol)))?,
        ),
        None => inferred_retention,
    };
    if has_callback && explicit_retention.is_none() {
        return Err(FfiError::new(format!(
            "missing required callback `retention` metadata on WoW binding `{}` in `{path}`",
            b.symbol
        ))
        .at(path, 0, 0));
    }

    let has_secret_param = params.iter().any(|p| {
        matches!(
            &p.ty,
            LuaType::Handle { name, .. } if scope.handles.get(name).is_some_and(|h| h.secret)
        )
    });
    let obs = build_wow_observations(
        path,
        b,
        security,
        may_return_secret,
        protected_in_combat,
        has_secret_param,
        explicit_retention,
    )?;

    Ok(LuaSymbol {
        symbol: b.symbol.clone(),
        flick_name,
        target,
        signatures: vec![LuaSignature {
            type_params: Vec::new(),
            params,
            variadic: None,
            ret,
        }],
        observations: obs,
        fingerprint: String::new(),
        doc: b.notes.clone(),
    }
    .with_computed_fingerprint(Some(revision)))
}

fn require_wow_security<'a>(
    path: &str,
    b: &'a WowBindingDecl,
) -> Result<(&'a str, bool, bool), FfiError> {
    let security = b
        .security
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            FfiError::new(format!(
                "missing required `security` metadata on WoW binding `{}` in `{path}`",
                b.symbol
            ))
            .at(path, 0, 0)
        })?;
    if security == "static_capability" {
        return Err(FfiError::new(format!(
            "WoW binding `{}` in `{path}` declares forbidden `security = \"static_capability\"`",
            b.symbol
        ))
        .at(path, 0, 0));
    }
    let may_return_secret = b.may_return_secret.ok_or_else(|| {
        FfiError::new(format!(
            "missing required `may_return_secret` metadata on WoW binding `{}` in `{path}`",
            b.symbol
        ))
        .at(path, 0, 0)
    })?;
    let protected_in_combat = b.protected_in_combat.ok_or_else(|| {
        FfiError::new(format!(
            "missing required `protected_in_combat` metadata on WoW binding `{}` in `{path}`",
            b.symbol
        ))
        .at(path, 0, 0)
    })?;
    Ok((security, may_return_secret, protected_in_combat))
}

fn resolve_wow_target(
    path: &str,
    b: &WowBindingDecl,
    scope: &mut TypeScope,
    params: &mut Vec<LuaParam>,
) -> Result<CallTarget, FfiError> {
    let kind = b.kind.as_deref().unwrap_or_else(|| {
        if b.symbol.contains(':') {
            "method"
        } else {
            "global"
        }
    });
    match kind {
        "method" => {
            let Some((cls_raw, mname)) = b.symbol.split_once(':') else {
                return Err(FfiError::new(format!(
                    "WoW `method` binding `{}` must use `Class:Method` syntax",
                    b.symbol
                ))
                .at(path, 0, 0));
            };
            let cls = ensure_wow_handle(scope, cls_raw, false);
            params.insert(
                0,
                LuaParam {
                    name: "self".into(),
                    ty: LuaType::Handle {
                        name: cls.clone(),
                        region: None,
                    },
                    optional: false,
                },
            );
            Ok(CallTarget::Method {
                class: cls,
                method: mname.trim().to_owned(),
            })
        }
        "event" => {
            let (recv, ev) = match b.symbol.split_once(':') {
                Some((cls_raw, ev_name)) => {
                    let cls = ensure_wow_handle(scope, cls_raw, false);
                    params.insert(
                        0,
                        LuaParam {
                            name: "self".into(),
                            ty: LuaType::Handle {
                                name: cls.clone(),
                                region: None,
                            },
                            optional: false,
                        },
                    );
                    (Some(cls), ev_name.trim().to_owned())
                }
                None => (None, b.symbol.clone()),
            };
            Ok(CallTarget::Event {
                receiver: recv,
                event_name: ev,
                connect_style: EventStyle::MethodCallback,
            })
        }
        "global" => Ok(CallTarget::Global(b.symbol.clone())),
        other => Err(FfiError::new(format!(
            "unknown WoW binding `kind` `{other}` on `{}` in `{path}`",
            b.symbol
        ))),
    }
}
