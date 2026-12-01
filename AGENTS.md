# Working on `flick-lua`

`flick-lua` develops the Flick WebAssembly backend component (`flick/lua`,
`backends/lua`) and reviewed Lua host packages (`packages/love`, `packages/wow`)
in a dedicated open repository decoupled from core `flick-lang` releases.
See [CONTRIBUTING.md](CONTRIBUTING.md) for setup, quality gates, and release workflows.

## Repository map

| Area | Location |
| - | - |
| Lua WASM backend (`flick-backend-lua`) | `backends/lua/src/` |
| Lua runtime kernel chunks (`22` `.lua` files) | `backends/lua/kernel/` |
| Pinned host profiles & global snapshots | `backends/lua/profiles/` |
| Host behavioral probes | `backends/lua/probes/` |
| Backend fixtures & LÖVE/kernel runners | `backends/lua/fixtures/` |
| Semantic conformance suite | `backends/lua/conformance/` |
| Committed WASM component & pin | `backends/lua/package/{component.wasm,backend.json}` |
| LÖVE 11.5 host package (`Love.*`) | `packages/love/` |
| Portable MVU UI package (`Mvu.*`) | `packages/ui/` |
| World of Warcraft host package (`Wow.*`) | `packages/wow/` |
| Headless `bondiano/wow-ui-sim` builder & runner | `tools/wow-sim/` |
| Playable LÖVE & WoW examples | `examples/love-arcade/`, `examples/wow-status-addon/` |
| CLI & live REPL integration tests | `tests/` |
| Performance harness & ratcheted budgets | `tools/perf/lua/` |
| Reproducible WASM component builder | `tools/backend-package/`, `tools/component-build/` |
| Host profile & custom-host docs | `docs/` |

## Core contracts

- Rebuild and commit `backends/lua/package/{component.wasm,backend.json}` via `just update-component` whenever `backends/lua` Rust or Lua kernel sources change; `just check-component` enforces byte-for-byte reproducibility.
- Every kernel `.lua` file under `backends/lua/kernel/` (except `runner.lua`) must only read globals present in every profile snapshot under `backends/lua/profiles/api/*.txt` (`just lua-probes` and `just kernel-lua` verify this via `luac -l`).
- `packages/love` and `packages/wow` use `flick.lua-ffi` (`^0.1.0`): never pass user-defined Flick ADTs across `foreign` or `@export` boundaries; wrap host userdata in uninhabited nominal types (`type Image`, `type Frame`) and keep `Shared` / `Owned` / `ResourceCache` wrappers in Flick.
- Use Conventional Commits (`feat:`, `fix:`, `docs:`, `perf:`, `test:`, `chore:`).

## Validation commands

Enter `nix develop` (which pins `rustc`, `node`, `just`, Lua 5.1.5, `luac`, LuaJIT 2.1, and LÖVE 11.5):

- `just lint`: `rustfmt.toml`, workspace + `--no-default-features` + `wasm32` guest `clippy -D warnings`, `cargo machete`, `tools/style/no-iife.mjs`, and `tools/style/links.mjs`.
- `just ratchet origin/main`: holds `tools/perf/lua/budgets.json` and the `component.wasm` byte budget in `justfile` against unreasoned loosening.
- `just check`: `lint`, `test` (including `every_fact_carries_its_evidence` and `ignored_tests`), `check-component`, and `lua-probes`.
- `just all /path/to/flick`: runs `check`, `check-fl` (`flick fmt --check` + `flick check` on `examples/love-arcade` and `examples/wow-status-addon`), `lua-run`, `lua-love` (including `#841` AoS/SoA/FFI benchmarks), `lua-wow`, `lua-conformance`, `test-e2e` (under `cargo-nextest` with JUnit output, including live Lua 5.1 & LuaJIT REPL sessions), and `kernel-lua`.
