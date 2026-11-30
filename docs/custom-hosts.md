# Targeting Custom Lua Hosts (OpenResty/Nginx, Roblox/Luau, Embedded Engines)

Because Lua is almost always embedded inside a domain-specific host runtime —
such as **World of Warcraft**, **LÖVE 2D**, **OpenResty / Nginx (`ngx_lua`)**,
**Roblox (Luau)**, **Defold**, **Solar2D**, **Redis**, or a custom C/C++ game
server — `flick-lua` separates generic Lua 5.1 / LuaJIT code generation from
host-specific packages and profiles.

## 1. Using `flick/lua` with an Existing Dialect (`lua51` or `luajit`)

Any embedded Lua 5.1 or LuaJIT 2.1 host can run chunks emitted by `flick/lua`
today by selecting `[build] environment = "lua/love"` (generic standard Lua 5.1 /
LuaJIT global set without WoW sandbox restrictions) and declaring a typed Flick
host wrapper module using ABI `flick.lua-ffi` (`^0.1.0`).

### Example: OpenResty / Nginx (`ngx_lua` on LuaJIT 2.1)

`flick.toml`:

```toml
schema-version = 1

[project]
kind = "lib"

[build]
environment = "lua/love"

[build.backend]
id = "flick/lua"
version = "0.1.0"
sha256 = "<sha256-from-backend.json>"
component = "backends/lua-component.wasm"

[target.lua]
dialect = "luajit"
```

`src/Ngx/Http.fl`:

```flick
@when "lua"
module Ngx.Http exposing (
  get_method,
  get_header,
  set_status,
  say,
)

foreign module inline """
local function _ngx_header(name)
  local v = ngx.req.get_headers()[name]
  if type(v) == "table" then return v[1] end
  return v
end

local function _ngx_set_status(code)
  ngx.status = code
end
"""

/// Current HTTP request method (`"GET"`, `"POST"`, ...).
get_method : Unit ->{} String
foreign get_method from global "ngx.req.get_method"
  arity 0

/// Optional request header lookup (`nil` maps cleanly to `None`).
get_header : String ->{} Option String
foreign get_header from inline "_ngx_header"
  arity 1
  nullable

/// Sets `ngx.status`.
set_status : Int ->{} Unit
foreign set_status from inline "_ngx_set_status"
  arity 1

/// Writes a response line to the OpenResty output buffer.
say : String ->{} Unit
foreign say from global "ngx.say"
  arity 1
```

`src/Handler.fl`:

```flick
@when "lua"
module Handler exposing (handle_request)

import Ngx.Http as Http

@export "handle_request"
handle_request : Unit ->{} Unit
let handle_request () =
  match Http.get_header "x-api-key" with
  | None ->
    Http.set_status 401
    Http.say "{\"error\":\"missing x-api-key\"}"
  | Some _ ->
    Http.set_status 200
    Http.say ("{\"method\":\"" ++ Http.get_method () ++ "\"}")
```

Load the emitted chunks in `nginx.conf` (`init_by_lua_block` / `content_by_lua_block`)
in the exact order listed in `dist/chunks.txt`, passing a shared module namespace
table `ns` (`loadfile(chunk)(nil, ns)`), and invoke `ns.exports.handle_request()`.

---

## 2. Publishing a Reusable `[host]` Package

Look at [`packages/love/`](../packages/love/flick.toml) and
[`packages/wow/`](../packages/wow/flick.toml) as reference templates:

```toml
schema-version = 1

[package]
name = "openresty"
version = "0.1.0"
flick = ">=0.2, <0.3"
when = "lua && luajit"

[package.abi]
"flick.lua-ffi" = "^0.1.0"

[project]
kind = "lib"

[host]
name = "openresty"
backend = "flick/lua"
tags = ["openresty"]
```

Key `flick.lua-ffi` rules enforced at compile time by `flick-backend-lua`:

- **Explicit nullability / error conventions**: use `nullable` for `T | nil -> Option T`, `returns multi` for multi-return tuples, `returns nil_err` for `(val, err)` pairs, or `returns ok_err` for `(bool, err)` pairs.
- **No raw Flick ADTs across FFI**: user-defined Flick ADTs do not have a public Lua ABI; keep ADTs in Flick and pass primitives, strings, records, or uninhabited opaque host handle types (`type Request`, `type Instance`) across `foreign` and `@export` boundaries.
- **Region-scoped borrows**: callback-only handles that become invalid after a host callback returns (such as LÖVE Box2D `Contact (s : Region)` or request-scoped buffers) use a universal region type parameter `(forall (s : Region). Handle s ->{} Unit)` so escaping into `Ref`s or closures is rejected at compile time.

---

## 3. Adding a First-Class Host Profile to `backends/lua/profiles/`

When a host has restricted globals (such as Roblox Luau, Redis `eval`, or a
custom game sandbox):

1. Add `backends/lua/profiles/<host>.toml` declaring the runtime dialect (`lua51` or `luajit`), numeric/UTF-8 contracts, and capability flags.
2. Add `backends/lua/profiles/api/<host>.txt` listing allowed host globals so `luac -l` snapshot verification (`just lua-probes` and `just kernel-lua`) proves no kernel chunk reads a forbidden global.
3. Register the environment (`lua/<host>`) in `backends/lua/src/descriptor.rs` and run `just update-component && just check`.
