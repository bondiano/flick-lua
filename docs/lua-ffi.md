# `flick.lua-ffi@0.1.0` Value ABI & Host Observation Reference

Published by the `flick/lua` backend component (`flick.lua-ffi@0.1.0`):

**ABI:** `flick.lua-ffi@0.1.0` · **Opaque fallback:** `any` · **Host `catch` type:** `any` (lang item `string`)

| Key | Flick | Host | Conversion | Direction | Notes |
| - | - | - | - | - | - |
| `unit` | `Unit` | `nil / discarded` | `none` | `both` | No Lua parameter with `arity 0`; a foreign `Unit` result discards host return values and yields Flick `()` (held as `true`, never `nil`) |
| `bool` | `Bool` | `boolean` | `none` | `both` | Lua `boolean` (`true` or `false`); never truthiness-coerced across FFI |
| `int` | `Int` | `number` | `none` | `both` | Lua IEEE 754 binary64 `number` wrapped to signed 32-bit integer (`Int32`) on ingress |
| `int8`, `int16`, `uint8`, `uint16`, `uint32` | `Int8`…`UInt32` | `number` | `none` | `both` | Lua `number` masked/sign-extended to exact width on ingress |
| `float` | `Float` | `number` | `none` | `both` | Lua IEEE 754 binary64 `number` |
| `float32` | `Float32` | `number` | `none` | `both` | Lua `number` rounded to IEEE 754 binary32 on ingress |
| `string` | `String` | `string` | `copy` | `both` | Lua byte `string`; host UTF-8 is normalized to WTF-8 (`U+FFFD` for ill-formed bytes) on ingress |
| `bytes` | `Bytes` | `string` | `none` | `both` | Immutable Lua raw byte `string` preserving embedded NUL bytes |
| `never` | `Never` | `never` | `none` | `both` | Uninhabited bottom type |
| `option` | `Option a` | `nil \| T` (boundary) or nil-safe tagged table | `copy` | `both` | Nil-safe tagged variant internally (`None`, `Some None`, `Some false`, `Some ()` never collide); `nullable` maps host `nil` to `None` while preserving `false`, and `optional i` passes `None` as `nil` |
| `result` | `Result e a` | `(V…, E)` or `(boolean, V \| E)` or tagged table | `copy` | `both` | Nil-safe tagged variant internally; `returns nil_err` maps `(val…, err)` (e.g. `love.filesystem.read`) and `returns ok_err` maps `(ok, val_or_err)` into `Result e a` |
| `tuple` | `(a, b, …)` | multiple return values `(r1, r2, …)` or dense table | `copy` | `both` | Multi-return capture via `select('#', ...)` preserving arity, trailing `nil`, and `false` without table holes; dense 1-based table copy when passed or nested |
| `list` | `List a` | `{ T, … }` | `copy` | `both` | Freshly copied 1-based Lua sequence table; host mutations never alias Flick `List`; `variadic` spreads elements as trailing Lua arguments |
| `func_ref` | `FuncRef (a -> b)` | `function(a, …) -> b` | `none` | `both` | Capture-free Flick function adapted to host arity with identity preserved across repeated crossings |
| `function` | `a -> b` | `function(a, …) -> b` | `none` | `both` | Pure Flick closure or partial application adapted to host arity, preserving staged evaluation, captures, and weak-cached callback identity |

Opaque nominal types (`type Handle`) cross by identity, preserving foreign Lua tables, userdata aliases, and metatables. Structural records, user-defined ADTs, `BigInt`, `Int64`, `UInt64`, `JsValue`, and `Unknown` are refused at ordinary foreign boundaries (`FLICK-F013` / `P012`); use explicit codecs or opaque handles rather than exposing private constructor tags as a persistence format. `@export "name"` functions are exposed on `ns.exports.<name>` via `_flick/exports.lua`.

## Host-observable lowering, WoW security contexts, and secret values

By default, `flick/lua` treats every foreign global lookup as dynamic (`lookup dynamic`), every host table or userdata access/equality as metatable-observable (`metamethod observable`), and every callback as reentrant (`reentrancy reentrant`). Both Debug and Release lowering preserve call-site global lookups (so monkey-patching or hooking host APIs between calls is observed) and exact `__index`/`__eq` counts. Chunk-level local alias capture is emitted only for explicitly annotated `lookup snapshot` bindings (Debug and Release) or `lookup stable` bindings (Release only), and is refused on methods, caller-sensitive bindings, combat-guarded bindings, or explicit `metamethod observable` bindings.

- **Caller-sensitive & error/taint barriers:** `caller sensitive` keeps exact calling context and lowers `catch` directly to `pcall(callee, args…)` without extra wrapper closures or cross-barrier inlining. `caller intrinsic` emits only saturated direct call sites (refusing wrappers, `variadic`, `catch`, and first-class uses). `caller restricted_snippet` and `@lua "restricted_snippet"` are explicitly refused with `FLICK-P012`: ordinary Flick code is never emitted as a WoW restricted secure snippet.
- **Combat policy:** `combat runtime_check` and `combat protected` block hoisting and cross-boundary inlining. `combat static_capability` and `@lua "combat_capability"` are explicitly refused with `FLICK-P012`: static capabilities can go stale and never bypass runtime combat/taint checks.
- **Combat-state secret values (`@lua "secret"`):** Declare an opaque nominal type with `@lua "secret"` alongside `secret_result`, `secret_sink`, and `secret_arg i` on bindings. Secret values flow untouched to approved sinks without Lua lowering inserting comparison, arithmetic, hashing, formatting, or serialization. Any illegal generic observation (`==`, `!=`, `===`, `!==`, `<`, arithmetic, `show`, `hash`, `HashMap` key / `HashSet`, `Codec`/`Json`/`Fln`, derived or manual `Eq`/`Ord`/`Hash`/`Show` instances, polymorphic equality, or unapproved foreign sinks) fails with `FLICK-P012` at the exact source span.
- **Provenance and fail-closed metadata:** `provenance "<profile>@<version> [sha256:…]"` (and profile-pinned `reviewed`) is verified against the active Lua profile and version; stale/mismatched provenance and unknown `requires "<observation>"` entries fail closed with `FLICK-P012`.
