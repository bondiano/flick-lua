# Contributing to `flick-lua`

`flick-lua` implements the `flick/lua` WebAssembly backend component (`flick:backend@0.1.0` + `flick:backend/session@0.1.0`), the `packages/love` (LÖVE 11.5) and `packages/wow` (World of Warcraft Retail & Classic Forever) host packages, conformance suites, and reproducible Lua performance benchmarks.

## Development Setup

Enter the pinned Nix development shell to get the exact Rust toolchain (`rust-toolchain.toml`), Node.js (`.tool-versions`), `just`, `cargo-machete`, `cargo-nextest`, PUC-Rio Lua 5.1.5 (`lua`, `luac`), LuaJIT 2.1 (`luajit`), and LÖVE 11.5 (`love`):

```sh
nix develop
```

All recipes below assume either `flick` is on `PATH` or `FLICK_BIN=/path/to/flick` and `FLICK_STD_PATH=/path/to/flick-lang/packages/std` are set.

## Quality Gates

Every pull request and push to `main` enforces the same quality discipline as `bondiano/flick-lang`:

| Gate | Command | What it enforces |
| - | - | - |
| Formatting & static lints | `just lint` | `rustfmt.toml` (`cargo fmt --all -- --check`), workspace + `--no-default-features` + `wasm32-unknown-unknown --features guest` `clippy -D warnings`, `cargo machete` (zero unused dependencies), `tools/style/no-iife.mjs` (no throwaway IIFE closures), and `tools/style/links.mjs` (all relative Markdown links and `#heading` anchors resolve). |
| Unit, feature & ignored-test accounting | `just test` | All Rust unit/integration/doc tests (`every_fact_carries_its_evidence`, `every_ignored_test_has_a_reason_and_is_run_by_test_e2e`), `--no-default-features` capability tests, and all Node `*.test.mjs` suites. |
| Reproducible component & WASM size budget | `just check-component` | Rebuilds `backends/lua` with canonical guest paths, verifies `backends/lua/package/{component.wasm,backend.json}` match byte-for-byte, and holds `component.wasm` to its ratcheted byte limit. |
| Budget ratchet | `just ratchet origin/main` | Verifies no benchmark limit in `tools/perf/lua/budgets.json` or WASM byte limit in `justfile` was loosened without a new `reason`. |
| Flick `.fl` formatting & host package checks | `just check-fl` | Runs `flick fmt --check` across every non-error `.fl` source in `packages/`, `examples/`, `tools/perf/lua/workloads/`, `backends/lua/fixtures/`, and `backends/lua/conformance/cases/`, and verifies `flick check` across `packages/ui`, `examples/love-arcade` (`packages/love`), and `examples/wow-status-addon` (`packages/wow` + `packages/ui`). |
| Host probes & API snapshots | `just lua-probes` | Runs behavioral and global API snapshot probes across Lua 5.1.5, LuaJIT 2.1 (JIT-on & `-joff`), LÖVE 11.5, and WoW profiles (including headless `bondiano/wow-ui-sim` execution after `just setup-wow-sim`). |
| End-to-end suites | `just lua-run`, `just lua-love`, `just lua-wow`, `just lua-conformance`, `just test-e2e`, `just kernel-lua` | Executes 288 backend fixture passes, LÖVE `.love` / dense-buffer / FFI / cache / batching acceptance, WoW `.toc`, MVU UI host, Lua 5.1 sandbox & headless `wow-ui-sim` (`run-tests` + `dump-tree`) checks, debug/release semantic conformance, CLI + live Lua 5.1/LuaJIT REPL sessions (`repl_live`), and JS-vs-Lua differential kernel/language parity. |
| Performance baseline | `just lua-bench` | Measures Flick `debug`, Flick `release`, and handwritten Lua across CPU latency, GC-stopped allocation traffic, retained heap delta, coroutine count, and `love.graphics.getStats(reused)` zero-churn invariants against `tools/perf/lua/budgets.json`. |
| Nix flake | `nix flake check --all-systems --no-build` | Evaluates `flake.nix` across `x86_64-linux`, `aarch64-linux`, and `aarch64-darwin` and pins `flake.lock`. |

Run the full local suite in one command:

```sh
just all
```

## Updating `component.wasm`

Whenever Rust code or embedded Lua kernel chunks under `backends/lua/` change, regenerate the committed component and example SHA-256 pins before committing:

```sh
just update-component
just check-component
```

## Releases

- **Backend component & host packages (`v<version>`, e.g. `v0.1.0`):** `.github/workflows/release.yml` checks that `backends/lua/Cargo.toml` matches `<version>`, runs `just check-component`, publishes `component.wasm` and `backend.json`, and updates the rolling `backends-index` `backends.json` asset; projects consume `packages/love` and `packages/wow` from the same git tag via `{ git = "https://github.com/bondiano/flick-lua", tag = "v<version>", subdir = "packages/<name>" }`.

## Commit Messages

Use Conventional Commits (`<type>[optional scope][!]: <summary>`) in the imperative without a trailing period, for example `feat(love): add packed FFI SoA buffer` or `ci: port budget ratchet and ignored-test gates`.
