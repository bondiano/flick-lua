# Lua host profiles

A Lua environment names a host, not a language: `lua/wow-retail`,
`lua/wow-forever` and `lua/love` each select one pinned profile. A profile
records its host's dialect, build, API snapshot, numbers, strings, loader,
callback and suspension rules and VM limits in
[`backends/lua/profiles/`](../../backends/lua/profiles/). Each fact carries
one kind of evidence:

- `doc`: a pinned source, such as a commit, a page revision (`oldid`) or a
  versioned manual, read on the date its profile gives;
- `exec`: a probe of [`backends/lua/probes/`](../../backends/lua/probes/)
  that ran on the named host on the named date.

`flick/lua` is a pinned, non-official backend component. It describes the
environments, checks programs against their profile and generates the pure
core of a program as Lua chunks: the Lua kernel's own chunks, then one per
reached module, each with a source map, defined into a private namespace
each chunk takes as its second argument (see
`backends/lua/src/emit/build.rs`). Everything else is refused with `P012` at
its source, or for what a built-in module needs, at the project's
expression that reached it. The rows of `backends/lua/kernel.txt` say, for
each `flick:` binding, whether the Lua kernel implements it and whether it
suspends.

## Profiles

| Profile | Environment | Host and build | API snapshot | Dialects | JIT | FFI | `require` | Suspension | Evidence |
| - | - | - | - | - | - | - | - | - | - |
| `lua-5.1` | dialect `lua51` | PUC-Rio Lua 5.1.5 (nixpkgs `0bb2eedc`, `lua5_1`) | `api/lua-5.1.txt`, dumped from the host | `lua51` | no | no | yes | coroutines, no yield across `pcall` | exec and doc |
| `luajit-2.1` | dialect `luajit` | LuaJIT 2.1.1785763465 ([`1edc3e52`](https://github.com/LuaJIT/LuaJIT/tree/1edc3e52b67eaf6ce5f809be8e17d6862594b8bc)) | `api/luajit-2.1.txt`, dumped from the host | `lua51`, `luajit` | yes | yes | yes | yields across `pcall` and metamethods | exec and doc |
| `love-11.5` | `lua/love` | LÖVE 11.5 ([`6eb8d546`](https://github.com/love2d/love/tree/6eb8d546736d5915a8b5af30b2cf33456dfdcb1a)) on that LuaJIT | `api/love-11.5.txt`, dumped inside a game | `lua51`, `luajit` | yes | yes | yes, from the game's files | yes | exec and doc |
| `wow-retail` | `lua/wow-retail` | World of Warcraft 12.1.5.70961, interface 120105 ([mirror `ab5cb850`](https://github.com/Gethe/wow-ui-source/tree/ab5cb850a3f65e742959e379c4689353a2f4549f)) | `api/wow-retail.txt`, from the client's API documentation and `wow-lua.txt` | `lua51` | no | no | no | no | doc only |
| `wow-forever` | `lua/wow-forever` | World of Warcraft: Forever 1.60.1.71037, interface 16001 ([mirror `734f0653`](https://github.com/Gethe/wow-ui-source/tree/734f065329cff4992835b01a84f210a297db91b6)) | `api/wow-forever.txt`, as for Retail | `lua51` | no | no | no | no | doc only |

World of Warcraft: Forever is a separate game with vanilla-era content. Its
client shares the mainline addon API of 12.1.5, and Midnight's addon
restrictions and secret values apply to it
([Patch 1.60.1/API changes/notes](https://warcraft.wiki.gg/index.php?oldid=6921728)).

The `dialect` axis (`lua51` by default, or `luajit`) and the capabilities
`jit` and `ffi` are tags of `[target.lua]`. JIT and FFI are independent:
each needs the `luajit` dialect and a host that has it. `Int64`, `UInt64`
and `BigInt` need neither: the kernel holds them exactly on every dialect.

## Probes

`just lua-probes` runs every probe on Lua 5.1.5, on LuaJIT with the JIT on
and with `-joff`, and inside a headless LÖVE 11.5 game (`t.window = false`,
the SDL dummy drivers, OpenAL's null driver). The game runs the probe in
`love.load`; its first `love.update` reports itself and quits. Each output
must equal the probe's expectation, `<probe>.<host>.expected` or
`<probe>.expected`. The expectations were written from the Lua manuals,
the hosts' sources and Flick's [numeric policy](https://github.com/bondiano/flick-lang/blob/main/docs/backends/numeric-policy.md), not
from a run. The recipe also compares the executable API snapshots with
their hosts and writes a `FlickProbes` addon for each WoW profile under
`target/lua-probes/wow/`. Lua 5.1's `luac -p` parses that addon, and when
headless [`bondiano/wow-ui-sim`](https://github.com/bondiano/wow-ui-sim) is
installed (`just setup-wow-sim`; mandatory in CI via `WOW_SIM_REQUIRED=1`),
`wow-sim` loads and executes `FlickProbes` across both `wow-retail` (`120105`)
and `wow-forever` (`16001`) against real Blizzard UI addons and DB2 caches
(39 of 39 checks; no proprietary Blizzard C++ client binary runs in CI).
The `lua-e2e` CI job runs the recipe on every pull request and push to `main`.

Results of 2026-11-24, on Lua 5.1.5, LuaJIT 2.1.1785763465 and LÖVE 11.5
(37 of 37 checks):

| Probe | Shows | Lua 5.1 | LuaJIT, JIT on and off | LÖVE 11.5 | WoW |
| - | - | - | - | - | - |
| `numbers` | Int32 on doubles: `2^53 + 1` rounds; plain `max * max` rounds to `0`, a 16-bit split gives `1`; `/` and `%` give `-3.5`, floored `1`, `inf` and `nan` where Flick wants `-3`, `-1`, `0` and `0`; `fmod(min, -1)` is `-0`; a 200000-step loop checksum | pass | pass | pass | not run |
| `format` | `tostring` is `%.14g`: `2^53` prints `9.007199254741e+15`; `-0` survives a runtime negation; NaN is `-nan` on 5.1 and `nan` on LuaJIT; on 5.1 a `-0.0` literal becomes `+0` beside an equal `0` constant | pass | pass | pass | not run |
| `strings` | `#` counts bytes (`héllo` 6, UTF-16 5; `𝄞` 4, UTF-16 2); an embedded NUL counts; 5.1's `string.format("%s")` stops at it | pass | pass | pass | not run |
| `returns` | `select('#')` keeps trailing nils; `(f())` and a non-final `f()` give one value; constructors and `unpack` adjust | pass | pass | pass | not run |
| `errors` | `error` adds a position to string and number messages at level 1; values keep their identity; a failing `xpcall` handler is `error in error handling` | pass | pass | pass | not run |
| `limits` | 200 locals and 60 upvalues compile, one more does not; constants stop after 262143 (5.1, raised out of `loadstring`) or 65536 of a kind (LuaJIT); a call fails at 248 (5.1) or 247 (LuaJIT) arguments | pass | pass | pass | not run |
| `coroutines` | a yield across `pcall` or `__index` fails on 5.1 and works on LuaJIT; across `table.sort` it fails on both | pass | pass | pass | not run |
| `extensions` | `bit`, `jit` and `ffi`: absent on 5.1; on LuaJIT `jit.status()` follows `-joff`, and an FFI `int64_t` holds `2^53 + 1` exactly | pass | pass | pass | not run |

The probes are positive and negative at once: each line records what a host
does, including where it differs from Flick's contract. A kernel must
guard every such difference; the [numeric policy](https://github.com/bondiano/flick-lang/blob/main/docs/backends/numeric-policy.md) states
the results it must produce.

## Fixtures

`just lua-run` builds the fixtures of
[`backends/lua/fixtures/`](../../backends/lua/fixtures/) with the e2e
compiler through the committed `package/component.wasm`, for `lua/love` in
both dialects and for both WoW profiles, and runs what each build writes on
the pinned hosts. On plain Lua 5.1 and LuaJIT a loader shim reads
`chunks.txt` and loads each chunk with `(nil, ns)`, as a `.toc` would; LÖVE
runs the generated `main.lua` headless; for WoW, Lua 5.1's `luac -p` parses
every chunk and the shim loads them, as no client runs here. Each fixture's
`expected` output and `error` were written from Flick's semantics, not from
a run. A Lua error names its chunk and line; the harness maps the line
through the chunk's `.map` to the Flick file and line and compares that.
Output goes through `foreign pure … from global "print"`.

Results of 2026-11-30 (288 of 288 checks):

| Fixture | Shows | `love`: Lua 5.1, LuaJIT on and off, LÖVE | `love` with `luajit`: LuaJIT on and off, LÖVE | WoW Retail and Forever: `luac -p`, Lua 5.1 |
| - | - | - | - | - |
| `recursion` | a recursive count over a list, a recursive `last`, mutual recursion in `rec { … }` | pass | pass | pass |
| `init_order` | three modules initialize in dependency order: `Base`, then `Lib`, then `App` | pass | pass | pass |
| `exports` | a type, its constructors and functions exported by one module and used by another | pass | pass | pass |
| `callback` | a lambda and a partial application passed to `string.gsub`, which calls them | pass | pass | pass |
| `init_error` | an error while a top-level value initializes, at `src/App.fl:11` | pass | pass | pass |
| `callback_error` | an error inside a callback the host calls, at `src/App.fl:15` | pass | pass | pass |
| `host_utf8` | a byte the host gives that is not UTF-8 becomes U+FFFD; UTF-8 stays as it is | pass | pass | pass |
| `kernel_semantics` | folded vs dynamic `Int`/`BigInt`/fixed-width arithmetic, `Float`/`HashMap`/`HashSet` NaN & `-0`, UTF-16 & lone surrogates, untagged `BigInt`/`List` matching, index-zero `List` & `Bytes` | pass | pass | pass |
| `value_abi` | nil-safe nested `Option`/`Result`/`Unit` across containers, callbacks and FFI; zero/one/many returns, nil holes, `f(g())` vs `f((g()))`, `variadic` + `optional`, `returns nil_err`/`ok_err`, `this` single receiver eval, foreign table/metatable identity, retained partial-application callbacks, `FuncRef`, dynamic dicts, and `@export` wrappers | pass | pass | pass |
| `love_ffi` | real `love.filesystem.read` (`returns nil_err`) success/error correlation and real LÖVE `love.data.newByteData` userdata (`this` methods, single receiver eval, metatable and `rawequal` identity) | pass (LÖVE) | pass (LÖVE) | n/a |
| `runtime_sync` | cold tasks, typed errors vs defects, `Ref`, `Layer`, LIFO scopes, `Resource.bracket`, proved-sync 0-coroutine loop across 500 runs | pass | pass | pass |
| `runtime_control` | delimited `control` handlers, `abort` and `discontinue` unwinding closing inner LIFO scopes | pass | pass | pass |
| `ffi_dynamic_meta` | debug & release: dynamic host global replacement (`lookup dynamic` default), `lookup snapshot`, release-only `lookup stable` captured alias, and exact observable `__index`/`__eq` counters | pass (debug & release) | pass (debug & release) | pass (debug & release) |
| `ffi_caller_context` | debug & release: `caller sensitive` direct `pcall` error/taint barrier without extra closure thunks, `caller intrinsic` saturated direct emission, `combat runtime_check` ordering across eligible pure inlining | pass (debug & release) | pass (debug & release) | pass (debug & release) |
| `ffi_secrets` | debug & release: `@lua "secret"` values flowing untouched through `Option`, tuples, `List`, and cold `task`s into `secret_sink` / `secret_arg` sinks under a strict poison-metatable simulator | pass (debug & release) | pass (debug & release) | pass (debug & release) |
| `opt_workers_traces` | debug & release: `#836` direct uncurried workers, partial-application/staged order, static direct instance methods, `@lang` `List.map`/`List.filter` loop projections, metamethod-barrier fusion decline, and self-tail loops | pass (debug & release) | pass (debug & release) | pass (debug & release) |
| `alloc_zero_steady` | debug & release: `#837` GC-stopped steady-state loop allocation audit proving 0.0000 KB/iter across 10,000 iterations for non-escaping records, tuples, `Option`, multi-return workers, and hoisted loop-invariant closures | pass (debug & release) | pass (debug & release) | pass (debug & release) |
| `alloc_escape_edges` | debug & release: `#837` ABI materialization preservation across generic, foreign, secret, opaque-metatable, GADT, retained-callback, reentrant, persistence, and mutable-capture boundaries (incl. `Some None` and trailing `nil`) | pass (debug & release) | pass (debug & release) | pass (debug & release) |
| `limits_reuse_guards` | debug & release: `#838` lexical liveness local-slot reuse across >200 sequential locals while preserving distinct lexical closure upvalues and caller-sensitive/finalizer/mutable outlining guards | pass (debug & release) | pass (debug & release) | pass (debug & release) |
| `limits_workload` | debug & release: `#838` deep-expression flattening, guarded outlining, and multi-chunk module partitioning under Lua 5.1 and LuaJIT VM limits | pass (debug & release) | pass (debug & release) | pass (debug & release) |

## LÖVE 11.5 host package, `.love` export, and acceptance game (`#835`)

The reviewed LÖVE 11.5 host package lives at [`packages/love/`](../../packages/love/) (`[host] name = "love"`, `backend = "flick/lua"`, `when = "lua && love"`, `abi = { "flick.lua-ffi" = "^0.1.0" }`):

- **Bound surface:** `Love` (pinned 11.5 metadata and main-thread contract), `Love.Graphics` (drawing, transforms, `Image`/`Quad`/`Canvas`/`Font`, plus explicit `require_graphics`/`require_feature` diagnostics returning `GraphicsError`), `Love.Image` (`ImageData`), `Love.Input` (keyboard & mouse), `Love.Audio` (`SoundData` & `Source`), `Love.Filesystem` (`returns nil_err` / `returns ok_err`, case-sensitive `.love` rules), `Love.Timer`, `Love.Window`, `Love.Event`, `Love.Physics` (Box2D `World`/`Body`/`Shape`/`Fixture` and region-scoped `Contact (s : Region)` borrows with `retention call`), `Love.Resource` (`Owned`, conservative refcounted `Shared`, LIFO `Pool`), `Love.SourceMap` (in-game VLQ `.lua.map` resolver), and `Love.App` (`love.load`, `love.update`, strictly synchronous `love.draw`, `love.keypressed`, `love.resize`, `love.quit` boolean veto, `love.run`, and source-mapped `love.errorhandler`).
- **Deterministic `.love` packaging (`[target.lua] format = "love"`):** emits entry-invoking `main.lua`, early-initialization `conf.lua` (generated from `title`/`identity`/`width`/`height`/`resizable`/`headless` or copied from `[target.lua] conf`), case-correct `assets` (refusing case-colliding paths with `P012`), `.lua.map` source maps, and a deterministic Stored-PKZIP `.love` archive (`archive = "<name>.love"`) with root `main.lua`, sorted entries, and fixed `1980-01-01 00:00:00` MS-DOS timestamps.
- **Playable acceptance game (`examples/love-arcade/`):** built with `packages/love` and verified by `just lua-love` (`backends/lua/fixtures/love_acceptance.mjs`) on real LÖVE 11.5 (directory and `.love` archive, JIT-on and JIT-off): byte-identical `.love` SHA-256 across clean rebuilds, case-sensitive asset reads (`assets/Levels/StageOne.txt` succeeds, wrong-case fails), title/play/pause/resize/restart transitions, procedural audio trigger, Box2D `Contact` callback execution, bounded pool and listener counts across 3x scene restarts with shared `SoundData` intact, `love.quit` veto keeping root scope alive followed by accepted quit releasing owned resources once in LIFO order, deliberate init/update/draw errors mapped to `src/Arcade/Main.fl:<line>`, and compile-time rejection of `Contact (s : Region)` escape via both outer `Ref` storage and closures.

## Evidence

The executable profiles state no fact without a probe or a pinned source;
the API snapshots of Lua 5.1, LuaJIT and LÖVE are exec evidence, and every
run of `just lua-probes` compares them with their hosts again. Run
`node backends/lua/probes/run.mjs --write-api` after a host update, and
review the difference.

Both WoW profiles are documentation evidence only. Their API snapshots are
the functions the client's `Blizzard_APIDocumentationGenerated` documents
at the pinned mirror commit, plus the Lua environment that documentation
leaves out (`wow-lua.txt`, from
[Lua functions](https://warcraft.wiki.gg/index.php?oldid=6879939) and
[CreateFrame](https://warcraft.wiki.gg/index.php?oldid=6818673)). To
regenerate one, check out the mirror at the profile's commit and run
`lua backends/lua/profiles/api/wow.lua backends/lua/profiles/api/wow-lua.txt
<checkout>/Interface/AddOns/Blizzard_APIDocumentationGenerated/*.lua` from
the repository root. A snapshot lists what is documented, not everything a
client defines; a missing global needs its source added to `wow-lua.txt`.

## Release blockers

- **WoW live validation.** No WoW client ran a probe or the generated
  addon: the number type, VM limits, the absence of `require` and the
  `ADDON_LOADED` callback of both WoW profiles are inferred from documentation
  and from Lua 5.1. Each profile lists this under `blockers`, and support for
  a WoW profile cannot be claimed until a live client runs the probes.
- **Effect runtime.** The component generates the pure core, the primitive
  kernel, and the `flick.lua-ffi@0.1.0` pure value ABI (nil-safe variants,
  multi-return FFI, `this`/`variadic`/`returns`, opaque handles, callback
  wrappers and `@export` host wrappers), synchronous foreign calls (`Sync`,
  including `catch`), services, layers, cold tasks, LIFO scopes, R9 lazy cells,
  and `tail`/`abort`/`control` effect handlers (#833), and `for`
  comprehensions / lazy `Seq` generators. Asynchronous foreign calls (`Async`)
  and suspending standard-library bindings (such as `Effect.sleep` and
  `Fiber.join`) remain refused with `P012`, and `flick run` and `flick dev` are
  refused: the host runs the program.

## The Lua runtime and proved-synchronous execution

The Lua runtime spans four portable Lua 5.1 kernel chunks under
`backends/lua/kernel/`:

- **`cause.lua`:** Structured causes (`Fail`, `Die`, `Interrupt`), `combine`
  (`⊕`), `concat` (`⧺`), `dies`, `elect`, unwinding signals, and the
  `flick:Cause` and `flick:Exit` primitives (`K.Cause.*`, `K.Exit.*`,
  `K.fromResult`, `K.exitValue`, `K.exitFailure`).
- **`runtime.lua`:** Dynamic service/effect context frames (`ctx_pool`),
  interned service tags (`K.rt_service`), direct applied operation lookup
  (`K.rt_perform`), cold task construction (`K.rt_task`, `K.rt_await`, never
  memoized), proved-synchronous handlers (`K.rt_handle_sync`), one-shot
  delimited `control` handlers (`K.rt_handle_control` with discontinue unwind
  closing inner scopes), lexical owner evidence (`K.rt_within`,
  `K.rt_read_owner_ev`, `K.rt_with_owner_ev`), LIFO lexical scopes (`Scope`,
  `Resource.acquire_release`, `Resource.bracket`), and `K.rt_pcall_catch` for
  `foreign` sync calls with `catch`.
- **`stdlib_rt.lua`:** Standard-library runtime primitives built on
  `runtime.lua`: `Ref`, `Layer` (per-provide memoization), `Effect` combinators,
  and `List` effect loops.
- **`sched.lua`:** Cooperative fiber scheduler (`K.sched.spawn`, `interrupt`,
  `yield_now`, `sleep`, `await_fiber`, `channel`), host-callback trampoline
  (`K.sched.step(dt, budget)` and `drain` driving fibers from host frame/timer
  callbacks without ever yielding into C/host boundaries, validating
  per-coroutine `pcall_depth == 0` before any yield), owner-close child
  interruption before LIFO finalizers, and R9 single-attempt shared lazy cells
  (`K.rt_lazy`, `K.rt_force`, `K.lazyMake`, `K.lazyForce`, `K.lazyDone`).

Whole-program transitive analysis (`backends/lua/src/emit/sync_analysis.rs`)
computes `may_suspend`, `may_control`, `may_fail`, and `observes_env` across
the IR:

- Proved-synchronous handlers (no `OpClass::Control` arm and a body proved not
  to suspend) lower to `K.rt_handle_sync`, running directly with pooled context
  frames and **zero coroutine allocations** (verified by the `runtime_sync`
  fixture across 500 nested `provide`/`try` iterations on Lua 5.1.5, LuaJIT 2.1,
  LÖVE 11.5, and WoW profiles).
- Handlers with `OpClass::Control` arms lower to `K.rt_handle_control`, using a
  Lua coroutine with per-coroutine `pcall_depth` tracking and transparent yield
  forwarding (`protected_call`) so nested `scope`/`provide`/`try` blocks run
  their LIFO finalizers on both normal exit, `abort`, and `control` discontinue
  on PUC-Rio Lua 5.1.5 and LuaJIT 2.1 alike.
- Tasks remain strictly cold (`K.rt_task`), service lookups are never hoisted
  across `provide`, and scope boundaries are never erased.
- On WoW profiles (`suspension = false`), proved-synchronous `await` of cold
  tasks is permitted while awaiting any task that transitively reaches a
  suspending binding or `ForeignMode::Async` is refused with `P012`.

The `runtime_sync` and `runtime_control` fixtures in `backends/lua/fixtures/`
verify all of these contracts on Lua 5.1.5, LuaJIT 2.1 (JIT on and off), LÖVE
11.5 headless, and the WoW profiles (`just lua-run`).

## The Lua value ABI (`flick.lua-ffi@0.1.0`)

`flick/lua` publishes `flick.lua-ffi@0.1.0` in `Descriptor.value_abi` (with
`admits_copied_data = false`), `@lua` in `Descriptor.type_form_attributes`, and
Lua adapter words in `Descriptor.foreign_adapters`: `this`, `variadic`,
`returns <multi|nil_err|ok_err>`, `lookup <dynamic|snapshot|stable>`,
`metamethod <observable|raw>`, `reentrancy <reentrant|non_reentrant>`,
`caller <sensitive|intrinsic|restricted_snippet>`,
`combat <runtime_check|protected|static_capability>`, `secret_result`,
`secret_sink`, `secret_arg <i>`, `requires "<obs>"`, and
`provenance "<profile>@<ver>"`. Any ABI pin mismatch in `BuildRequest.foreign`
fails with `FLICK-F014` before code generation or execution.

- **Nil-safe variants and `Unit`:** Internally `Unit` is `true` (never `nil`),
  and `Option`/`Result` are tagged tables (`{ _tag = "None#…" }`,
  `{ _tag = "Some#…", [1] = v }`, `{ _tag = "Ok#…", [1] = v }`,
  `{ _tag = "Err#…", [1] = e }`). `None`, `Some None`, `Some (Some v)`,
  `Some false`, and `Some ()` never collide across generic containers (`List`,
  `HashMap`, tuples), known/unknown callbacks, or FFI round-trips. At boundary
  adapters, `nullable` maps host `nil` to `None` while preserving `false`, and
  `optional i` maps `None` to `nil`.
- **Multi-return capture and adjustment:** Ordinary calls returning `Results::Any`
  are parenthesized `(g())` in single-value positions (argument lists, table
  constructors, `return`), so extra host returns never leak into `f(g())` or
  `{ a, g() }`. Tuple returns, `returns multi`, `returns nil_err` (such as
  `love.filesystem.read` returning `(contents, size)` or `(nil, err)`), and
  `returns ok_err` capture unadjusted return lists through `K.pack(...)` using
  `select("#", ...)`, preserving arity, interior `nil` holes, trailing `nil`,
  and `false` without table truncation.
- **Methods (`this`) and varargs (`variadic`):** `this` evaluates the receiver
  once into a local and invokes `recv:method(args…)` (or `K.method_var` with
  `variadic`), preserving `self` and metatable `__index` lookup. `variadic`
  uses `K.call_var` / `K.method_var` with explicit argument counts and
  `unpack(args, 1, total)` so leading `optional` `nil` holes survive.
- **Opaque foreign tables and userdata:** Nominal handles (`type Handle`) cross
  by identity without copying, preserving Lua table/userdata `rawequal`
  aliasing and metatables (`__index`, `__tostring`, etc.). Ordinary Flick
  records and user-defined ADTs are refused at foreign boundaries (`FLICK-F013`
  / `P012`); explicit codecs or opaque handles are required, and private
  constructor tags are never exposed as a stable persistence format.
- **Callbacks, partial applications, and `@export`:** Callbacks (`a -> b`,
  multi-stage `a -> b -> c`, `FuncRef`, and partial applications) are adapted
  through `K.wrap_cb` using a weak `__mode = "kv"` cache keyed by structural
  signature and Flick function identity. This preserves staged evaluation,
  captures, dynamic type-class dictionaries, and Lua `rawequal` identity for
  retained/removed listeners while remaining leak-free under Lua 5.1 GC.
  `@export "name"` functions are validated (non-reserved Lua 5.1/LuaJIT
  identifiers, unique per package, monomorphic, unconstrained) and emitted into
  `_flick/exports.lua` on `ns.exports.<name>` as host-callable uncurried
  wrappers.

## Host-observable FFI behavior and WoW security contexts (#839)

Lua hosts expose global monkey-patching (`hooksecurefunc` and global API
replacement), metatable side effects (`__index`, `__eq`), caller/taint frames,
and Blizzard Midnight combat-state secret values. Both Debug and Release
lowering (`backends/lua/src/optimize.rs` and `backends/lua/src/emit/`) enforce
these contracts conservatively:

- **Dynamic API replacement & metatable counters:** Unannotated and
  `lookup dynamic` bindings always resolve their host global at every call site
  in both Debug and Release. `Lowering::stable` refuses to reorder, CSE, or drop
  host global reads, non-internal table indexing (`__index`), or potentially
  metamethod-observable comparisons (`__eq`); `K.equals` checks `getmetatable`
  for `__eq` before falling through to `pairs()`, avoiding spurious `__index`
  triggers. Chunk-level local alias capture is emitted only for explicitly
  annotated `lookup snapshot` (Debug and Release) or `lookup stable` (Release
  only), and is refused on methods, caller-sensitive bindings, combat-guarded
  bindings, or explicit `metamethod observable` bindings.
- **Caller-sensitive FrameScript preservation & error/taint barriers:**
  `caller sensitive` and `caller intrinsic` bindings block cross-boundary
  inlining in both `flick-backend-support::opt::inline` and `backends/lua`'s
  release optimizer while eligible pure helpers still inline. `caller sensitive`
  bindings with `catch` emit direct `K.pack(pcall(callee, args…))` without
  allocating an extra closure thunk. `caller intrinsic` bindings emit only
  saturated direct call sites and refuse `variadic`, `catch`, and first-class
  uses (`FLICK-P012`).
- **Combat-state secret values (`@lua "secret"`):** Opaque nominal types marked
  `@lua "secret"` (paired with `secret_result`, `secret_sink`, and
  `secret_arg i`) flow untouched through Flick code and containers into approved
  sinks without Lua lowering inserting comparison, arithmetic, hashing,
  formatting, or serialization. Illegal generic observations (`==`, `!=`, `===`,
  `!==`, `<`, arithmetic, `show`, `hash`, `HashMap` keying, `HashSet`,
  `Codec`/`Json`/`Fln`, derived or manual `Eq`/`Ord`/`Hash`/`Show` instances,
  polymorphic equality, or unapproved foreign sinks) are refused with
  `FLICK-P012` at their exact source spans.
- **Provenance and fail-closed diagnostics:** `flick-ffi` (`observations.rs`)
  and `backends/lua` (`observations/validate.rs`, `secrets/mod.rs`) retain and
  validate profile/version provenance (`provenance` / profile-pinned `reviewed`)
  against the active host profile. `caller restricted_snippet`,
  `@lua "restricted_snippet"`, `combat static_capability`,
  `@lua "combat_capability"`, stale/mismatched provenance, and unknown
  `requires "<observation>"` fail explicitly with `FLICK-P012`.
- **Verification boundary:** All Debug and Release behavioral fixtures
  (`ffi_dynamic_meta`, `ffi_caller_context`, `ffi_secrets`) and negative CLI
  diagnostic tests (`flick/tests/backends/lua_observations.rs`) are verified in
  real PUC-Rio Lua 5.1.5, LuaJIT 2.1 (JIT on and off), headless LÖVE 11.5, and
  Lua 5.1 `luac -p` + deterministic simulators for WoW Retail/Forever. Live
  FrameScript taint enforcement and Blizzard Midnight secret-value runtime
  checks still require a retail/classic World of Warcraft client binary (absent
  from this Linux environment).

## Release optimization, escape scalarization, and VM cost model (#836, #837, #838)

In `--profile release`, `flick/lua` runs a three-stage semantics-preserving pipeline (`backends/lua/src/optimize.rs`, `backends/lua/src/opt/`, and `backends/lua/src/emit/{cost,liveness,outline,cache}.rs`):

- **Shared IR optimization, direct workers, and `@lang` list projections (#836):**
  - Wires Flick's portable optimizer (`flick_backend_support::opt::optimize_with_eval`) with Lua-audited `ReviewedPrimitives` strictly filtered by `backends/lua/kernel.txt` and `LuaObservations`, preserving dynamic lookup, opaque `__index`/`__eq` metamethods, caller-sensitive barriers, combat checks, and secret value flows.
  - Emits direct uncurried workers (`M.<name>__w(a, b)`) for pure-prefix multi-argument functions while preserving curried partial application and staged evaluation order; emits static direct instance methods (`M.__dm_<inst>__<method>`) only for resolved `Dict::Instance` evidence (never dynamic/local/structural dicts); lowers `@lang list_map`/`list_filter` to strict index loops with metamethod-barrier-preserving fusion; lowers uncaptured self-tail-recursive functions to flat `while true do` loops.
- **Escape-bounded scalarization, multi-return workers, and closure hoisting (#837):**
  - Analyzes every local record, tuple, single-constructor ADT, `@lang` `Option`, multi-return candidate, and loop-embedded closure with explicit source-attributed `EscapeReason` classification (`generic-boundary`, `retained-callback`, `persistence`, `foreign-boundary`, `host-table-or-metatable`, `secret-payload`, `unknown-callee`, `aliased-or-history`, `reentrant-callback`, `gadt-evidence`, `captured-mutable-env`, `local-pressure-cap`).
  - Scalarizes proved non-escaping temporaries into plain Lua locals and private multi-return workers (`M.<name>__mr`), encoding `Option` as `(is_some, payload)` with `None = (false, false)` so `Some None` and trailing `nil` stay exact, and hoists loop-invariant pure closures without merging distinct mutable or loop-variant captures.
  - Any value crossing a generic, foreign, secret, opaque-metatable, GADT, callback, reentrant, or local-pressure boundary keeps its canonical Lua ABI representation.
- **Lua VM cost model, limit protection, and deterministic optimization cache (#838):**
  - `ProfileBudget` and `CostEngine` enforce dialect-specific limits (`max_locals`, `max_upvalues`, `max_constants`, `max_registers`, `max_instructions`), bounded trial/specialization/code-growth caps, and recursion/semantic guards.
  - `emit::cost::bridge` feeds `#838`'s per-function local/register headroom (`soft_locals` / `soft_registers` minus baseline live locals) into `#837`'s `CostBudget`, backing off scalarization and closure hoisting cleanly with `local-pressure-cap` when a function approaches VM limits, and merges `#836`/`#837` decisions (`live_local_delta`, direct workers, direct methods, projections, escape reasons) into `#838`'s structured `OptimizationReport` (`to_summary_lines()` / `to_json()`).
  - Before final `limits::analyze` verification, release builds run deep-expression flattening (`emit/liveness/flatten.rs`), lexical-liveness safe local-slot reuse (`emit/liveness/reuse.rs`, never aliasing captured upvalues), guarded outlining (`emit/outline/mod.rs`, respecting caller-sensitive, finalizer, and captured-mutable guards), and multi-chunk module partitioning (`emit/outline/partition.rs`, skipping preamble-bearing modules).
  - `OptimizationCache` (`emit/cache.rs`) wraps both IR optimization and module finalization under a domain-separated SHA-256 `CacheKey` committing to own IR bodies, reached imported bodies, resolved typeclass/instance dictionaries, backend/IR/kernel/ABI versions, dialect, host profile, host API snapshot digest, build profile, numeric policy (`negative_zero`, `ffi`, `jit`), and relevant options, with bounded failure retries.
  - Benchmark reporting separates cold vs warm compile/startup timings and LuaJIT JIT-on vs `-joff` measurements (`just lua-bench` and `alloc_zero_steady`).

## The kernel and `flick test`

The kernel is portable Lua 5.1, `backends/lua/kernel/*.lua`, without the
`bit` library and reading only globals every API snapshot defines. Its
chunks put the table `K` at `ns.k`; `_flick/lua-kernel/lang.lua`, which the
backend generates, gives it `Some`, `None` and `Ordering` in the
representation of the program. Generated code calls `K` for:

- `Int` arithmetic, which wraps to 32 bits, divides toward zero and gives
  `0` for a zero divisor, as the [numeric policy](https://github.com/bondiano/flick-lang/blob/main/docs/backends/numeric-policy.md) says,
  and that of `Int8`, `Int16`, `UInt8`, `UInt16` and `UInt32`, doubles
  wrapped to their width; `Float32`, a double rounded to binary32 after each
  operation; the bit operations and shifts, and the conversions between the
  numeric types;
- `BigInt`, a table of its sign and its magnitude's limbs of 24 bits, with
  schoolbook multiplication and Knuth's division; `Int64` and `UInt64` are
  `BigInt` values wrapped to 64 bits after each operation, as on JS, so
  they need no `ffi` and round nowhere;
- `%` and `**` of `Float`, as JS computes them, and the JS globals of the
  kernel the standard library binds, `Number`, `Math.floor`, `Math.sqrt`
  and `Math.log`, a port of fdlibm's `__ieee754_log` that reads the high
  word through `math.frexp`; `String.to_number` reads JS's number syntax. On Lua 5.1,
  whose compiler keeps one constant for `0` and `-0`, a `-0` that Lua would
  fold into a constant is the kernel's `K.negzero`;
- `==` of every value: SameValueZero on numbers, strings by their bytes and
  structured values by what they hold, skipping the dictionaries a tagged
  value holds at `$1`, …;
- strings, which are WTF-8 Lua strings: `++` joins the halves of a
  surrogate pair, `<` and the hooks order them by UTF-16 code units, and
  `String.length`, `char_code_at`, `slice`, `index_of` and `last_index_of`
  count UTF-16 code units; every non-locale `String` function runs as a Flick
  body over them — `to_upper`, `to_lower` and the identifier case conversions
  by the tables of `String.CaseData` (`tools/unicode-case/gen.mjs`), a final
  sigma included, `normalize` (NFC, NFD, NFKC, NFKD) by the tables of
  `String.NormalizeData` (`tools/unicode-normalize/gen.mjs`) and algorithmic
  Hangul decomposition/composition, and `lines_with_separators`,
  `strip_margin` and `strip_margin_with` over code units — while
  `String.to_locale_upper`, `to_locale_lower` and `locale_compare` remain
  `host` bindings (`flick:String`) refused with `P012` because embedded Lua
  hosts carry no ICU or OS locale data;
- `++` of lists, `List.length`, `List.get`, `List.initialize`, the full
  `Seq` kernel (`backends/lua/kernel/lists.lua`, all 33 `seq*` bindings plus
  `NonEmpty`/effect helpers), and the full `List` / `flick:Array` /
  `flick:Iterable` kernel (`backends/lua/kernel/lists.lua`); `Instances`
  (`map_list`/`fold_list`/`flat_map_list`/`map2_*`) and lazy
  `HashMap`/`HashSet` `from_seq`/`to_seq`/`to_seq_held` functions execute their
  portable Flick bodies on Lua while keeping byte-identical `@native ... when js || go || vm`
  bindings on JS, Go, and VM; and the hooks `equals`, `compare`, `hash` (that of
  the JS and Go runtimes, bit for bit) and `show` (JS spelling, `-0` kept) of the
  primitive values;
- the instances of `Eq`, `Ord`, `Hash` and `Show` for records and tuples,
  `K.structural` over the instances of the fields, a record's by its labels
  in UTF-16 order, as the JS runtime's `structural` derives them;
- the record rows `Record.get`, `extend`, `remove`, `project`,
  `merge_disjoint` and `labels`, over a record's table of labels;
- `Bytes`, a Lua string of its bytes: `Bytes.empty`, `length`, `get`, `slice`,
  `from_list`, `to_list`, `encode_utf8` (a lone surrogate as U+FFFD),
  `decode_utf8` (strict), `encode_base64url`, `decode_base64url`, and
  `equal_constant_time` (without early exit when lengths match);
- `HashMap`, `HashSet`, `EqHash`, `Chunk`, `NonEmptyChunk`, `NonEmpty` and
  `BigDecimal` as native types with portable Flick representations and bodies
  (`HashMap`/`HashSet` hash-tries keyed by the kernel's `equals`/`hash`, never
  raw Lua table keys, so `NaN`, `-0`, `BigInt` and structural keys match JS;
  `Chunk` over a balanced concatenation tree; `BigDecimal` as an unscaled
  `BigInt` and scale across all 11 rounding modes);
- untagged `BigInt` and `Array` (`List`/`Tuple`) constructors discriminated by
  the `BigInt` table's `.sign` field;
- the kernel's defects: `defect` and a failed `let assert` stop with Lua's
  `error` at level 0, so without a chunk's position: `defect` with its
  message, a failed `let assert` with the message the compiler gives it and
  the debug rendering of the value, as JS writes them, which a test reports
  as JS does;
- `Test.test`, `property`, `group`, `skip` and `only`, and `Gen.*`
  (`constant`, `number`, `int`, `bool`, `string`, `list`, `one_of`, `pair`,
  `function`, `map`), driven by `mulberry32` so `--seed` draws the exact cases
  and counterexample previews as JS.

A string the host gives, as a result or to a callback, is UTF-8 to the
host and WTF-8 to Flick: the kernel's `from_host` keeps its UTF-8 and
replaces each ill-formed part with U+FFFD, as `TextDecoder` does, so a
string never holds bytes the kernel cannot read. A string goes to the host
as it is; a lone surrogate in it, which UTF-8 cannot hold, reaches the host
as its WTF-8 bytes.

A built-in function whose `@native` clauses name JS and Go runs its Flick
body on Lua. On `lua/love`, `flick test` builds the test modules with the
runner `_flick/lua-kernel/runner.lua`, and runs `_flick/run-tests.lua` on
Lua 5.1.5 or LuaJIT 2.1, whichever `[tools]` allows (LuaJIT when both are):
the interpreters stand for LÖVE's Lua, and no WoW client runs tests. Its
pure and property tests report as on the other targets. An effect test is reported
skipped, with the reason `an effect test needs the Lua runtime`, and its task
is neither generated nor checked, until the Lua runtime (#833) runs it. `just kernel-lua` runs the modules of `tests/kernel` and of `tests/language`
that their `lua.txt` lists in both `debug` and `release` profiles on Lua 5.1.5
and on LuaJIT with the JIT on and off, and requires each test of the JSON
report to report as on JS, but an effect test, which only that reason may skip;
`luac -l` checks the globals each kernel chunk reads against every snapshot.
The CI `lua-probes` job runs it.

| Kernel / language module | Lua 5.1, LuaJIT on and off (`debug` and `release`) |
| - | - |
| `Kernel.Arrays` | pass (11 of 11), the same report as JS |
| `Kernel.Defects` | pass (1 of 1), the same report as JS |
| `Kernel.Hooks` | pass (32 of 32), the same report as JS |
| `Kernel.Numbers` | pass (81 of 81), the same report as JS |
| `Kernel.Records` | pass (6 of 6), the same report as JS |
| `Kernel.Strings` | pass (35 of 35), the same report as JS |
| `Language.Arenas` | pass (0 pure tests; 10 effect tests skipped by name) |
| `Language.Assertions` | pass (0 pure tests; 4 effect tests skipped by name) |
| `Language.BigInts` | pass (17 of 17), the same report as JS |
| `Language.Bytes` | pass (7 of 7), the same report as JS |
| `Language.ClassVariance` | pass (1 of 1), the same report as JS |
| `Language.Defects` | pass (0 pure tests; 3 effect tests skipped by name) |
| `Language.Effects` | pass (0 pure tests; 25 effect tests skipped by name) |
| `Language.Equality` | pass (21 of 21), the same report as JS |
| `Language.FixedWidth` | pass (13 of 13 pure tests), the same report as JS; 1 effect test skipped |
| `Language.Fln` | pass (63 of 63), the same report as JS |
| `Language.Floats` | pass (34 of 34), the same report as JS |
| `Language.Functions` | pass (13 of 13), the same report as JS |
| `Language.GadtRows` | pass (0 pure tests; 7 effect tests skipped by name) |
| `Language.HashTries` | pass (22 of 22), the same report as JS |
| `Language.Ints` | pass (48 of 48 pure tests), the same report as JS; 1 effect test skipped |
| `Language.Lists` | pass (12 of 12), the same report as JS |
| `Language.Mutation` | pass (8 of 8 pure tests), the same report as JS; 3 effect tests skipped |
| `Language.NumericBoundaries` | pass (10 of 10 pure tests), the same report as JS; 2 effect tests skipped |
| `Language.OrderedMap` | pass (12 of 12), the same report as JS |
| `Language.OrderedSet` | pass (7 of 7), the same report as JS |
| `Language.PriorityQueue` | pass (9 of 9), the same report as JS |
| `Language.PriorityQueuePaths` | pass (3 of 3), the same report as JS |
| `Language.Properties` | pass (16 of 16), the same report as JS |
| `Language.Recursion` | pass (8 of 8), the same report as JS |
| `Language.Seqs` | pass (12 of 12), the same report as JS |
| `Language.Show` | pass (19 of 19 pure tests), the same report as JS; 1 effect test skipped |
| `Language.Strings` | pass (43 of 43), the same report as JS |

Modules in `backends/lua/fixtures/language-lua.txt` cover 43 of the 45 `tests/language` suites (including `String`, `Bytes`, `Seq`, `List`, `Chunk`, `NonEmpty`, `BigDecimal`, `HashMap`, `HashSet`, `OrderedMap`, `OrderedSet`, `PriorityQueue`, `CollectionClasses`, `CollectionClassLaws`, `Json`, `Codec`, `Schema`, `for` comprehensions, and `Test.property`/`Gen.*`); only `EqInstances` and `Time` remain, both blocked on `Duration.*`.

## Versioned WoW host package (`packages/wow`) and addon packaging

`packages/wow` (`0.1.0`, gated by `[package] when = "lua && (wow-retail || wow-forever)"`) provides curated, versioned World of Warcraft host bindings backed by `packages/wow/api-snapshot.json` (retaining exact `wow-retail` 12.1.5.70961 / interface `120105` and `wow-forever` 1.60.1.71037 / interface `16001` provenance and combat/secret annotations):

- **Typed host modules:** `Wow.Frame` (opaque `Frame`/`FontString` handles, `CreateFrame`, `C_UI.GetUIParent`, colon methods, `RegisterUnitEvent`/`UnregisterEvent`, combat-guarded `show_safe`/`hide_safe`/`set_size_safe`/`set_point_safe`), `Wow.Widgets` (opaque `Button`, `EditBox`, `ScrollFrame`, `Texture` handles, relative `SetPoint`, sizing, font objects, colors, and `OnClick` / `OnTextChanged` / `OnEnterPressed` / `OnVerticalScroll` script lifecycle), `Wow.UiHost` (pooled, frame-coalesced `Mvu.Host.Host` implementation over WoW frames), `Wow.Events` (reference-counted, reentrancy-safe `EventBus` with `subscribe_scoped`, `subscribe_unit_scoped` for explicit WoW unit-filtered events, and idempotent `unsubscribe` producing zero duplicate callbacks or leaked listeners), `Wow.Timer` (`C_Timer.After`/`NewTimer`/`NewTicker`, `Scope`-owned cancellation, plus bounded/coalescing `schedule_bounded` and `coalesce_after` helpers), `Wow.Batch` (explicit frame-scheduled dirty-bit and latest-per-frame coalescing combinators `DirtyBatcher` / `LatestPerFrame`), `Wow.Pool` (opt-in, reentrancy-safe `FramePool` and `ScratchPool` with explicit `reset`/`release` and bounded reuse), `Wow.Perf` (accessible-only change guards `if_accessible_changed_*` that skip redundant UI writes on plain values while passing `@lua "secret"` values untouched to sinks without ever calling `collectgarbage` or tuning global WoW GC), `Wow.Slash` (`SlashCmdList` registration + `Scope` cleanup), `Wow.Client` (`GetBuildInfo`, zone/realm queries, addon metadata, and `SecretValue`-wrapped `UnitName`/`UnitAffectingCombat`), `Wow.Ui` (`mount_app`, `mount_app_scoped`, `close_app`, `on_event`, `on_coalesced_event`, `on_unit_event`, `every`, `after`, and `StatusPanel`), `Wow.Security` (`C_RestrictedActions.InCombatLockdown`, Midnight `issecretvalue`/`canaccessvalue`/`issecrettable` predicates, explicit `unwrap_accessible_*` checks), and `Wow.Errors` (addon namespace and source-mapped `guard_call`).
- **Flavor gating & security boundaries:** `Wow.Retail` (`@when "lua && wow-retail"`) and `Wow.Forever` (`@when "lua && wow-forever"`) fail predictably when imported on the wrong flavor or on `lua/love`. `flick/lua` explicitly refuses Blizzard restricted-environment snippet APIs (`SecureHandlerExecute`, `SecureHandlerWrapScript`, `RegisterStateDriver`, `RestrictedEnvironment`, etc.) with `P012`: ordinary generated Flick Lua is never accepted as a secure restricted snippet.
- **`SavedVariables` schema & migrations (`Wow.SavedVars`):** Persists only explicit plain-data `SavedValue` trees (`SavedNull`, `SavedBool`, `SavedInt`, `SavedFloat`, `SavedString`, `SavedList`, `SavedObject`) with integer `schema_version` step migrations (`load_and_migrate`, `save_versioned`). The boundary validator rejects closures, userdata, threads, non-finite floats, cyclic tables, metatables, Midnight secret values/tables, and private Flick `_tag` / `$` dictionary layouts.
- **`.toc` layout and no-debug source maps:** On `lua/wow-retail` and `lua/wow-forever`, `flick/lua` reads `[target.lua]` addon options (`addon-name`, `addon-title`, `addon-notes`, `addon-author`, `addon-version`, `saved-variables`, `saved-variables-per-character`, `dependencies`, `optional-deps`, `addon-assets`) and emits `<AddonName>.toc` (pinned `## Interface:`, `SavedVariables`, `.xml` assets, provenance headers, and deterministic Lua chunk order) alongside `_flick/sourcemap.lua` (which embeds compact chunk-to-Flick line maps and `ns.__flick_source_map.pcall`/`rewrite` using only portable Lua 5.1 globals — zero `require`, `loadfile`, `io`, or `debug.getinfo`).
- **Loadable settings/status & MVU UI addon fixture (`examples/wow-status-addon/`):** `node examples/wow-status-addon/verify.mjs` audits `packages/wow/api-snapshot.json` against `wow-retail.txt` and `wow-forever.txt`, builds the addon for both `lua/wow-retail` (`120105`) and `lua/wow-forever` (`16001`), runs `luac -p` over every `.toc` chunk, exercises v1 -> v2 `SavedVariables` migration, simulated `/reload`, 10x repeated feature toggles, `Scope` cleanup, reentrant event dispatch, slash commands, combat lockdown & secret-value guards, unsafe `SavedVariables` rejection, embedded no-debug source-mapped errors, portable MVU counter & keyed-list UI frame assertions (`wow_sim.lua`), `#842` idle/burst/reentrancy/pool/secret/protected-action benchmarks (`wow_perf_sim.lua`), **headless [`bondiano/wow-ui-sim`](https://github.com/bondiano/wow-ui-sim) execution** (`wow-sim run-tests FlickStatus` + `wow-sim dump-tree --filter Flick` across both Retail and Forever), and negative wrong-flavor, `Mvu.Web` source-location refusal, and restricted-snippet checks. Neither `wow_sim.lua` nor `wow-ui-sim` (`rilua`) substitutes for a proprietary Blizzard C++ WoW client binary, which remains listed under release blockers above.

## Portable MVU UI (`packages/ui`) and World of Warcraft frame host (`Wow.Ui`, #18)

Russian reference: [`docs/ru/wow-ui.md`](../ru/wow-ui.md).

[`packages/ui/`](../../packages/ui/) (`portable-ui` `0.1.0`) defines a backend-agnostic Model-View-Update core (`Mvu`, `Mvu.Style`, `Mvu.Store`, `Mvu.Sub`, `Mvu.Tree`, `Mvu.Reconcile`, `Mvu.Host`, `Mvu.TestHost`, and `@when "js"` `Mvu.Web`), and [`packages/wow/`](../../packages/wow/) (`Wow.Widgets`, `Wow.UiHost`, `Wow.Ui`) mounts portable trees onto World of Warcraft widgets:

| Portable construct | WoW widget / API mapping | Update & unmount behavior |
| - | - | - |
| `Mvu.stack` / `Mvu.row` | Container `Frame` (`DirectionColumn` / `DirectionRow`) | Anchors visible children sequentially via `SetPoint` using `LayoutProps` (`Space` -> `0/4/8/12/16/24` px `gap` & `padding`, `Size` -> `Auto`/`SizePx`/`SizeFill`, `Align` -> `TOPLEFT`/`TOP`/`LEFT`/`TOPRIGHT`/`BOTTOMLEFT`). |
| `Mvu.text` / `Mvu.styled_text` | Container `Frame` + `FontString` | Writes strings through `Wow.Batch.write_text_if_changed` (skipping unchanged holes), maps `FontToken` to `GameFontNormal*` / `GameFontHighlight`, and maps `ColorToken` to `SetTextColor(r, g, b, a)`. |
| `Mvu.button` / `Mvu.button_text` | `Button` (`RegisterForClicks("AnyUp")`) | Updates label, `SetEnabled`, and `SetNormalFontObject`; updates handler closures in place without redundant `SetScript("OnClick", …)` reattachment. |
| `Mvu.input` | `EditBox` (`SetAutoFocus(false)`, `ChatFontNormal`) | Forwards `OnTextChanged` only when `userInput == true` (so programmatic `SetText` never loops `update`) and binds `OnEnterPressed`. |
| `Mvu.scroll` | `ScrollFrame` + scroll-child `Frame` | Attaches content via `SetScrollChild`, syncs `SetVerticalScroll`, and dispatches `OnVerticalScroll` offsets. |
| `Mvu.image` | Container `Frame` + `Texture` (`ARTWORK`) | Stretches `Texture` across parent edges and updates `SetTexture` only when the asset path changes. |
| `Mvu.list` (keyed rows) | Container `Frame` + pooled row `Frame`s | Reconciles `KeyedRow` entries right-to-left by string `key`: reordering reuses the exact pooled row `Frame` handles; removing a row calls `Hide()`, `ClearAllPoints()`, `SetParent(nil)`, and returns the `Frame` to `row_pool` for subsequent insertions. |
| `Mvu.Web.*` (`@when "js"`) | Refused at compile time (`FLICK-P064`) | Reaching `Mvu.Web.div`, `Mvu.Web.raw_html`, or any other DOM construct on `lua/wow-retail` or `lua/wow-forever` fails `flick check` at the caller's exact `file:line:col` span. |

Lifecycle and performance contracts on WoW:

- **Bounded widget pooling (`Wow.Pool.FramePool`):** Because WoW frames cannot be garbage-collected once created, `Wow.UiHost` acquires and recycles containers, keyed rows, texts, buttons, inputs, scroll frames, and textures through capacity-bounded `FramePool` instances (`pool_capacity`).
- **Zero-handler unmount (`Wow.Ui.close_app` / `Scope` exit):** Closing a mounted root unsubscribes all `Mvu.Sub` handles (`Wow.Events` and `Wow.Timer`), disposes the `FrameScheduler` (`OnUpdate` cleared), clears `OnClick`, `OnTextChanged`, `OnEnterPressed`, and `OnVerticalScroll` on every child widget, hides and unanchors every frame, and returns them to their pools (`active_script_count == 0`).
- **Per-frame coalesced `commit` (`Wow.Batch.FrameScheduler` + `DirtyFlag`):** Bursts of structural mutations within a single frame arm `DirtyFlag` once and execute a single anchor-relayout pass on the next `OnUpdate` tick, immediately disarming `OnUpdate` afterward so idle roots incur zero per-frame Lua callbacks.
- **Headless `bondiano/wow-ui-sim` verification (`tools/wow-sim/`):** `just setup-wow-sim` builds pinned headless `wow-sim` binaries (`client-retail` and `client-wowforever`) and syncs Blizzard UI and DB2 caches; `just lua-wow` runs `wow-sim run-tests FlickStatus` (`4/4` tests including async `OnUpdate` flush) and `wow-sim dump-tree --filter Flick` across both `wow-retail` (`120105`) and `wow-forever` (`16001`).

## The synchronous WoW slice

An addon's code runs inside host callbacks (file load, `ADDON_LOADED`,
events and timers), and each callback runs to completion. Proved-synchronous
cold tasks (`task { … }` / `await`), services, layers, scopes, `try … with`,
and synchronous foreign calls run to completion inside callbacks on WoW. The
WoW profiles refuse reachable asynchronous suspension: an `await` whose task
may suspend, an `async` foreign function and the kernel bindings of the
standard library that suspend a fiber (`Effect.sleep`, `Effect.never`,
`Effect.yield_now`, the joins of `Fiber` and `Deferred.await`), each marked
`suspends` in `backends/lua/kernel.txt`. LÖVE has coroutines that yield across
`pcall`, so its profile keeps suspension open for asynchronous host integration.

## What `check-target` refuses

The component's `check-target` walks the IR from each entry's `main`, test
root and host export (or from a library's exports), following globals,
dictionaries and the superclasses and defaults of the instances it reaches,
and the eager values of each own module it reaches. `generate` emits what
the same walk reaches. A fact found in a built-in
module is reported at the own expression that reached it, with a note of
the global it went through. Every refusal is `P012`:

| Reached fact | Refused when |
| - | - |
| the environment `lua/<p>` | `p` is not a profile of the component |
| the dialect tag, `jit` or `ffi` | the host lacks it, or `jit`/`ffi` lacks the `luajit` dialect |
| a suspending `await`, an `async` foreign function or a suspending kernel binding | the profile has no suspension (WoW) |
| a `flick:` kernel binding (including `host` locale bindings `String.to_locale_upper`, `to_locale_lower`, `locale_compare`) | the Lua kernel does not implement it (`kernel.txt`), or the embedded host carries no OS/ICU locale |
| a module binding (`from "m"`) | the profile has no `require` (WoW), or `m` is `ffi` without `ffi` |
| a global binding (`from global "a.b"`) | the path is not in the profile's API snapshot, or its root (`bit`, `jit` on LÖVE) needs a tag that is off |

The component declares the descriptor capability `flick.check-target`
(version `0.1.0`), so `flick check` and the editor run its `check-target`
for every project, not only for one with foreign items. In `flick check` the
request carries the project's modules without the built-in bodies, so
built-in facts are found by `flick build`, which still refuses before
writing anything. Inline Lua code is not parsed yet.

## Semantic conformance (`just lua-conformance`)

`just lua-conformance` runs the independent semantic conformance harness in
[`backends/lua/conformance/`](../../backends/lua/conformance/) (plus its unit
tests in `lib.test.mjs`) across BOTH `--profile debug` and `--profile release`
on Lua 5.1.5, LuaJIT 2.1 (JIT on and `-joff`), headless LÖVE 11.5, and WoW
`luac -p` + Lua 5.1 loader:

- **Independent expected-value and trace verification:** Every runtime case is
  checked against independently authored expectations (`expected`,
  `expected.love`, `error`) AND for `debug == release` equivalence. Two
  equally wrong debug/release outputs are explicitly rejected.
- **Dynamic-input controls:** Runtime fixtures (`dynamic_kernel`, `abi_staged`,
  `effects_resources`, `host_observations`) receive host-supplied dynamic inputs
  from `post.lua` through `@export` wrappers so release constant-folding cannot
  eliminate the tested runtime paths.
- **Negative and declined cases:** Covers both runtime failure paths
  (`neg_runtime_defect` verifying non-zero `Flick.Defect.defect` termination and
  `neg_callback_error` verifying source-mapped `src/App.fl:18` callback errors)
  and compile-time `check-target`/ABI refusals (`wow_require_refused`,
  `wow_suspend_refused`, `unknown_global_refused`, `wow_luajit_dialect_refused`
  expecting `P012`, and `abi_record_boundary_refused` expecting `F013` with zero
  emitted chunks).

Results of 2026-11-30 on revision `bcc88f5f2`: **76 of 76** conformance checks
passed (plus 5/5 harness unit tests), with `target/lua-conformance/report.json`
visibly recording `wow-retail-live` and `wow-forever-live` as missing hosts that
block production support claims.

## Reproducible WoW/LÖVE performance gates (`just lua-bench`)

`just lua-bench` runs the reproducible benchmark harness in
[`tools/perf/lua/`](../../tools/perf/lua/) comparing **Flick reference
(`debug`)**, **Flick optimized (`release`)**, and **equivalent handwritten Lua**
using equal algorithms, lifetimes, and verified equal-work checksums/traces:

- **Reproducibility metadata:** Records `git_rev`, compiler binary version,
  pinned `flick/lua@0.1.0` component SHA-256 and byte size, exact host runtime
  versions (`Lua 5.1.5`, `LuaJIT 2.1.1785763465`, `LOVE 11.5`, `node`), CPU/OS
  hardware, JIT mode, warmup/repetition counts, and GC mode.
- **Strictly separated metrics:** Measures cold/warm compile time, cold/warm
  startup, emitted byte sizes, `luac -p -l` static `NEWTABLE`/`CLOSURE`/`CALL`
  counts, **allocated bytes in a dedicated `collectgarbage("stop")` window**
  (never substituting post-GC retained heap delta for allocation traffic),
  post-full-GC retained heap delta, normal-GC callback/frame `p50`/`p95`/`p99`
  and IQR/CV noise, and separate `debug.sethook` profiler overhead.
- **Counted zero-allocation and host-scene workloads:**
  - `zero_alloc_numeric` (30,000-step single-argument packed numeric/dispatch
    kernel): **0 bytes allocated** (GC-stopped audit) across `flick_debug`,
    `flick_release`, and `handwritten_lua` on Lua 5.1.5, LuaJIT on/off, and
    headless LÖVE 11.5.
  - `sync_handler_loop` (1,500 nested `provide` + `try` iterations): **0
    coroutines allocated** (proved-sync lowering), while honestly exposing
    pre-optimizer closure/frame allocation traffic (`3.41 MB` allocated vs `0 B`
    retained heap delta on Lua 5.1.5).
  - `wow_event_burst` (1,000 aura/spawn events + 4 reload cycles + separated UI
    submission): guards `C_AddOnProfiler.MeasureCall` strictly behind capability
    detection and emits `luac -p`-checked `FlickBench` addons under
    `target/lua-bench/wow-addon/`.
  - `love_scene_render` (40 frames × 48 entities + mid-run scene reloads +
    separated alpha/state-sensitive render submission): exercises real headless
    LÖVE 11.5, reads `love.graphics.getStats(reused)` before present with **0
    bytes measurement-table churn**, and labels render timings strictly as
    `cpu_submission_only` (`gpu_duration_ms: null`, never mislabeled as GPU
    duration).

Recorded baseline (`tools/perf/lua/baseline.json`, AMD Ryzen 9 9950X3D,
2026-11-30, rev `bcc88f5f2`) and ratcheted budgets (`tools/perf/lua/budgets.json`,
enforced by `node tools/perf/ratchet.mjs <base>`):

| Metric | Recorded baseline | Ratcheted budget |
| - | -: | -: |
| `lua.zero_alloc_numeric.release.alloc_bytes` | `0` bytes | `0` bytes (±0%) |
| `lua.zero_alloc_numeric.release.app_bytes` | `834` bytes | `1000` bytes (±15%) |
| `lua.zero_alloc_numeric.release.lua51.p50_ms` | `49.23` ms | `65` ms (±35%) |
| `lua.zero_alloc_numeric.release.luajit_on.p50_ms` | `4.72` ms | `8` ms (±35%) |
| `lua.zero_alloc_numeric.release.luajit_off.p50_ms` | `28.20` ms | `40` ms (±35%) |
| `lua.sync_handler_loop.release.coroutines` | `0` coroutines | `0` coroutines (±0%) |
| `lua.sync_handler_loop.release.lua51.p50_ms` | `6.04` ms | `12` ms (±35%) |
| `lua.wow_event_burst.release.lua51.sim_p50_ms` | `45.06` ms | `55` ms (±35%) |
| `lua.wow_event_burst.release.lua51.ui_p50_ms` | `1.84` ms | `2.5` ms (±35%) |
| `lua.love_scene_render.release.love.sim_p50_ms` | `18.39` ms | `32` ms (±35%) |
| `lua.love_scene_render.release.love.render_submit_p50_ms` | `1.55` ms | `3.5` ms (±35%) |
| `lua.love_scene_render.love.getstats_alloc_bytes` | `0` bytes | `0` bytes (±0%) |

Missing actual host runs (`wow-retail-live`, `wow-forever-live`, and
`love-11.5-windowed-gpu`) remain visibly recorded with
`production_support_claim_blocked: true` in both conformance and benchmark
reports.

### Reference model and Lean impact

The semantic conformance harness (`backends/lua/conformance/`) and performance
gate (`tools/perf/lua/`) verify and measure the existing Lua lowering against
Flick's documented semantic contract without modifying typing, effects, regions,
or execution semantics; `flick-model` and `formal/` are unaffected.


---

## LÖVE 11.5 dense buffers, batching, resource caches, and `ByteData` FFI (#841)

`packages/love` provides explicit opt-in high-density simulation and rendering helpers (`just lua-love` runs `backends/lua/fixtures/love_buffers_batch_bench.mjs`):

- **Portable dense simulation buffers (`Love.Buffer`, `@when "lua && love"`):**
  - `DenseBuffer a` (AoS) and `Soa2D` (SoA over six 1-based contiguous Lua numeric arrays) enforce checked bounds (`IndexOutOfBounds`), capacity caps (`NegativeCapacity`, `CapacityExceeded`), explicit cloning (`clone_dense`, `clone_soa2d` — no hidden aliasing), active-iteration mutation guards (`ConcurrentMutation`), and deterministic idempotent release (`BufferReleased`).
  - `soa_step_bounded` advances `N` bounded 2D entities with **0 bytes per-entity allocation** across Lua 5.1.5, LuaJIT (JIT-on and `-joff`), and LÖVE 11.5.
- **Opt-in LuaJIT `ffi` + `love.data.newByteData` buffers (`Love.FfiBuffer`, `@when "lua && love && ffi"`):**
  - `PackedSoa2D` allocates public LÖVE `ByteData` (`40` bytes/entity: 4 `double`s + 2 `int32_t`s) and casts `:getFFIPointer()` via LuaJIT `ffi` without touching private LÖVE C++ internals.
  - Strongly retains parent `ByteData` handles across capacity growth and full GC cycles, nulls raw pointers before `:release()`, and rejects compilation cleanly when `ffi = false` while leaving portable `Love.Buffer` usable.
- **Resource caches & hot-callback guards (`Love.Cache`):**
  - `ResourceCache a` stores one `Love.Resource.Shared a` reference per key and returns retained caller/scene-pool aliases (`get_or_load`, `acquire_in_pool`). `invalidate_key`, `clear_cache`, and `close_cache` drop only the cache's own reference, never prematurely releasing handles still held by live scenes.
  - `FrameGuard` (`WarnInHotCallbacks`, `ForbidInHotCallbacks`) diagnoses or rejects uncached heavy LÖVE constructors (`newImage`, `newQuad`, `newCanvas`, `newFont`, `newSpriteBatch`, `newMesh`, `newSource`, `newShader`, `newVideo`) in `love.update` / `love.draw` without auto-hoisting user code.
- **Persistent `SpriteBatch` / `Mesh` dirty invalidation & draw ordering (`Love.Batch`):**
  - `QuadAtlas`, `SpriteBatchBuffer`, and `MeshBuffer` retain `Shared Image` aliases and repopulate GPU/CPU vertices only when marked dirty.
  - `execute_ordered_pass` preserves exact submission order across sprites, alpha overlaps, colors, and blend modes by default; `execute_opt_in_reordered_pass` (`ReorderableSprite`) requires explicit caller opt-in to sort stably by `(z_layer, atlas_key, quad_id)`.

Measured on headless LÖVE 11.5 (`60` bounded physics steps per sample, `N = 64, 512, 2048`):

| Mode & Entity Count | `DenseBuffer` (AoS) | `Soa2D` (1-based Lua SoA) | `PackedSoa2D` (`ByteData` + `ffi`) |
| - | -: | -: | -: |
| **JIT-on**, `N = 64` | `0.85 ms` (`1,491 KB` alloc) | `0.033 ms` (`0 B`/entity) | `0.025 ms` (`0 B`/entity, `2.5 KB` `ByteData`) |
| **JIT-on**, `N = 512` | `6.18 ms` (`11,571 KB` alloc) | `0.134 ms` (`0 B`/entity) | `0.076 ms` (`0 B`/entity, `20.0 KB` `ByteData`) |
| **JIT-on**, `N = 2048` | `23.38 ms` (`46,143 KB` alloc, `528 KB` Lua) | `0.504 ms` (`0 B`/entity, `97 KB` Lua) | `0.249 ms` (`0 B`/entity, `0.6 KB` Lua + `80.0 KB` `ByteData`) |
| **JIT-off (`-joff`)**, `N = 2048` | `36.22 ms` (`46,143 KB` alloc) | `2.180 ms` (`0 B`/entity) | `12.21 ms` (`0 B`/entity — interpreter cdata overhead) |
