//! Static Roblox engine API dump (`.json`) parser.
//!
//! Reads `Classes` (`Function`, `Event`, `Callback`, `Security`, `Tags`) and
//! `Enums` statically without executing code.

use std::collections::BTreeMap;

use flick_backend::sha256;
use serde::Deserialize;
use serde_json::Value as JsonValue;

use super::guard::{reject_executable_json, reject_if_lua_script};
use super::surface::{
    BlockKind, CallTarget, DialectReq, EnumDef, EnumLiteral, EventStyle, FfiError, InputKind,
    LuaParam, LuaSignature, LuaSurface, LuaSymbol, LuaType, NominalType, RetentionPolicy,
    ReturnShape, SymbolObservations, flick_ident, pascal_case,
};
use super::type_expr::wrap_optional;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RobloxDump {
    version: u32,
    #[serde(default)]
    build: Option<String>,
    #[serde(default)]
    revision: Option<String>,
    #[serde(default)]
    classes: Vec<RobloxClass>,
    #[serde(default)]
    enums: Vec<RobloxEnum>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RobloxClass {
    name: String,
    #[serde(default)]
    superclass: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    members: Vec<RobloxMember>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RobloxMember {
    member_type: String,
    name: String,
    #[serde(default)]
    parameters: Vec<RobloxParam>,
    #[serde(default)]
    return_type: Option<RobloxReturn>,
    #[serde(default)]
    security: Option<RobloxSecurity>,
    #[serde(default)]
    thread_safety: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RobloxReturn {
    One(RobloxTypeRef),
    Many(Vec<RobloxTypeRef>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RobloxSecurity {
    Simple(String),
    ReadWrite {
        #[serde(rename = "Read")]
        read: String,
        #[serde(rename = "Write")]
        write: String,
    },
}

impl RobloxSecurity {
    fn restriction(&self) -> Option<String> {
        match self {
            Self::Simple(s) if s == "None" || s.is_empty() => None,
            Self::Simple(s) => Some(s.clone()),
            Self::ReadWrite { read, write } if read == "None" && write == "None" => None,
            Self::ReadWrite { read, write } => Some(format!("Read={read}, Write={write}")),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RobloxParam {
    name: String,
    #[serde(rename = "Type")]
    ty: RobloxTypeRef,
    #[serde(default)]
    default: Option<JsonValue>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RobloxTypeRef {
    #[serde(default)]
    category: String,
    name: String,
    #[serde(default)]
    optional: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RobloxEnum {
    name: String,
    #[serde(default)]
    items: Vec<RobloxEnumItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RobloxEnumItem {
    name: String,
    value: i64,
}

/// Parses a static Roblox API dump JSON document into a [`LuaSurface`].
pub(crate) fn parse_roblox_dump(
    path: &str,
    text: &str,
    name_override: Option<&str>,
    flavor_override: Option<&str>,
) -> Result<LuaSurface, FfiError> {
    let raw_json: JsonValue = serde_json::from_str(text).map_err(|e| {
        if let Some(exec) = reject_if_lua_script(path, text) {
            return exec;
        }
        FfiError::new(format!("invalid Roblox API dump JSON in `{path}`: {e}")).at(path, 0, 0)
    })?;
    reject_executable_json(path, &raw_json)?;

    let dump: RobloxDump = serde_json::from_value(raw_json).map_err(|e| {
        FfiError::new(format!("malformed Roblox API dump schema in `{path}`: {e}")).at(path, 0, 0)
    })?;
    if dump.version == 0 {
        return Err(FfiError::new(format!(
            "unsupported Roblox API dump `Version: 0` in `{path}`"
        )));
    }

    let mut handles = BTreeMap::new();
    for cls in &dump.classes {
        let hname = pascal_case(&cls.name, "Rbx");
        let doc = cls
            .superclass
            .as_deref()
            .filter(|s| *s != "<<<ROOT>>>")
            .map(|sup| format!("Roblox `{}` engine class (extends `{sup}`).", cls.name));
        handles.insert(
            hname.clone(),
            NominalType {
                name: hname,
                region_scoped: false,
                secret: false,
                doc,
            },
        );
    }

    let mut enums = BTreeMap::new();
    for en in &dump.enums {
        let ename = pascal_case(&en.name, "Rbx");
        let mut variants = Vec::new();
        for item in &en.items {
            let vname = pascal_case(&format!("{}_{}", en.name, item.name), "V");
            variants.push((vname, EnumLiteral::Int(item.value)));
        }
        if !variants.is_empty() {
            enums.insert(
                ename.clone(),
                EnumDef {
                    name: ename,
                    variants,
                },
            );
        }
    }

    let revision = dump.revision.clone();
    let mut symbols = Vec::new();
    for cls in &dump.classes {
        let class_name = pascal_case(&cls.name, "Rbx");
        let _ = &cls.tags;
        for member in &cls.members {
            if let Some(sym) = convert_member(&class_name, member, &enums, revision.as_deref()) {
                symbols.push(sym);
            }
        }
    }

    let pkg = name_override.map_or_else(|| "roblox".to_owned(), str::to_owned);
    let host = flavor_override.unwrap_or("roblox");
    let ver = dump
        .build
        .clone()
        .or_else(|| Some(format!("v{}", dump.version)));

    Ok(LuaSurface {
        kind: InputKind::RobloxDump,
        source_path: path.to_owned(),
        source_sha256: sha256(text.as_bytes()),
        package: pkg,
        flavor: Some(host.to_owned()),
        version: ver,
        build: dump.build,
        input_revision: revision,
        dialect: DialectReq::Lua51,
        when_condition: format!("lua && {host}"),
        host_tags: vec![host.to_owned(), "luau".into(), "custom-host".into()],
        types: handles,
        enums,
        symbols,
    })
}

fn convert_member(
    class_name: &str,
    member: &RobloxMember,
    enums: &BTreeMap<String, EnumDef>,
    revision: Option<&str>,
) -> Option<LuaSymbol> {
    let restriction = member
        .security
        .as_ref()
        .and_then(RobloxSecurity::restriction);
    let yields = member
        .tags
        .iter()
        .any(|t| matches!(t.as_str(), "Yields" | "CanYield"));
    let custom_lua_state = member.tags.iter().any(|t| t == "CustomLuaState");
    let _ = &member.thread_safety;

    let sym = match member.member_type.as_str() {
        "Function" => convert_function_member(
            class_name,
            member,
            enums,
            restriction,
            yields,
            custom_lua_state,
        ),
        "Event" => convert_event_member(class_name, member, enums, restriction),
        "Callback" => convert_callback_member(class_name, member, enums, restriction),
        _ => return None,
    };
    Some(sym.with_computed_fingerprint(revision))
}

fn self_param(class_name: &str) -> LuaParam {
    LuaParam {
        name: "self".into(),
        ty: LuaType::Handle {
            name: class_name.to_owned(),
            region: None,
        },
        optional: false,
    }
}

fn convert_function_member(
    class_name: &str,
    member: &RobloxMember,
    enums: &BTreeMap<String, EnumDef>,
    restriction: Option<String>,
    yields: bool,
    custom_lua_state: bool,
) -> LuaSymbol {
    let symbol = format!("{class_name}:{}", member.name);
    let flick_name = flick_ident(&format!("{class_name}_{}", member.name));
    let mut params = vec![self_param(class_name)];
    let mut variadic = None;
    for p in &member.parameters {
        if p.ty.name == "Tuple" && p.ty.category == "Primitive" {
            variadic = Some(LuaType::Any);
            continue;
        }
        let mut ty = convert_rbx_type(&p.ty, enums);
        if p.default.is_some() {
            ty = wrap_optional(ty);
        }
        let optional = matches!(ty, LuaType::Optional(_));
        params.push(LuaParam {
            name: p.name.clone(),
            ty,
            optional,
        });
    }
    let ret = convert_rbx_return(member.return_type.as_ref(), enums);
    let target = if let Some(sec) = restriction {
        CallTarget::Blocked(
            BlockKind::Unsupported,
            format!("Roblox security `{sec}` cannot be called by ordinary Luau scripts"),
        )
    } else if custom_lua_state {
        CallTarget::Blocked(
            BlockKind::Unsupported,
            "member carries `CustomLuaState` tag".into(),
        )
    } else {
        CallTarget::Method {
            class: class_name.to_owned(),
            method: member.name.clone(),
        }
    };
    LuaSymbol {
        symbol,
        flick_name,
        target,
        signatures: vec![LuaSignature {
            type_params: Vec::new(),
            params,
            variadic,
            ret,
        }],
        observations: SymbolObservations {
            yields,
            ..SymbolObservations::default()
        },
        fingerprint: String::new(),
        doc: None,
    }
}

fn convert_event_member(
    class_name: &str,
    member: &RobloxMember,
    enums: &BTreeMap<String, EnumDef>,
    restriction: Option<String>,
) -> LuaSymbol {
    let symbol = format!("{class_name}.{}", member.name);
    let flick_name = flick_ident(&format!("{class_name}_on_{}", member.name));
    let mut params = vec![self_param(class_name)];
    for p in &member.parameters {
        let ty = convert_rbx_type(&p.ty, enums);
        let optional = matches!(ty, LuaType::Optional(_));
        params.push(LuaParam {
            name: p.name.clone(),
            ty,
            optional,
        });
    }
    let target = match restriction {
        Some(sec) => CallTarget::Blocked(
            BlockKind::Unsupported,
            format!("Roblox event security `{sec}` is restricted"),
        ),
        None => CallTarget::Event {
            receiver: Some(class_name.to_owned()),
            event_name: member.name.clone(),
            connect_style: EventStyle::RobloxSignal,
        },
    };
    LuaSymbol {
        symbol,
        flick_name,
        target,
        signatures: vec![LuaSignature {
            type_params: Vec::new(),
            params,
            variadic: None,
            ret: ReturnShape::Void,
        }],
        observations: SymbolObservations {
            retention: Some(RetentionPolicy::Owner),
            ..SymbolObservations::default()
        },
        fingerprint: String::new(),
        doc: None,
    }
}

fn convert_callback_member(
    class_name: &str,
    member: &RobloxMember,
    enums: &BTreeMap<String, EnumDef>,
    restriction: Option<String>,
) -> LuaSymbol {
    let symbol = format!("{class_name}.{}", member.name);
    let flick_name = flick_ident(&format!("{class_name}_set_{}", member.name));
    let cb_params: Vec<LuaType> = member
        .parameters
        .iter()
        .map(|p| convert_rbx_type(&p.ty, enums))
        .collect();
    let cb_ret = match convert_rbx_return(member.return_type.as_ref(), enums) {
        ReturnShape::Single(t) => t,
        ReturnShape::Multi(items) => LuaType::Tuple(items),
        ReturnShape::Void
        | ReturnShape::CorrelatedNilErr { .. }
        | ReturnShape::CorrelatedOkErr { .. } => LuaType::Unit,
    };
    let params = vec![
        self_param(class_name),
        LuaParam {
            name: "callback".into(),
            ty: LuaType::Callback {
                params: cb_params,
                result: Box::new(cb_ret),
                region_param: None,
            },
            optional: false,
        },
    ];
    let target = match restriction {
        Some(sec) => CallTarget::Blocked(
            BlockKind::Unsupported,
            format!("Roblox callback security `{sec}` is restricted"),
        ),
        None => CallTarget::Method {
            class: class_name.to_owned(),
            method: format!("Set{}", member.name),
        },
    };
    LuaSymbol {
        symbol,
        flick_name,
        target,
        signatures: vec![LuaSignature {
            type_params: Vec::new(),
            params,
            variadic: None,
            ret: ReturnShape::Void,
        }],
        observations: SymbolObservations::default(),
        fingerprint: String::new(),
        doc: None,
    }
}

fn convert_rbx_return(
    ret: Option<&RobloxReturn>,
    enums: &BTreeMap<String, EnumDef>,
) -> ReturnShape {
    let Some(ret) = ret else {
        return ReturnShape::Void;
    };
    match ret {
        RobloxReturn::One(t) => {
            if t.name == "null" || t.name == "void" {
                ReturnShape::Void
            } else {
                ReturnShape::Single(convert_rbx_type(t, enums))
            }
        }
        RobloxReturn::Many(items) => match items.as_slice() {
            [] => ReturnShape::Void,
            [one] => ReturnShape::Single(convert_rbx_type(one, enums)),
            many => ReturnShape::Multi(many.iter().map(|t| convert_rbx_type(t, enums)).collect()),
        },
    }
}

fn convert_rbx_type(t: &RobloxTypeRef, enums: &BTreeMap<String, EnumDef>) -> LuaType {
    let opt_suffix = t.name.ends_with('?');
    let base_name = t.name.trim_end_matches('?');
    let base = match (t.category.as_str(), base_name) {
        (_, "null" | "void" | "()") => LuaType::Unit,
        (_, "bool" | "boolean") => LuaType::Bool,
        (_, "int" | "int32") => LuaType::Int,
        (_, "int64") => LuaType::Unsupported(
            "Roblox `int64` exceeds portable Lua 5.1 IEEE 754 `number` precision".into(),
        ),
        (_, "float" | "double" | "number") => LuaType::Float,
        (_, "string" | "Content" | "BinaryString") => LuaType::Str,
        (_, "buffer" | "SharedString") => LuaType::Bytes,
        (_, "Variant" | "any" | "Objects") => {
            if base_name == "Objects" {
                LuaType::List(Box::new(LuaType::Handle {
                    name: "Instance".into(),
                    region: None,
                }))
            } else {
                LuaType::Any
            }
        }
        (_, "Array") => LuaType::List(Box::new(LuaType::Any)),
        (_, "Dictionary" | "Map") => LuaType::Unsupported(
            "Roblox `Dictionary` table has no fixed `flick.lua-ffi` schema".into(),
        ),
        (_, "Function") => LuaType::Unsupported(
            "untyped Roblox `Function` parameter lacks argument/return arity".into(),
        ),
        ("Enum", name) => {
            let ename = pascal_case(name, "Rbx");
            if enums.contains_key(&ename) {
                LuaType::Handle {
                    name: ename,
                    region: None,
                }
            } else {
                LuaType::Int
            }
        }
        _ => LuaType::Handle {
            name: pascal_case(base_name, "Rbx"),
            region: None,
        },
    };
    if t.optional || opt_suffix {
        wrap_optional(base)
    } else {
        base
    }
}
