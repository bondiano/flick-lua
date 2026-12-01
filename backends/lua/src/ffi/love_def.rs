//! Static parser for reviewed LÖVE binding definitions (`.json` and `.toml`).
//!
//! Enforces mandatory provenance (`flavor`, `version`, `build`, `input_revision`)
//! and callback-retention metadata, mapping LÖVE `nil_err`/`ok_err`/`multi`
//! returns, colon methods, and region-scoped callback handles (`Contact s`).

use std::collections::BTreeMap;
use std::path::Path;

use flick_backend::sha256;
use serde::Deserialize;
use serde_json::Value as JsonValue;
use toml::Value as TomlValue;

use crate::observations::schema::{
    CallerContext, KNOWN_REQUIRED_OBSERVATIONS, LookupMode, MetamethodMode, ReentrancyMode,
};

use super::guard::{reject_executable_json, reject_executable_toml, reject_if_lua_script};
use super::surface::{
    CallTarget, DialectReq, EnumDef, EnumLiteral, EventStyle, FfiError, InputKind, LuaParam,
    LuaSignature, LuaSurface, LuaSymbol, LuaType, NominalType, RetentionPolicy, ReturnShape,
    SymbolObservations, flick_ident, pascal_case,
};
use super::type_expr::{TypeScope, apply_correlated_return_convention, wrap_optional};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoveManifest {
    #[serde(default)]
    schema_version: Option<u32>,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    flavor: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    build: Option<String>,
    #[serde(default)]
    input_revision: Option<String>,
    #[serde(default)]
    types: Vec<LoveTypeDecl>,
    #[serde(default)]
    enums: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    bindings: Vec<LoveBindingDecl>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoveTypeDecl {
    name: String,
    #[serde(default)]
    region_scoped: bool,
    #[serde(default)]
    secret: bool,
    #[serde(default)]
    doc: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoveBindingDecl {
    symbol: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    params: Vec<LoveParamDecl>,
    #[serde(default)]
    variadic: Option<String>,
    #[serde(default)]
    returns: Vec<String>,
    #[serde(default)]
    return_convention: Option<String>,
    #[serde(default)]
    retention: Option<String>,
    #[serde(default)]
    reentrancy: Option<String>,
    #[serde(default)]
    lookup: Option<String>,
    #[serde(default)]
    metamethod: Option<String>,
    #[serde(default)]
    caller_context: Option<String>,
    #[serde(default)]
    may_yield: bool,
    #[serde(default)]
    suspends: bool,
    #[serde(default)]
    pure_call: bool,
    #[serde(default)]
    required_observations: Vec<String>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoveParamDecl {
    name: String,
    #[serde(rename = "type")]
    ty: String,
    #[serde(default)]
    optional: bool,
}

/// Parses a reviewed LÖVE `.json` or `.toml` binding manifest into [`LuaSurface`].
pub(crate) fn parse_love_definitions(
    path: &str,
    text: &str,
    name_override: Option<&str>,
    flavor_override: Option<&str>,
) -> Result<LuaSurface, FfiError> {
    let manifest = decode_love_manifest(path, text)?;
    let _ = manifest.schema_version;

    let flavor = require_love_field(
        flavor_override.map(str::to_owned).or(manifest.flavor),
        "flavor",
        path,
    )?;
    let version = require_love_field(manifest.version, "version", path)?;
    let build = require_love_field(manifest.build, "build", path)?;
    let revision = require_love_field(manifest.input_revision, "input_revision", path)?;

    let mut scope = build_love_scope(&manifest.types, &manifest.enums);
    let pkg = name_override
        .map(str::to_owned)
        .or(manifest.package)
        .unwrap_or_else(|| "love".to_owned());

    let mut symbols = Vec::with_capacity(manifest.bindings.len());
    for b in &manifest.bindings {
        symbols.push(convert_love_binding(path, b, &mut scope, &revision)?);
    }

    let when_condition = if flavor.starts_with("love") {
        "lua && love".to_owned()
    } else {
        format!("lua && {flavor}")
    };

    Ok(LuaSurface {
        kind: InputKind::Love,
        source_path: path.to_owned(),
        source_sha256: sha256(text.as_bytes()),
        package: pkg,
        flavor: Some(flavor),
        version: Some(version.clone()),
        build: Some(if build.len() <= 16 { build } else { version }),
        input_revision: Some(revision),
        dialect: DialectReq::Any,
        when_condition,
        host_tags: vec!["love".into(), "love115".into()],
        types: scope.handles,
        enums: scope.enums,
        symbols,
    })
}

fn decode_love_manifest(path: &str, text: &str) -> Result<LoveManifest, FfiError> {
    let is_toml = Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("toml"));
    if is_toml {
        let raw_toml: TomlValue = toml::from_str(text).map_err(|e| {
            if let Some(exec) = reject_if_lua_script(path, text) {
                return exec;
            }
            FfiError::new(format!("invalid LÖVE TOML in `{path}`: {}", e.message())).at(path, 0, 0)
        })?;
        reject_executable_toml(path, &raw_toml)?;
        toml::from_str(text)
            .map_err(|e| FfiError::new(format!("`{path}`: {}", e.message())).at(path, 0, 0))
    } else {
        let raw_json: JsonValue = serde_json::from_str(text).map_err(|e| {
            if let Some(exec) = reject_if_lua_script(path, text) {
                return exec;
            }
            FfiError::new(format!("invalid LÖVE JSON in `{path}`: {e}")).at(path, 0, 0)
        })?;
        reject_executable_json(path, &raw_json)?;
        serde_json::from_value(raw_json)
            .map_err(|e| FfiError::new(format!("`{path}`: {e}")).at(path, 0, 0))
    }
}

fn require_love_field(val: Option<String>, field: &str, path: &str) -> Result<String, FfiError> {
    val.filter(|s| !s.trim().is_empty()).ok_or_else(|| {
        FfiError::new(format!(
            "missing required `{field}` metadata in reviewed LÖVE definitions `{path}`"
        ))
        .at(path, 0, 0)
    })
}

fn build_love_scope(types: &[LoveTypeDecl], enums: &BTreeMap<String, Vec<String>>) -> TypeScope {
    let mut scope = TypeScope::default();
    for td in types {
        let hname = pascal_case(&td.name, "Love");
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
    for (ename_raw, lits) in enums {
        let ename = pascal_case(ename_raw, "Love");
        let variants = lits
            .iter()
            .map(|lit| (pascal_case(lit, "V"), EnumLiteral::Str(lit.clone())))
            .collect();
        scope.enums.insert(
            ename.clone(),
            EnumDef {
                name: ename,
                variants,
            },
        );
    }
    scope
}

fn convert_love_binding(
    path: &str,
    b: &LoveBindingDecl,
    scope: &mut TypeScope,
    revision: &str,
) -> Result<LuaSymbol, FfiError> {
    let mut params = Vec::new();
    let target = resolve_love_target(path, b, scope, &mut params)?;

    let mut has_callback = matches!(target, CallTarget::Event { .. });
    for p in &b.params {
        let mut ty = promote_region_callback(scope.parse_type(&p.ty), scope);
        if matches!(ty, LuaType::Callback { .. }) {
            has_callback = true;
        }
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

    let variadic = b.variadic.as_deref().map(|v| scope.parse_type(v));
    let ret = resolve_love_return(path, b, scope)?;

    let retention = match &b.retention {
        Some(raw) => Some(
            RetentionPolicy::parse(raw)
                .map_err(|e| FfiError::new(format!("`{}` in `{path}`: {e}", b.symbol)))?,
        ),
        None => None,
    };
    if has_callback && retention.is_none() {
        return Err(FfiError::new(format!(
            "missing required callback `retention` metadata on reviewed LÖVE binding `{}` in `{path}`",
            b.symbol
        ))
        .at(path, 0, 0));
    }

    let obs = parse_love_observations(path, b, retention)?;
    let default_short = b.symbol.strip_prefix("love.").unwrap_or(&b.symbol);
    let flick_name = b
        .name
        .as_deref()
        .map_or_else(|| flick_ident(default_short), flick_ident);

    Ok(LuaSymbol {
        symbol: b.symbol.clone(),
        flick_name,
        target,
        signatures: vec![LuaSignature {
            type_params: Vec::new(),
            params,
            variadic,
            ret,
        }],
        observations: obs,
        fingerprint: String::new(),
        doc: b.notes.clone(),
    }
    .with_computed_fingerprint(Some(revision)))
}

fn resolve_love_target(
    path: &str,
    b: &LoveBindingDecl,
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
            let Some((cls_raw, method_name)) = b.symbol.split_once(':') else {
                return Err(FfiError::new(format!(
                    "LÖVE `method` binding `{}` must use `Class:method` syntax",
                    b.symbol
                ))
                .at(path, 0, 0));
            };
            let cls = ensure_love_handle(scope, cls_raw);
            let region = scope
                .handles
                .get(&cls)
                .and_then(|h| h.region_scoped.then(|| "s".to_owned()));
            params.push(LuaParam {
                name: "self".into(),
                ty: LuaType::Handle {
                    name: cls.clone(),
                    region,
                },
                optional: false,
            });
            Ok(CallTarget::Method {
                class: cls,
                method: method_name.trim().to_owned(),
            })
        }
        "event" => {
            let (receiver, ev_name) = match b.symbol.split_once(':') {
                Some((cls_raw, ev)) => {
                    let cls = ensure_love_handle(scope, cls_raw);
                    params.push(LuaParam {
                        name: "self".into(),
                        ty: LuaType::Handle {
                            name: cls.clone(),
                            region: None,
                        },
                        optional: false,
                    });
                    (Some(cls), ev.trim().to_owned())
                }
                None => (None, b.symbol.clone()),
            };
            Ok(CallTarget::Event {
                receiver,
                event_name: ev_name,
                connect_style: EventStyle::MethodCallback,
            })
        }
        "global" => Ok(CallTarget::Global(b.symbol.clone())),
        other => Err(FfiError::new(format!(
            "unknown binding `kind` `{other}` on `{}` in `{path}`",
            b.symbol
        ))
        .at(path, 0, 0)),
    }
}

fn ensure_love_handle(scope: &mut TypeScope, cls_raw: &str) -> String {
    let cls = pascal_case(cls_raw, "Love");
    scope
        .handles
        .entry(cls.clone())
        .or_insert_with(|| NominalType {
            name: cls.clone(),
            region_scoped: false,
            secret: false,
            doc: None,
        });
    cls
}

fn resolve_love_return(
    path: &str,
    b: &LoveBindingDecl,
    scope: &TypeScope,
) -> Result<ReturnShape, FfiError> {
    let mut ret = match b.returns.as_slice() {
        [] => ReturnShape::Void,
        [one] => {
            let ty = scope.parse_type(one);
            if ty == LuaType::Unit {
                ReturnShape::Void
            } else {
                ReturnShape::Single(ty)
            }
        }
        many => ReturnShape::Multi(many.iter().map(|r| scope.parse_type(r)).collect()),
    };

    if let Some(conv) = b.return_convention.as_deref() {
        match conv {
            "single" => {}
            "nullable" => {
                if let ReturnShape::Single(inner) = ret {
                    ret = ReturnShape::Single(wrap_optional(inner));
                }
            }
            "multi" => {
                if let ReturnShape::Single(LuaType::Tuple(items)) = ret {
                    ret = ReturnShape::Multi(items);
                }
            }
            "nil_err" | "ok_err" => {
                ret = apply_correlated_return_convention(ret, conv);
            }
            other => {
                return Err(FfiError::new(format!(
                    "invalid `return_convention` `{other}` on `{}` in `{path}`",
                    b.symbol
                ))
                .at(path, 0, 0));
            }
        }
    }
    Ok(ret)
}

fn promote_region_callback(ty: LuaType, scope: &TypeScope) -> LuaType {
    match ty {
        LuaType::Callback {
            params,
            result,
            mut region_param,
        } => {
            let has_region_handle = params.iter().any(|p| {
                matches!(
                    p,
                    LuaType::Handle {
                        region: Some(_),
                        ..
                    }
                )
            });
            if has_region_handle && region_param.is_none() {
                region_param = Some("s".into());
            }
            let _ = scope;
            LuaType::Callback {
                params,
                result,
                region_param,
            }
        }
        other => other,
    }
}

fn parse_love_observations(
    path: &str,
    b: &LoveBindingDecl,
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
    let caller = match b.caller_context.as_deref().unwrap_or("normal") {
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
    for req in &b.required_observations {
        if !KNOWN_REQUIRED_OBSERVATIONS.contains(&req.as_str()) {
            return Err(FfiError::new(format!(
                "unknown required observation `{req}` on `{}` in `{path}`",
                b.symbol
            )));
        }
    }
    Ok(SymbolObservations {
        yields: b.may_yield || b.suspends,
        pure_call: b.pure_call,
        retention,
        lookup,
        metamethod,
        reentrancy,
        caller,
        required: b.required_observations.clone(),
        ..SymbolObservations::default()
    })
}
