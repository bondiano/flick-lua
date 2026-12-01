# flick-lua

WebAssembly backend component (`flick/lua`) and reviewed host packages for compiling [Flick](https://github.com/bondiano/flick-lang) to **Lua 5.1**, **LuaJIT 2.1**, **LÖVE 11.5**, **World of Warcraft** (Retail / Classic / 3.3.5a), and custom embedded Lua hosts (OpenResty/Nginx, Luau/Roblox, game engines).

## Why a Dedicated Repository?

Lua targets are tightly coupled to specific host runtimes, sandboxes, C/FFI APIs, and packaging formats (`.love` archives, WoW `.toc` bundles + `SavedVariables` + `@lua "secret"` taint rules, Nginx `ngx.*` phases, Luau sandboxes). Keeping `flick/lua` and its host packages in `bondiano/flick-lua` lets host profiles, bindings, and performance harnesses evolve independently at the pace of those ecosystems using Flick's standard WebAssembly backend component contract (`flick:backend/backend@0.1.0` + `flick:backend/session@0.1.0`).

---

## Quick Start

### 1. Pin the `flick/lua` Backend Component

Download `component.wasm` and `backend.json` from the [latest GitHub Release](https://github.com/bondiano/flick-lua/releases/latest) into your project (for example `backends/lua-component.wasm`) and pin `[build.backend]` in `flick.toml`:

```bash
mkdir -p backends
curl -fsSL https://github.com/bondiano/flick-lua/releases/download/v0.1.0/component.wasm \
  -o backends/lua-component.wasm
curl -fsSL https://github.com/bondiano/flick-lua/releases/download/v0.1.0/backend.json
```

```toml
schema-version = 1

[project]
kind = "app"
entry = "App"

[tools]
"flick/lua" = ["luajit", "lua"]

[build]
environment = "lua/love"

[build.backend]
id = "flick/lua"
version = "0.1.0"
sha256 = "4cda4dcd899d14c2c820e13fc17862fbac281598e13f74861cc3b62313f57ac0"
component = "backends/lua-component.wasm"

[target.lua]
dialect = "luajit" # or "lua51"
```

> **Local checkout shortcut:** When hacking on `flick-lua` locally, you can point `FLICK_BACKENDS_PATH=/path/to/flick-lua/backends` so `flick build --target lua`, `flick test --target lua`, and `flick repl --target lua` discover `backends/lua/package/component.wasm` automatically.

---

### 2. LÖVE 11.5 Game (`packages/love`)

Add `love` from `bondiano/flick-lua` via `git` + `subdir`:

```toml
[dependencies]
love = { git = "https://github.com/bondiano/flick-lua", tag = "v0.1.0", subdir = "packages/love" }

[build]
environment = "lua/love"

[target.lua]
format = "love"
archive = "my-game.love"
identity = "my_flick_game"
title = "My Flick Game"
width = "800"
height = "600"
assets = ["assets"]
```

Included `Love.*` modules:

- `Love.App`, `Love.Graphics`, `Love.Image`, `Love.Input`, `Love.Audio`, `Love.Filesystem`, `Love.Timer`, `Love.Window`, `Love.Event`, `Love.Physics` (with region-scoped `Contact (s : Region)` non-escape), `Love.SourceMap`.
- `Love.Resource` & `Love.Cache`: `Owned`, `Shared` reference counting, LIFO scene `Pool`, alias-safe `ResourceCache`, and opt-in `FrameGuard` diagnostics against per-frame `newImage`/`newFont`/`newQuad`/`newCanvas` churn.
- `Love.Buffer` & `Love.FfiBuffer`: mutable dense 1-based Lua AoS (`DenseBuffer a`) and zero-per-entity-allocation SoA (`Soa2D`) buffers, plus opt-in `@when "lua && love && ffi"` `PackedSoa2D` over `love.data.newByteData` + `:getFFIPointer()`.
- `Love.Batch`: `QuadAtlas`, persistent `SpriteBatchBuffer` and `MeshBuffer` with explicit dirty invalidation, default order-preserving `execute_ordered_pass`, and explicit opt-in `execute_opt_in_reordered_pass`.

See [`examples/love-arcade/`](examples/love-arcade/) for a complete playable example.

---

### 3. World of Warcraft Addon (`packages/wow` & `packages/ui`)

```toml
[dependencies]
wow = { git = "https://github.com/bondiano/flick-lua", tag = "v0.1.0", subdir = "packages/wow" }
portable-ui = { git = "https://github.com/bondiano/flick-lua", tag = "v0.1.0", subdir = "packages/ui" }

[build]
environment = "lua/wow-retail" # or "lua/wow-forever" (Classic / 1.60.1)

[target.lua]
addon-name = "MyAddon"
addon-title = "My Flick Addon"
addon-version = "0.1.0"
saved-variables = ["MyAddonDB"]
```

`flick build` emits a ready-to-load `dist/MyAddon/` folder with a generated `MyAddon.toc`, ordered module chunks, `SavedVariables` schema codecs (`Wow.SavedVars`), portable MVU UI rendering onto pooled WoW `Frame` / `FontString` / `Button` / `EditBox` / `ScrollFrame` / `Texture` widgets with per-frame coalesced layout commits (`Wow.Ui`, `Wow.UiHost`, `Wow.Widgets`; [русский справочник](docs/ru/wow-ui.md)), capability-guarded profiling (`Wow.Profiler`), combat/secure lockdown tracking, and compile-time Blizzard Midnight `@lua "secret"` taint enforcement. Verified against both PUC-Rio Lua 5.1.5 and headless [`bondiano/wow-ui-sim`](https://github.com/bondiano/wow-ui-sim) (`just setup-wow-sim` + `just lua-wow`). See [`examples/wow-status-addon/`](examples/wow-status-addon/).

---

### 4. Interactive REPL (`flick repl`)

 Inside a project pinning `flick/lua` (or with `FLICK_BACKENDS_PATH=/path/to/flick-lua/backends`):

```bash
flick repl --target lua          # live Lua 5.1 / LuaJIT REPL session
```

Inside `flick repl` (and from the CLI):

- `flick inspect` — inspect generated Lua chunks for the project (`--profile release` for optimized output).
- `:backend lua` — switch the live session to Lua while replaying session bindings.
- `:compare --backends vm,lua <expr>` — evaluate `<expr>` across VM and Lua side-by-side.

---

### 5. Custom Embedded Hosts (OpenResty/Nginx, Roblox/Luau, Game Engines)

See **[`docs/custom-hosts.md`](docs/custom-hosts.md)**, **[`docs/lua-ffi.md`](docs/lua-ffi.md)** ([русский](docs/ru/lua-ffi.md)), and **[`docs/backends/lua-profiles.md`](docs/backends/lua-profiles.md)** for the `flick.lua-ffi@0.1.0` value ABI, host observations, `lua:ffi import` / `lua:ffi check`, `@export` entrypoints, and custom sandbox global snapshots.

---

## Development

See **[`CONTRIBUTING.md`](CONTRIBUTING.md)** for full quality-gate and release details:

```bash
nix develop                      # pinned rustc, node 24, just, Lua 5.1.5, LuaJIT 2.1, LÖVE 11.5
just check                       # fmt, clippy, unit tests, component reproducibility, host probes
just all /path/to/flick          # full fixtures, LÖVE 11.5, WoW, conformance, REPL, and kernel suites
just lua-bench /path/to/flick    # reproducible CPU + GC allocation + heap benchmarks
```

## License

[MIT](LICENSE)
