set positional-arguments

flick := env_var_or_default("FLICK_BIN", "flick")

default: check

# Format, lint, unit tests, component reproducibility, and host probes.
check: lint test check-component lua-probes

lint:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings

test:
    cargo test --workspace
    node --test tools/backend-package/*.test.mjs backends/lua/conformance/lib.test.mjs tools/perf/lua/stats.test.mjs

# Build `backends/lua` into `target/backends/lua.wasm` using canonical guest paths.
lua-component:
    node --test tools/backend-package/*.test.mjs
    node tools/backend-package/build.mjs lua
    mkdir -p target/backends
    cargo run -p flick-component-build -- target/backend-guest/wasm32-unknown-unknown/release/flick_backend_lua.wasm target/backends/lua.wasm

# Rebuild and update `backends/lua/package/{component.wasm,backend.json}` and example pins.
update-component: lua-component
    node tools/backend-package/index.mjs update lua

# Verify the committed `component.wasm` and `backend.json` match a clean rebuild byte-for-byte.
check-component: lua-component
    node tools/backend-package/index.mjs check lua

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

# Run CLI integration and live Lua 5.1 / LuaJIT REPL session tests.
test-e2e flick_bin=flick:
    FLICK_BIN="{{flick_bin}}" cargo test -p flick-lua-tests -- --ignored

lua-repl flick_bin=flick:
    FLICK_BIN="{{flick_bin}}" cargo test -p flick-lua-tests --test repl_live -- --ignored

# Run kernel global snapshot audit (and full JS-vs-Lua kernel/language parity when FLICK_LANG_DIR is set).
kernel-lua flick_bin=flick:
    node backends/lua/fixtures/kernel.mjs "{{flick_bin}}"

# Run reproducible WoW/LÖVE Lua performance benchmarks against ratcheted budgets.
lua-bench flick_bin=flick *args="":
    node --test tools/perf/lua/stats.test.mjs
    node tools/perf/lua/run.mjs "{{flick_bin}}" {{args}}

# Full end-to-end validation suite against `flick_bin`.
all flick_bin=flick: check (lua-run flick_bin) (lua-love flick_bin) (lua-wow flick_bin) (lua-conformance flick_bin) (test-e2e flick_bin) (kernel-lua flick_bin)
