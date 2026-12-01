# `flick.lua-ffi@0.1.0` Value ABI, Host Observations, and `lua:ffi` Importer Reference

[Русская версия](ru/lua-ffi.md) · See also: [`docs/custom-hosts.md`](custom-hosts.md) · [`docs/backends/lua-profiles.md`](backends/lua-profiles.md)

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

## Foreign Adapter Words

| Adapter | Effect on Lua Lowering and Static Checks |
| - | - |
| `method` / `this` | Passes argument `0` as the Lua colon receiver (`recv:method(a1, …)`). Requires `arity >= 1` and a bare method identifier in `from global "<method>"`. |
| `optional i` | Passes Flick `None` as Lua `nil` at 0-based parameter index `i`, preserving positional `nil` holes across trailing arguments. |
| `nullable` | Maps a Lua `nil` return value to `None` and any non-`nil` value (including `false`) to `Some v` on `Option a` results. |
| `variadic` | Spreads the final `List a` argument as trailing Lua varargs via `unpack` (`K.call_var` / `K.method_var`). |
| `returns multi` | Captures multiple Lua return values `(r1, r2, …)` into a fixed Flick tuple via `select('#', ...)`, preserving interior and trailing `nil` slots. |
| `returns nil_err` | Maps Lua `(val…, err)` conventions (`val == nil` means `Err err`, otherwise `Ok val`) into `Result e a`. |
| `returns ok_err` | Maps Lua `(ok, val_or_err)` conventions (`ok == true` means `Ok val`, `ok == false` means `Err err`) into `Result e a`. |
| `yields` | Marks an `{Async}` foreign binding whose host implementation may suspend/yield the running Lua coroutine (`ngx.sleep`, `task.wait`); refused on non-suspending profiles such as `lua/wow-*` (`FLICK-P012`). |
| `retention call \| owner \| forever` | Declares callback lifetime: invoked only before return (`call`), retained on an owner/connection handle (`owner`), or retained for process lifetime (`forever`). |

## Host-observable lowering, WoW security contexts, and secret values

By default, `flick/lua` treats every foreign global lookup as dynamic (`lookup dynamic`), every host table or userdata access/equality as metatable-observable (`metamethod observable`), and every callback as reentrant (`reentrancy reentrant`). Both Debug and Release lowering preserve call-site global lookups (so monkey-patching or hooking host APIs between calls is observed) and exact `__index`/`__eq` counts. Chunk-level local alias capture is emitted only for explicitly annotated `lookup snapshot` bindings (Debug and Release) or `lookup stable` bindings (Release only), and is refused on methods, caller-sensitive bindings, combat-guarded bindings, or explicit `metamethod observable` bindings.

- **Caller-sensitive & error/taint barriers:** `caller sensitive` keeps exact calling context and lowers `catch` directly to `pcall(callee, args…)` without extra wrapper closures or cross-barrier inlining. `caller intrinsic` emits only saturated direct call sites (refusing wrappers, `variadic`, `catch`, and first-class uses). `caller restricted_snippet` and `@lua "restricted_snippet"` are explicitly refused with `FLICK-P012`: ordinary Flick code is never emitted as a WoW restricted secure snippet.
- **Combat policy:** `combat runtime_check` and `combat protected` block hoisting and cross-boundary inlining. `combat static_capability` and `@lua "combat_capability"` are explicitly refused with `FLICK-P012`: static capabilities can go stale and never bypass runtime combat/taint checks.
- **Combat-state secret values (`@lua "secret"`):** Declare an opaque nominal type with `@lua "secret"` alongside `secret_result`, `secret_sink`, and `secret_arg i` on bindings. Secret values flow untouched to approved sinks without Lua lowering inserting comparison, arithmetic, hashing, formatting, or serialization. Any illegal generic observation (`==`, `!=`, `===`, `!==`, `<`, arithmetic, `show`, `hash`, `HashMap` key / `HashSet`, `Codec`/`Json`/`Fln`, derived or manual `Eq`/`Ord`/`Hash`/`Show` instances, polymorphic equality, or unapproved foreign sinks) fails with `FLICK-P012` at the exact source span.
- **Provenance and fail-closed metadata:** `provenance "<profile>@<version> [sha256:…]"` (and profile-pinned `reviewed`) is verified against the active Lua profile and version; stale/mismatched provenance and unknown `requires "<observation>"` entries fail closed with `FLICK-P012`.

---

## Importing Static Lua and Luau API Definitions (`lua:ffi import`)

`flick/lua` contributes two synchronous static commands on the backend component:

```bash
flick lua:ffi import <source> --out <dir> [options]
flick lua:ffi check [paths...] [--source <file>...] [--policy <policy.toml>]
```

### Static Non-Execution Guarantee

`lua:ffi import` and `lua:ffi check` parse API definitions strictly as static data inside the sandboxed WebAssembly backend component. Neither command ever runs `lua`, `luajit`, `luau`, `loadstring`, `dofile`, or `require` on input definitions. Any input containing executable statements, non-empty function bodies, loops, assignments outside empty `local M = {}` module stubs, runtime `require(...)` calls, shebang scripts, or embedded `"script"`/`"eval"` fields is rejected immediately with `FLICK-F008`.

### Supported Input Formats

| Format (`--kind`) | Extensions / Detection | Static Surface Read |
| - | - | - |
| `luau` | `.d.luau`, `.luau` | `type` / `export type` aliases, `declare function`, `declare <ns>: { … }`, `declare class … end` (colon/self methods, static functions, `RBXScriptSignal<…>` events), generics `<T>`, `-- @yields`, `-- @pure`, `-- @retention`, `-- @returns`, `-- @security` |
| `luals` | `.d.lua`, `.lua` | `---@meta`, `---@version`, `---@class`, `---@alias` (including `---\|` string literal unions), `---@generic`, `---@param`, `---@return`, `---@overload`, `---@async`, `---@returns`, `---@retention`, plus empty `function M.f(...) end` / `function M:m(...) end` / `local M = {}` / `return M` header stubs (`OpenResty` `ngx.*`, `resty.redis`, standard Lua libraries) |
| `roblox-dump` | `.json` (`Classes` + `Version`) | `Classes` (`Function`, `Event`, `Callback`, `Security`, `Tags` such as `Yields` / `CanYield` / `CustomLuaState`) and `Enums` |
| `love` | `.json` or `.toml` | Reviewed LÖVE manifests pinned by `flavor` (`love-11.5`), `version`, `build`, and `input_revision`, including `region_scoped` handles (`Contact (s : Region)`), `return_convention` (`single`, `nullable`, `multi`, `nil_err`, `ok_err`), and mandatory callback `retention` |
| `wow-snapshot` | `api-snapshot.json` (`profiles`) | Pinned World of Warcraft snapshots (`--flavor wow-retail` or `--flavor wow-forever`) requiring `version`, `build`, `input_revision`/`source_mirror`, `security`, `may_return_secret`, `protected_in_combat`, callback `retention`, and `restricted_snippet_policy` |

### Type, Method, Return, Event, and Effect Mapping

| Host Construct | Generated Flick Binding |
| - | - |
| Class / userdata (`declare class Instance`, `---@class RedisClient`) | Uninhabited nominal handle `type Instance` (`@lua "secret"` when secret; `type Contact (s : Region)` when `region_scoped = true`) |
| Colon method (`Class:method(a, b)`) | `Class -> A -> B ->{} R` with `from global "method"` and `method` |
| Nullable parameter (`x?: T` / `T \| nil`) | `Option T` parameter with `optional i` |
| Nullable single return (`T?` / `T \| nil`) | `Option T` return with `nullable` |
| Multiple returns `(A, B, C?)` | `(A, B, Option C)` with `returns multi` (capturing exact arity and trailing `nil` via `select('#', ...)`) |
| Correlated `(val…, err)` / `(ok, val_or_err)` | `Result Err Ok` with `returns nil_err` or `returns ok_err` |
| Event (`RBXScriptSignal<(A)>`, Roblox `Event`, `kind = "event"`) | Scoped listener `Recv -> (A ->{} Unit) ->{Scope s} EventConnection` registering `Scope.defer` disconnect cleanup and `retention owner` |
| Yielding function (`@async`, `@yields`, Roblox `Yields`, `may_yield`) | `->{Async} R` with `yields` |
| Restricted security / snippet API (`PluginSecurity`, `RobloxScriptSecurity`, `restricted_snippet`) | `foreign blocked <name> "unsupported: …"` recorded as `blocked` in `ffi-lock.json` |

### Generating Standalone `[host]` Packages (`--host-package`)

Passing `--host-package <host>` generates a complete host library package under `--out`:

```bash
flick lua:ffi import defs/roblox.d.luau --out hosts/roblox --host-package roblox
flick lua:ffi import defs/openresty.d.lua --out hosts/openresty --host-package openresty
```

Generated layout:

- `flick.toml` — `[package]` (`when = "lua && roblox"` or `"lua && luajit && openresty"`), `[package.abi]` (`"flick.lua-ffi" = "^0.1.0"`), and `[host]` (`name`, `backend = "flick/lua"`, dialect `requires = "lua51"` or `"luajit"`, and capability `tags`).
- `src/Host/<Pkg>/Generated.fl` — `@when`-guarded Flick FFI module with provenance comments and SHA-256 symbol fingerprints.
- `ffi-lock.json` — deterministic lockfile pinning `source_sha256`, `policy_sha256`, `provenance`, `flavor`, `version`, `build`, `input_revision`, and per-symbol status (`verified`, `imported`, or `blocked`) with `sha256:…` fingerprints.

### Policy Overrides (`policy.toml`)

Place `policy.toml` in the output directory (or pass `--policy path/to/policy.toml`) to supply host observations or refine unannotated definitions without editing `Generated.fl`:

```toml
strict = false
reviewed = false
require_observations = false

[enums.HttpMethod]
"GET" = "Get"
"POST" = "Post"

[exports."RedisClient:get"]
returns = "nil_err"
mode = "async"

[exports."ngx.timer.at"]
retention = "owner"
```

---

## Verifying Generated and Reviewed Bindings (`lua:ffi check`)

`flick lua:ffi check` validates FFI bindings against their static source definitions without modifying any file on disk:

```bash
flick lua:ffi check
flick lua:ffi check hosts/roblox hosts/openresty
flick lua:ffi check src/Wow --source packages/wow/api-snapshot.json
```

`lua:ffi check` reports:

- **`FLICK-F006` (Generated drift):** `Generated.fl` or `ffi-lock.json` differs from what `lua:ffi import` produces for the current source definition and `policy.toml`.
- **`FLICK-F007` (Reviewed binding drift or missing required metadata):** a hand-written `foreign` declaration carrying `reviewed "<provenance> sha256:…"` targets a symbol that was removed, changed its signature or version pin, or omits required `method`, `retention`, `nullable`, `returns`, `yields`, `combat`, `caller`, or `secret_*` metadata.
- **`FLICK-F008` (Source / policy error):** missing source file, unknown symbol in `policy.toml`, missing mandatory LÖVE/WoW observation fields, or an input requiring Lua/Luau code execution.
