set positional-arguments

flick := env_var_or_default("FLICK_BIN", "flick")

default: check

# Static, unit, feature, component-reproducibility, size-budget, and host-probe checks.
check: lint test check-component lua-probes

# Static checks CI runs: formatting, workspace + minimal-feature + wasm32 guest clippy,
# unused dependencies (`cargo-machete`), no-IIFE style check, and Markdown link/anchor verification.
lint:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    just feature-check
    cargo clippy -p flick-backend-lua --features guest --target wasm32-unknown-unknown -- -D warnings
    cargo machete
    node tools/style/no-iife.mjs
    node tools/style/links.mjs

# Format all Rust crates according to `rustfmt.toml`.
fmt:
    cargo fmt --all

# Check minimal feature sets independently without workspace feature unification.
feature-check:
    cargo clippy -p flick-backend-lua --no-default-features --all-targets -- -D warnings
    cargo clippy -p flick-component-build --no-default-features --all-targets -- -D warnings

# Exercise minimal feature sets independently.
feature-test:
    cargo test -p flick-backend-lua --no-default-features

# Run workspace Rust unit/integration tests and all Node.js unit suites.
unit:
    cargo test --workspace
    node --test tools/backend-package/*.test.mjs tools/style/*.test.mjs tools/perf/*.test.mjs tools/perf/lua/*.test.mjs tools/wow-sim/*.test.mjs backends/lua/conformance/lib.test.mjs

# Run workspace unit suites and minimal-feature tests.
test: unit feature-test

# Budgets go down: verify no Lua benchmark or WASM component budget was loosened without a new `reason`.
ratchet base="origin/main":
    node --test tools/perf/*.test.mjs tools/perf/lua/*.test.mjs
    node tools/perf/ratchet.mjs {{base}}

# Build `backends/lua` into `target/backends/lua.wasm` using canonical guest paths.
lua-component:
    node --test tools/backend-package/*.test.mjs
    node tools/backend-package/build.mjs lua
    mkdir -p target/backends
    cargo run -p flick-component-build -- target/backend-guest/wasm32-unknown-unknown/release/flick_backend_lua.wasm target/backends/lua.wasm

# Rebuild and update `backends/lua/package/{component.wasm,backend.json}` and example pins.
update-component: lua-component
    node tools/backend-package/index.mjs update lua

# Verify the committed `component.wasm` and `backend.json` match a clean rebuild byte-for-byte and stay within the ratcheted size budget.
check-component: lua-component
    node tools/backend-package/index.mjs check lua
    @echo "component.wasm: $(wc -c < backends/lua/package/component.wasm) bytes, $(gzip -6c backends/lua/package/component.wasm | wc -c) gzipped"
    test $(wc -c < backends/lua/package/component.wasm) -le 5225000 # reason: add static lua:ffi import and lua:ffi check commands with serde_json/toml parsers for Luau, LuaLS, Roblox, LÖVE, and WoW definitions (+791,857 bytes: 5,205,632 bytes raw, 4,413,775 bytes before)

# Check `.fl` formatting across packages, examples, workloads, and fixtures, and verify `packages/love` and `packages/wow` pack cleanly.
check-fl flick_bin=flick:
    node tools/style/check-fl.mjs "{{flick_bin}}"

# Build pinned headless `bondiano/wow-ui-sim` binaries and sync Blizzard UI / DB2 caches for `wow-retail` and `wow-forever`.
setup-wow-sim *profiles="":
    node tools/wow-sim/setup.mjs {{profiles}}

# Run host behavioral probes and global API snapshot checks across Lua 5.1.5, LuaJIT 2.1, LÖVE 11.5, and WoW profiles.
lua-probes:
    node backends/lua/probes/run.mjs

# Build and execute all backend fixtures across Lua 5.1.5, LuaJIT (JIT-on/-joff), LÖVE 11.5, and WoW luac/sim.
lua-run flick_bin=flick:
    node backends/lua/fixtures/run.mjs "{{flick_bin}}"

# Run LÖVE 11.5 deterministic `.love` archive, lifecycle, dense/SoA/FFI buffer, cache, batching, and benchmark checks.
lua-love flick_bin=flick:
    node backends/lua/fixtures/love_acceptance.mjs "{{flick_bin}}"

# Build and validate the World of Warcraft status addon example, `.toc` bundles, and sandbox simulators.
lua-wow flick_bin=flick:
    node examples/wow-status-addon/verify.mjs "{{flick_bin}}"

# Run independent debug/release semantic conformance cases across all Lua hosts.
lua-conformance flick_bin=flick:
    node --test backends/lua/conformance/lib.test.mjs
    node backends/lua/conformance/run.mjs "{{flick_bin}}"

# Run CLI integration and live Lua 5.1 / LuaJIT REPL session tests (via nextest with JUnit output when available).
test-e2e flick_bin=flick:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v cargo-nextest >/dev/null 2>&1; then
        FLICK_BIN="{{flick_bin}}" cargo nextest run --cargo-profile e2e --profile ci --run-ignored only -p flick-lua-tests
    else
        FLICK_BIN="{{flick_bin}}" cargo test --profile e2e -p flick-lua-tests -- --ignored
    fi

# Run only the live Lua 5.1 / LuaJIT REPL session tests.
lua-repl flick_bin=flick:
    FLICK_BIN="{{flick_bin}}" cargo test --profile e2e -p flick-lua-tests --test repl_live -- --ignored

# Run kernel global snapshot audit (and full JS-vs-Lua kernel/language parity when FLICK_LANG_DIR is set).
kernel-lua flick_bin=flick:
    node backends/lua/fixtures/kernel.mjs "{{flick_bin}}"

# Run reproducible WoW/LÖVE Lua performance benchmarks against ratcheted budgets.
lua-bench flick_bin=flick *args="":
    node --test tools/perf/lua/stats.test.mjs
    node tools/perf/lua/run.mjs "{{flick_bin}}" {{args}}

# Full end-to-end validation suite against `flick_bin`.
all flick_bin=flick: check (check-fl flick_bin) (lua-run flick_bin) (lua-love flick_bin) (lua-wow flick_bin) (lua-conformance flick_bin) (test-e2e flick_bin) (kernel-lua flick_bin)
