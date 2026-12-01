//! Versioned value-ABI table published by `flick/lua` (`flick.lua-ffi@0.1.0`)
//! and backend-declared Lua foreign adapter words.

use flick_backend::{
    Abi, AbiConversion, AbiDirection, AdapterArg, AdapterArgKind, AdapterWord, TypeFormAttribute,
    ValueAbi, ValueAbiEntry, ValueAbiRefusal,
};

pub(crate) const ABI_NAME: &str = "flick.lua-ffi";
pub(crate) const ABI_VERSION: &str = "0.1.0";

const LUA_ENTRIES: &[(&str, &str, &str, AbiConversion, AbiDirection, &str)] = &[
    (
        "unit",
        "Unit",
        "nil / discarded",
        AbiConversion::None,
        AbiDirection::Both,
        "No Lua parameter with `arity 0`; a foreign `Unit` result discards host return values and yields Flick `()` (held as `true`, never `nil`)",
    ),
    (
        "bool",
        "Bool",
        "boolean",
        AbiConversion::None,
        AbiDirection::Both,
        "Lua `boolean` (`true` or `false`); never truthiness-coerced across FFI",
    ),
    (
        "int",
        "Int",
        "number",
        AbiConversion::None,
        AbiDirection::Both,
        "Lua IEEE 754 binary64 `number` wrapped to signed 32-bit integer (`Int32`) on ingress",
    ),
    (
        "int8",
        "Int8",
        "number",
        AbiConversion::None,
        AbiDirection::Both,
        "Lua `number` wrapped to signed 8-bit integer on ingress",
    ),
    (
        "int16",
        "Int16",
        "number",
        AbiConversion::None,
        AbiDirection::Both,
        "Lua `number` wrapped to signed 16-bit integer on ingress",
    ),
    (
        "uint8",
        "UInt8 (Byte)",
        "number",
        AbiConversion::None,
        AbiDirection::Both,
        "Lua `number` masked to unsigned 8-bit integer on ingress",
    ),
    (
        "uint16",
        "UInt16",
        "number",
        AbiConversion::None,
        AbiDirection::Both,
        "Lua `number` masked to unsigned 16-bit integer on ingress",
    ),
    (
        "uint32",
        "UInt32",
        "number",
        AbiConversion::None,
        AbiDirection::Both,
        "Lua `number` masked to unsigned 32-bit integer on ingress",
    ),
    (
        "float",
        "Float",
        "number",
        AbiConversion::None,
        AbiDirection::Both,
        "Lua IEEE 754 binary64 `number`",
    ),
    (
        "float32",
        "Float32",
        "number",
        AbiConversion::None,
        AbiDirection::Both,
        "Lua `number` rounded to IEEE 754 binary32 on ingress",
    ),
    (
        "string",
        "String",
        "string",
        AbiConversion::Copy,
        AbiDirection::Both,
        "Lua byte `string`; host UTF-8 is normalized to WTF-8 (`U+FFFD` for ill-formed bytes) on ingress",
    ),
    (
        "bytes",
        "Bytes",
        "string",
        AbiConversion::None,
        AbiDirection::Both,
        "Immutable Lua raw byte `string` preserving embedded NUL bytes",
    ),
    (
        "never",
        "Never",
        "never",
        AbiConversion::None,
        AbiDirection::Both,
        "Uninhabited bottom type",
    ),
    (
        "option",
        "Option a",
        "nil | T (boundary) or nil-safe tagged table",
        AbiConversion::Copy,
        AbiDirection::Both,
        "Nil-safe tagged variant internally (`None`, `Some None`, `Some false`, `Some ()` never collide); `nullable` maps host `nil` to `None` while preserving `false`, and `optional i` passes `None` as `nil`",
    ),
    (
        "result",
        "Result e a",
        "(V…, E) or (boolean, V | E) or tagged table",
        AbiConversion::Copy,
        AbiDirection::Both,
        "Nil-safe tagged variant internally; `returns nil_err` maps `(val…, err)` (e.g. `love.filesystem.read`) and `returns ok_err` maps `(ok, val_or_err)` into `Result e a`",
    ),
    (
        "tuple",
        "(a, b, …)",
        "multiple return values (r1, r2, …) or dense table",
        AbiConversion::Copy,
        AbiDirection::Both,
        "Multi-return capture via `select('#', ...)` preserving arity, trailing `nil`, and `false` without table holes; dense 1-based table copy when passed or nested",
    ),
    (
        "list",
        "List a",
        "{ T, … }",
        AbiConversion::Copy,
        AbiDirection::Both,
        "Freshly copied 1-based Lua sequence table; host mutations never alias Flick `List`; `variadic` spreads elements as trailing Lua arguments",
    ),
    (
        "func_ref",
        "FuncRef (a -> b)",
        "function(a, …) -> b",
        AbiConversion::None,
        AbiDirection::Both,
        "Capture-free Flick function adapted to host arity with identity preserved across repeated crossings",
    ),
    (
        "function",
        "a -> b",
        "function(a, …) -> b",
        AbiConversion::None,
        AbiDirection::Both,
        "Pure Flick closure or partial application adapted to host arity, preserving staged evaluation, captures, and weak-cached callback identity",
    ),
];

const LUA_UNSUPPORTED: &[(&str, &str)] = &[
    (
        "record",
        "structural records have no stable Lua table layout; use an opaque nominal handle or an explicit codec/adapter",
    ),
    (
        "adt",
        "user-defined ADTs have no stable Lua representation and private variant tags are not a foreign or save format; use an opaque nominal handle or an explicit codec/adapter",
    ),
    (
        "bigint",
        "Lua `number` is IEEE 754 binary64 and cannot represent arbitrary-precision `BigInt`; convert explicitly across FFI",
    ),
    (
        "int64",
        "portable Lua 5.1 `number` loses precision above 2^53; convert `Int64` explicitly or use a host adapter",
    ),
    (
        "uint64",
        "portable Lua 5.1 `number` loses precision above 2^53; convert `UInt64` explicitly or use a host adapter",
    ),
    (
        "js_value",
        "`JsValue` is specific to `flick/js` and not supported by `flick/lua`",
    ),
    (
        "unknown",
        "`Unknown` has no direct Lua representation; use an explicit codec or opaque handle",
    ),
];

/// Returns the backend's refusal reason for an unsupported value-ABI key.
pub(crate) fn unsupported_reason(key: &str) -> &'static str {
    LUA_UNSUPPORTED
        .iter()
        .find_map(|&(k, reason)| (k == key).then_some(reason))
        .unwrap_or(FALLBACK_REASON)
}

pub(crate) const FALLBACK_REASON: &str = "type is outside the `flick.lua-ffi` value ABI; use an opaque nominal handle or an explicit codec/adapter";

/// Publishes the `flick.lua-ffi@0.1.0` value-ABI table for `Descriptor.value_abi`.
pub(crate) fn table() -> ValueAbi {
    ValueAbi {
        abi: Abi {
            name: ABI_NAME.into(),
            version: ABI_VERSION.into(),
        },
        opaque_type: "any".into(),
        catch_error_type: "any".into(),
        catch_lang_item: Some("string".into()),
        entries: LUA_ENTRIES
            .iter()
            .map(
                |&(key, flick_type, host_type, conversion, direction, notes)| ValueAbiEntry {
                    key: key.into(),
                    flick_type: flick_type.into(),
                    host_type: host_type.into(),
                    conversion,
                    direction,
                    notes: notes.into(),
                },
            )
            .collect(),
        unsupported: LUA_UNSUPPORTED
            .iter()
            .map(|&(key, reason)| ValueAbiRefusal {
                key: key.into(),
                reason: reason.into(),
            })
            .collect(),
        fallback_reason: FALLBACK_REASON.into(),
        admits_copied_data: false,
    }
}

/// Lua-specific type-form attributes declared in `Descriptor.type_form_attributes`.
pub(crate) fn type_form_attributes() -> Vec<TypeFormAttribute> {
    vec![TypeFormAttribute {
        name: "lua".into(),
        doc: "Declare a Lua host type contract (`@lua \"secret\"` for an opaque Blizzard Midnight combat-state secret value that flows only to approved sinks).".into(),
    }]
}

/// Whether `adapter` marks parameter 0 as a Lua `:` method receiver (`this` or `method`).
pub(crate) fn is_method_call(adapter: &flick_ir::Adapter) -> bool {
    adapter.has_word("this") || adapter.has_word("method")
}

/// Lua-specific foreign metadata adapter words declared in `Descriptor.foreign_adapters`.
pub(crate) fn adapters() -> Vec<AdapterWord> {
    let mut words = vec![
        AdapterWord {
            name: "this".into(),
            args: vec![],
            repeatable: false,
            doc: "First parameter is the receiver of a Lua colon method call (`recv:method(args…)`), evaluated once and passed as `self`.".into(),
        },
        AdapterWord {
            name: "method".into(),
            args: vec![],
            repeatable: false,
            doc: "Lua colon method call adapter (`recv:method(args…)`): evaluates parameter 0 once and passes it as `self`.".into(),
        },
        AdapterWord {
            name: "variadic".into(),
            args: vec![],
            repeatable: false,
            doc: "Last parameter is `List a`, unpacked as trailing Lua call arguments while preserving leading `optional` `nil` holes.".into(),
        },
        AdapterWord {
            name: "returns".into(),
            args: vec![AdapterArg {
                name: "convention".into(),
                kind: AdapterArgKind::Keyword(vec![
                    "multi".into(),
                    "nil_err".into(),
                    "ok_err".into(),
                ]),
            }],
            repeatable: false,
            doc: "Multi-return FFI result convention: `multi` (fixed tuple via `select('#', ...)`), `nil_err` (`(val…, err)` like `love.filesystem.read`), or `ok_err` (`(ok, val_or_err)` like `pcall`).".into(),
        },
        AdapterWord {
            name: "yields".into(),
            args: vec![],
            repeatable: false,
            doc: "Host call yields the running Lua/Luau/LuaJIT coroutine directly (`task.wait`, `ngx.sleep`); requires `{Async}` and a suspension-capable host profile.".into(),
        },
    ];
    words.extend(observation_adapters());
    words
}

fn observation_adapters() -> Vec<AdapterWord> {
    vec![
        AdapterWord {
            name: "lookup".into(),
            args: vec![AdapterArg {
                name: "mode".into(),
                kind: AdapterArgKind::Keyword(vec![
                    "dynamic".into(),
                    "snapshot".into(),
                    "stable".into(),
                ]),
            }],
            repeatable: false,
            doc: "Host global lookup contract: `dynamic` (default; always look up at each call site), `snapshot` (capture chunk-local alias at load), or `stable` (immutable after load; release lowering may capture a chunk-local alias).".into(),
        },
        AdapterWord {
            name: "metamethod".into(),
            args: vec![AdapterArg {
                name: "mode".into(),
                kind: AdapterArgKind::Keyword(vec!["observable".into(), "raw".into()]),
            }],
            repeatable: false,
            doc: "Metamethod observation contract: `observable` (default; `__index`/`__eq` side effects are preserved) or `raw` (no observable metamethods).".into(),
        },
        AdapterWord {
            name: "reentrancy".into(),
            args: vec![AdapterArg {
                name: "mode".into(),
                kind: AdapterArgKind::Keyword(vec!["reentrant".into(), "non_reentrant".into()]),
            }],
            repeatable: false,
            doc: "Callback reentrancy contract: `reentrant` (default; host callbacks may re-enter Flick) or `non_reentrant`.".into(),
        },
        AdapterWord {
            name: "caller".into(),
            args: vec![AdapterArg {
                name: "context".into(),
                kind: AdapterArgKind::Keyword(vec![
                    "sensitive".into(),
                    "intrinsic".into(),
                    "restricted_snippet".into(),
                ]),
            }],
            repeatable: false,
            doc: "Caller/security context contract: `sensitive` (preserve calling frame and error/taint barriers), `intrinsic` (direct caller-site emission only; wrappers refused), or `restricted_snippet` (explicitly refused for ordinary Flick code).".into(),
        },
        AdapterWord {
            name: "combat".into(),
            args: vec![AdapterArg {
                name: "policy".into(),
                kind: AdapterArgKind::Keyword(vec![
                    "runtime_check".into(),
                    "protected".into(),
                    "static_capability".into(),
                ]),
            }],
            repeatable: false,
            doc: "WoW combat lockdown/taint contract: `runtime_check`, `protected`, or `static_capability` (explicitly refused; static capabilities never bypass runtime combat/taint checks).".into(),
        },
        AdapterWord {
            name: "secret_result".into(),
            args: vec![],
            repeatable: false,
            doc: "Binding returns an opaque Blizzard Midnight combat-state secret value (`@lua \"secret\"`).".into(),
        },
        AdapterWord {
            name: "secret_sink".into(),
            args: vec![],
            repeatable: false,
            doc: "Binding is an approved host sink accepting opaque `@lua \"secret\"` values untouched.".into(),
        },
        AdapterWord {
            name: "secret_arg".into(),
            args: vec![AdapterArg {
                name: "index".into(),
                kind: AdapterArgKind::ParamIndex,
            }],
            repeatable: true,
            doc: "Parameter `index` (0-based) is an approved host sink for an opaque `@lua \"secret\"` value.".into(),
        },
        AdapterWord {
            name: "requires".into(),
            args: vec![AdapterArg {
                name: "observation".into(),
                kind: AdapterArgKind::Text,
            }],
            repeatable: true,
            doc: "Mandatory host observation requirement from imported metadata; unknown requirements fail closed.".into(),
        },
        AdapterWord {
            name: "provenance".into(),
            args: vec![AdapterArg {
                name: "profile_version".into(),
                kind: AdapterArgKind::Text,
            }],
            repeatable: false,
            doc: "Host profile and version provenance (`\"<profile>@<version> [sha256:...]\"`), checked against the active Lua profile.".into(),
        },
    ]
}
