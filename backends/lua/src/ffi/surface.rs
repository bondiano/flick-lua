//! Normalized static API surface, types, and host observations for
//! `lua:ffi import` and `lua:ffi check`.

use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};

use flick_backend::sha256;
use serde::{Deserialize, Serialize};

use crate::observations::schema::{
    CallerContext, CombatPolicy, LookupMode, MetamethodMode, ReentrancyMode,
};

pub(crate) use super::policy::{
    BindingStatus, ExportPolicy, FfiLockfile, LockEntry, LuaPolicy, flick_ident, is_flick_keyword,
    module_part, pascal_case, quote_flick,
};

/// Supported static API input formats accepted by `lua:ffi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum InputKind {
    Luau,
    LuaLs,
    RobloxDump,
    Love,
    WowSnapshot,
}

impl InputKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Luau => "luau",
            Self::LuaLs => "luals",
            Self::RobloxDump => "roblox-dump",
            Self::Love => "love",
            Self::WowSnapshot => "wow-snapshot",
        }
    }

    pub(crate) fn parse_flag(raw: &str) -> Result<Option<Self>, FfiError> {
        match raw.trim() {
            "" | "auto" => Ok(None),
            "luau" | "d.luau" => Ok(Some(Self::Luau)),
            "luals" | "lua-ls" | "d.lua" => Ok(Some(Self::LuaLs)),
            "roblox-dump" | "roblox" => Ok(Some(Self::RobloxDump)),
            "love" | "love2d" => Ok(Some(Self::Love)),
            "wow-snapshot" | "wow" => Ok(Some(Self::WowSnapshot)),
            other => Err(FfiError::new(format!(
                "unknown `--kind {other}`; expected `auto`, `luau`, `luals`, `roblox-dump`, `love`, or `wow-snapshot`"
            ))),
        }
    }

    /// Whether bindings from this source carry reviewed host provenance by default.
    pub(crate) const fn is_reviewed_source(self) -> bool {
        matches!(self, Self::Love | Self::WowSnapshot)
    }
}

impl Display for InputKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Required Lua VM dialect for a generated module or `[host]` package.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DialectReq {
    #[default]
    Any,
    Lua51,
    LuaJit,
}

impl DialectReq {
    pub(crate) const fn requires_expr(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::Lua51 => Some("lua51"),
            Self::LuaJit => Some("luajit"),
        }
    }
}

/// Static error raised while parsing or validating FFI definitions or policies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FfiError {
    pub code: &'static str,
    pub message: String,
    pub path: Option<String>,
    pub span: Option<(u32, u32)>,
    pub help: Option<String>,
}

impl FfiError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            code: "F008",
            message: message.into(),
            path: None,
            span: None,
            help: None,
        }
    }

    pub(crate) fn at(mut self, path: impl Into<String>, start: u32, end: u32) -> Self {
        self.path = Some(path.into());
        self.span = Some((start, end));
        self
    }

    pub(crate) fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }
}

impl Display for FfiError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Complete normalized surface parsed from one static Lua/Luau/JSON/TOML definition file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LuaSurface {
    pub kind: InputKind,
    pub source_path: String,
    pub source_sha256: String,
    pub package: String,
    pub flavor: Option<String>,
    pub version: Option<String>,
    pub build: Option<String>,
    pub input_revision: Option<String>,
    pub dialect: DialectReq,
    pub when_condition: String,
    pub host_tags: Vec<String>,
    pub types: BTreeMap<String, NominalType>,
    pub enums: BTreeMap<String, EnumDef>,
    pub symbols: Vec<LuaSymbol>,
}

impl LuaSurface {
    /// Canonical `<profile_or_pkg>@<build_or_ver>` provenance prefix.
    pub(crate) fn provenance_id(&self) -> String {
        let subject = self.flavor.as_deref().unwrap_or(&self.package);
        let ver = self.build.as_deref().or(self.version.as_deref());
        match ver {
            Some(v) if !v.is_empty() => format!("{subject}@{v}"),
            _ => subject.to_owned(),
        }
    }

    /// Looks up an exported symbol by host symbol name or local Flick candidate name.
    pub(crate) fn find(&self, query: &str) -> Option<&LuaSymbol> {
        self.symbols
            .iter()
            .find(|s| s.symbol == query || s.flick_name == query)
    }
}

/// Opaque nominal handle declaration (`type Handle`, `@lua "secret"`, `type Contact (s : Region)`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NominalType {
    pub name: String,
    pub region_scoped: bool,
    pub secret: bool,
    pub doc: Option<String>,
}

/// Literal-backed `untagged type` enum definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EnumDef {
    pub name: String,
    pub variants: Vec<(String, EnumLiteral)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum EnumLiteral {
    Str(String),
    Int(i64),
}

/// One statically parsed API symbol (global function, module export, `:` method, or event).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LuaSymbol {
    /// Canonical source symbol (`"ngx.say"`, `"Instance:FindFirstChild"`, `"Instance.ChildAdded"`).
    pub symbol: String,
    /// Default `snake_case` Flick identifier (`"say"`, `"instance_find_first_child"`, `"on_child_added"`).
    pub flick_name: String,
    pub target: CallTarget,
    pub signatures: Vec<LuaSignature>,
    pub observations: SymbolObservations,
    /// Deterministic `sha256:<hex>` of the symbol's canonical declaration & observations.
    pub fingerprint: String,
    pub doc: Option<String>,
}

impl LuaSymbol {
    pub(crate) fn with_computed_fingerprint(mut self, revision: Option<&str>) -> Self {
        self.fingerprint = compute_symbol_fingerprint(&self, revision);
        self
    }
}

/// How the host symbol is reached at runtime, or why it is blocked before signature conversion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum CallTarget {
    Global(String),
    Module {
        module: String,
        export: String,
    },
    Method {
        class: String,
        method: String,
    },
    Event {
        receiver: Option<String>,
        event_name: String,
        connect_style: EventStyle,
    },
    Blocked(BlockKind, String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EventStyle {
    RobloxSignal,
    MethodCallback,
    GlobalBus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BlockKind {
    NeedsPolicy,
    Unsupported,
}

/// One callable/event signature (multiple entries represent distinct-arity overloads).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct LuaSignature {
    pub type_params: Vec<String>,
    pub params: Vec<LuaParam>,
    pub variadic: Option<LuaType>,
    pub ret: ReturnShape,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct LuaParam {
    pub name: String,
    pub ty: LuaType,
    pub optional: bool,
}

/// Normalized host type before Flick codegen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum LuaType {
    Unit,
    Never,
    Bool,
    Int,
    Float,
    Str,
    Bytes,
    Any,
    TypeParam(String),
    Optional(Box<LuaType>),
    List(Box<LuaType>),
    Tuple(Vec<LuaType>),
    Callback {
        params: Vec<LuaType>,
        result: Box<LuaType>,
        region_param: Option<String>,
    },
    Handle {
        name: String,
        region: Option<String>,
    },
    StringUnion {
        alias: Option<String>,
        literals: Vec<String>,
    },
    Unsupported(String),
}

/// Normalized return arity and error correlation shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum ReturnShape {
    Void,
    Single(LuaType),
    Multi(Vec<LuaType>),
    CorrelatedNilErr { ok: CorrelatedOk, err: LuaType },
    CorrelatedOkErr { ok: CorrelatedOk, err: LuaType },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum CorrelatedOk {
    Unit,
    Single(LuaType),
    Tuple(Vec<LuaType>),
}

/// Callback lifetime contract (`retention call` vs `retention owner`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RetentionPolicy {
    Call,
    Owner,
}

impl RetentionPolicy {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Owner => "owner",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "call" => Ok(Self::Call),
            "owner" | "retained" => Ok(Self::Owner),
            other => Err(format!(
                "invalid retention `{other}`; expected `\"call\"` or `\"owner\"`"
            )),
        }
    }
}

/// Security, yielding, secrecy, and lookup observations attached to a symbol.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SymbolObservations {
    pub yields: bool,
    pub pure_call: bool,
    pub retention: Option<RetentionPolicy>,
    pub lookup: LookupMode,
    pub metamethod: MetamethodMode,
    pub reentrancy: ReentrancyMode,
    pub caller: CallerContext,
    pub combat: CombatPolicy,
    pub secret: SecretObservation,
    pub required: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct SecretObservation {
    pub result: bool,
    pub sink: bool,
    pub args: Vec<usize>,
}

/// Deterministic SHA-256 fingerprint of a symbol's canonical signature, target, and observations.
pub(crate) fn compute_symbol_fingerprint(symbol: &LuaSymbol, revision: Option<&str>) -> String {
    #[derive(Serialize)]
    struct Canonical<'a> {
        symbol: &'a str,
        revision: Option<&'a str>,
        target: &'a CallTarget,
        signatures: &'a [LuaSignature],
        yields: bool,
        retention: Option<RetentionPolicy>,
        lookup: &'static str,
        metamethod: &'static str,
        reentrancy: &'static str,
        caller: &'static str,
        combat: &'static str,
        secret: &'a SecretObservation,
        required: &'a [String],
    }

    let lookup = match symbol.observations.lookup {
        LookupMode::Dynamic => "dynamic",
        LookupMode::Snapshot => "snapshot",
        LookupMode::Stable => "stable",
    };
    let metamethod = match symbol.observations.metamethod {
        MetamethodMode::Observable => "observable",
        MetamethodMode::None => "raw",
    };
    let reentrancy = match symbol.observations.reentrancy {
        ReentrancyMode::Reentrant => "reentrant",
        ReentrancyMode::None => "non_reentrant",
    };
    let caller = match symbol.observations.caller {
        CallerContext::Normal => "normal",
        CallerContext::Sensitive => "sensitive",
        CallerContext::Intrinsic => "intrinsic",
        CallerContext::RestrictedSnippet => "restricted_snippet",
    };
    let combat = match symbol.observations.combat {
        CombatPolicy::None => "none",
        CombatPolicy::RuntimeCheck => "runtime_check",
        CombatPolicy::Protected => "protected",
        CombatPolicy::StaticCapability => "static_capability",
    };
    let canonical = Canonical {
        symbol: &symbol.symbol,
        revision,
        target: &symbol.target,
        signatures: &symbol.signatures,
        yields: symbol.observations.yields,
        retention: symbol.observations.retention,
        lookup,
        metamethod,
        reentrancy,
        caller,
        combat,
        secret: &symbol.observations.secret,
        required: &symbol.observations.required,
    };
    let bytes = serde_json::to_vec(&canonical).expect("canonical symbol shape serializes");
    format!("sha256:{}", sha256(&bytes))
}
