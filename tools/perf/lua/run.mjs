// Reproducible WoW/LÖVE Lua performance benchmark harness (#840).
//
// Compares Flick reference (debug), Flick optimized (release), and equivalent
// handwritten Lua with equal algorithms, lifetimes, and verified equal-work
// checksums/traces across Lua 5.1.5, LuaJIT 2.1 (JIT on & -joff), and headless
// LÖVE 11.5 (with love.graphics.getStats(reused) zero-churn verification).
//
// usage: node tools/perf/lua/run.mjs [FLICK_BIN] [--record-baseline] [--no-budget]
import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { buildHostCoverage, resolveHosts, runProcess } from "../../../backends/lua/conformance/lib.mjs";
import {
  collectMetadata,
  emitWowBenchAddon,
  measureBytecodeAndSize,
  measureColdStartup,
  runLuaMeasure,
  verifyAddonProfilerGuard,
} from "./hosts.mjs";
import { evaluateLuaBudgets, formatCompactBaseline, round, summarizeSamples, verifyEqualWork } from "./stats.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../../..");
const luaDir = join(root, "backends/lua");
const out = join(root, "target/lua-bench");
const measureLua = join(here, "measure.lua");

const args = process.argv.slice(2);
const recordBaseline = args.includes("--record-baseline");
const skipBudget = args.includes("--no-budget");
const flickArg = args.find((a) => !a.startsWith("--"));
const flick = flickArg ? resolve(flickArg) : (process.env.FLICK_BIN ? resolve(process.env.FLICK_BIN) : "flick");

const { bins, versions } = resolveHosts(process.env);
rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });

const component = readFileSync(join(luaDir, "package/component.wasm"));
const componentSha = createHash("sha256").update(component).digest("hex");

const SETTINGS = {
  warmup_reps: 3,
  measured_reps: 15,
  cold_startup_runs: 5,
  gc_mode_latency: "normal",
  gc_mode_alloc_audit: "stopped_during_single_run",
  jit_modes: ["lua51", "luajit-on", "luajit-off", "love-headless"],
};

const WORKLOADS = [
  {
    name: "zero_alloc_numeric",
    kind: "zero-alloc-kernel",
    environment: "lua/love",
    work_n: 30000,
    seed: 1337,
    hosts: ["lua51", "luajit-on", "luajit-off", "love-headless"],
    assertZeroTempAllocHandwritten: true,
    assertZeroTempAllocRelease: true,
  },
  {
    name: "sync_handler_loop",
    kind: "proved-sync-kernel",
    environment: "lua/love",
    work_n: 1500,
    seed: 19,
    hosts: ["lua51", "luajit-on", "luajit-off"],
    assertZeroCoroutines: true,
  },
  {
    name: "wow_event_burst",
    kind: "wow-addon-scene",
    environment: "lua/wow-retail",
    work_n: 1000,
    seed: 17,
    hosts: ["lua51", "luajit-on", "luajit-off"],
    emitWowAddon: true,
  },
  {
    name: "love_scene_render",
    kind: "love-game-scene",
    environment: "lua/love",
    work_n: 40,
    seed: 23,
    hosts: ["lua51", "luajit-on", "luajit-off", "love-headless"],
  },
];

function makeToml(environment) {
  return `schema-version = 1\n[project]\nkind = "app"\nentry = "App"\n\n[build]\nenvironment = "${environment}"\n\n[build.backend]\nid = "flick/lua"\nversion = "0.1.0"\nsha256 = "${componentSha}"\ncomponent = "backend.wasm"\n`;
}

function buildTimed(workload, mode) {
  const project = join(out, "builds", workload.name, mode);
  const freshCache = join(out, "cache", `${workload.name}-${mode}`);
  mkdirSync(project, { recursive: true });
  mkdirSync(freshCache, { recursive: true });
  cpSync(join(here, "workloads", workload.name, "src"), join(project, "src"), { recursive: true });
  writeFileSync(join(project, "flick.toml"), makeToml(workload.environment));
  writeFileSync(join(project, "backend.wasm"), component);
  const env = {
    ...process.env,
    FLICK_BACKENDS_PATH: process.env.FLICK_BACKENDS_PATH || join(root, "backends"),
    ...(process.env.FLICK_STD_PATH ? { FLICK_STD_PATH: process.env.FLICK_STD_PATH } : {}),
    XDG_CACHE_HOME: freshCache,
  };
  const cmd = ["build", "--offline", "--profile", mode, "--color", "never"];
  const t0 = performance.now();
  const cold = runProcess(flick, cmd, { cwd: project, env, timeout: 600_000 });
  const coldMs = performance.now() - t0;
  if (cold.status !== 0) {
    throw new Error(`build failed for ${workload.name} (${mode}):\n${cold.stdout}${cold.stderr}`);
  }
  const t1 = performance.now();
  const warm = runProcess(flick, cmd, { cwd: project, env, timeout: 600_000 });
  const warmMs = performance.now() - t1;
  if (warm.status !== 0) {
    throw new Error(`warm build failed for ${workload.name} (${mode}):\n${warm.stdout}${warm.stderr}`);
  }
  const dist = join(project, "dist");
  const chunks = readFileSync(join(dist, "chunks.txt"), "utf8").split("\n").filter(Boolean);
  const sizeAndBytecode = measureBytecodeAndSize(bins.luac, dist, chunks);
  return {
    dist,
    chunksFile: join(dist, "chunks.txt"),
    chunks,
    cold_compile_ms: round(coldMs, 2),
    warm_compile_ms: round(warmMs, 2),
    ...sizeAndBytecode,
  };
}

const metadata = collectMetadata({ root, flick, luaDir, versions, settings: SETTINGS });
const workloadReports = {};
const gateErrors = [];
let wowAddonStatus = null;

for (const w of WORKLOADS) {
  const debugBuild = buildTimed(w, "debug");
  const releaseBuild = buildTimed(w, "release");
  const handwrittenPath = join(here, "workloads", w.name, "handwritten.lua");
  const hwBytecode = measureBytecodeAndSize(bins.luac, dirname(handwrittenPath), ["handwritten.lua"]);

  if (w.emitWowAddon) {
    wowAddonStatus = emitWowBenchAddon({
      outDir: out,
      distDir: releaseBuild.dist,
      chunks: releaseBuild.chunks,
      luacBin: bins.luac,
      luaDir,
    });
  }

  const implSpecs = [
    { impl: "flick_debug", mode: "chunks", entry: debugBuild.chunksFile, baseDir: debugBuild.dist },
    { impl: "flick_release", mode: "chunks", entry: releaseBuild.chunksFile, baseDir: releaseBuild.dist },
    { impl: "handwritten_lua", mode: "handwritten", entry: handwrittenPath, baseDir: "." },
  ];

  const byHost = {};
  const equalWorkPool = [];

  for (const hostKey of w.hosts) {
    const implResults = {};
    for (const spec of implSpecs) {
      const raw = runLuaMeasure({
        bins,
        hostKey,
        measureLua,
        args: [
          w.name,
          spec.impl,
          spec.mode,
          spec.entry,
          String(w.work_n),
          String(w.seed),
          String(SETTINGS.warmup_reps),
          String(SETTINGS.measured_reps),
          spec.baseDir,
        ],
        loveDir: join(out, "love-tmp", `${w.name}-${spec.impl}`),
      });

      const simStats = summarizeSamples(raw.sim_samples_ms);
      const renderStats = raw.render_submit_samples_ms ? summarizeSamples(raw.render_submit_samples_ms) : null;
      const totalUninstMs = simStats.p50_ms + (renderStats ? renderStats.p50_ms : 0);
      const profilerOverheadMs = round(Math.max(0, raw.profiler_hook_ms - totalUninstMs));
      const coldStartup =
        hostKey === "love-headless"
          ? null
          : measureColdStartup(bins, hostKey, spec.mode, spec.entry, spec.baseDir, out, SETTINGS.cold_startup_runs);

      const entryReport = {
        jit_on: raw.jit_on,
        checksum: raw.checksum,
        trace_digest: raw.trace_digest,
        cold_startup_p50_ms: coldStartup ? coldStartup.p50_ms : null,
        warm_load_ms: round(raw.warm_load_ms),
        warm_reload_ms: round(raw.warm_reload_ms),
        sim_latency: simStats,
        render_submit_latency: renderStats
          ? { ...renderStats, timing_scope: "cpu_submission_only", gpu_duration_ms: null }
          : null,
        memory: {
          allocated_bytes_gc_stopped: raw.allocated_bytes,
          retained_heap_delta_bytes: raw.retained_heap_delta_bytes,
          gc_before_kb: raw.gc_before_kb,
          gc_after_normal_kb: raw.gc_after_normal_kb,
          gc_pause_ms: round(raw.gc_pause_ms),
          coroutines_created: raw.coroutines_created,
        },
        profiler: {
          dynamic_call_count: raw.dynamic_call_count,
          hook_pass_ms: round(raw.profiler_hook_ms),
          profiler_overhead_ms: profilerOverheadMs,
          addon_profiler_available: raw.addon_profiler_available,
          addon_profiler_measured_ms: raw.addon_profiler_measured_ms,
        },
        love_graphics_stats: raw.love_graphics_stats,
      };
      implResults[spec.impl] = entryReport;
      equalWorkPool.push({ impl: `${hostKey}:${spec.impl}`, checksum: raw.checksum, trace_digest: raw.trace_digest });

      if (w.assertZeroCoroutines && raw.coroutines_created !== 0) {
        gateErrors.push(`${w.name}/${hostKey}/${spec.impl}: allocated ${raw.coroutines_created} coroutines (expected 0)`);
      }
      if (w.assertZeroTempAllocHandwritten && spec.impl === "handwritten_lua" && raw.allocated_bytes !== 0) {
        gateErrors.push(`${w.name}/${hostKey}/handwritten_lua: allocated ${raw.allocated_bytes} bytes (expected 0)`);
      }
      if (w.assertZeroTempAllocRelease && spec.impl === "flick_release" && raw.allocated_bytes !== 0) {
        gateErrors.push(`${w.name}/${hostKey}/flick_release: allocated ${raw.allocated_bytes} bytes (expected 0)`);
      }
      if (raw.love_graphics_stats && raw.love_graphics_stats.reused_table_alloc_bytes !== 0) {
        gateErrors.push(
          `${w.name}/${hostKey}/${spec.impl}: love.graphics.getStats(reused) allocated ${raw.love_graphics_stats.reused_table_alloc_bytes} bytes`,
        );
      }
    }
    byHost[hostKey] = implResults;
  }

  const eq = verifyEqualWork(w.name, equalWorkPool);
  if (!eq.ok) gateErrors.push(...eq.mismatches);

  workloadReports[w.name] = {
    kind: w.kind,
    environment: w.environment,
    work_n: w.work_n,
    seed: w.seed,
    equal_work: eq,
    build: {
      flick_debug: {
        cold_compile_ms: debugBuild.cold_compile_ms,
        warm_compile_ms: debugBuild.warm_compile_ms,
        total_bytes: debugBuild.total_bytes,
        app_bytes: debugBuild.app_bytes,
        chunk_count: debugBuild.chunk_count,
        static_bytecode_app: debugBuild.static_bytecode_app,
      },
      flick_release: {
        cold_compile_ms: releaseBuild.cold_compile_ms,
        warm_compile_ms: releaseBuild.warm_compile_ms,
        total_bytes: releaseBuild.total_bytes,
        app_bytes: releaseBuild.app_bytes,
        chunk_count: releaseBuild.chunk_count,
        static_bytecode_app: releaseBuild.static_bytecode_app,
      },
      handwritten_lua: {
        total_bytes: hwBytecode.total_bytes,
        static_bytecode_app: hwBytecode.static_bytecode_app,
      },
    },
    hosts: byHost,
  };
}

const profilerGuard = verifyAddonProfilerGuard(
  bins,
  measureLua,
  join(here, "workloads/wow_event_burst/handwritten.lua"),
  out,
);

const hostCoverage = buildHostCoverage(versions);
hostCoverage.hosts["love-11.5-windowed-gpu"] = {
  executed: false,
  status: "missing_host",
  blocks_production_claim: true,
  note: "Headless LÖVE 11.5 ran with t.window=false (graphics_active=false); real GPU duration requires windowed OpenGL host",
};
hostCoverage.blocking_missing_hosts.push("love-11.5-windowed-gpu");

// Extract tracked ratcheted metrics from the measured report.
const trackedMetrics = {
  "lua.zero_alloc_numeric.release.alloc_bytes":
    workloadReports.zero_alloc_numeric.hosts.lua51.flick_release.memory.allocated_bytes_gc_stopped,
  "lua.zero_alloc_numeric.release.app_bytes": workloadReports.zero_alloc_numeric.build.flick_release.app_bytes,
  "lua.zero_alloc_numeric.release.lua51.p50_ms":
    workloadReports.zero_alloc_numeric.hosts.lua51.flick_release.sim_latency.p50_ms,
  "lua.zero_alloc_numeric.release.luajit_on.p50_ms":
    workloadReports.zero_alloc_numeric.hosts["luajit-on"].flick_release.sim_latency.p50_ms,
  "lua.zero_alloc_numeric.release.luajit_off.p50_ms":
    workloadReports.zero_alloc_numeric.hosts["luajit-off"].flick_release.sim_latency.p50_ms,
  "lua.sync_handler_loop.release.coroutines":
    workloadReports.sync_handler_loop.hosts.lua51.flick_release.memory.coroutines_created,
  "lua.sync_handler_loop.release.lua51.p50_ms":
    workloadReports.sync_handler_loop.hosts.lua51.flick_release.sim_latency.p50_ms,
  "lua.wow_event_burst.release.lua51.sim_p50_ms":
    workloadReports.wow_event_burst.hosts.lua51.flick_release.sim_latency.p50_ms,
  "lua.wow_event_burst.release.lua51.ui_p50_ms":
    workloadReports.wow_event_burst.hosts.lua51.flick_release.render_submit_latency.p50_ms,
  "lua.love_scene_render.release.love.sim_p50_ms":
    workloadReports.love_scene_render.hosts["love-headless"].flick_release.sim_latency.p50_ms,
  "lua.love_scene_render.release.love.render_submit_p50_ms":
    workloadReports.love_scene_render.hosts["love-headless"].flick_release.render_submit_latency.p50_ms,
  "lua.love_scene_render.love.getstats_alloc_bytes":
    workloadReports.love_scene_render.hosts["love-headless"].flick_release.love_graphics_stats.reused_table_alloc_bytes,
};

const budgetsPath = join(here, "budgets.json");
let budgetEval = { rows: [], errors: [], notes: [] };
if (!skipBudget && existsSync(budgetsPath)) {
  const budgets = JSON.parse(readFileSync(budgetsPath, "utf8"));
  budgetEval = evaluateLuaBudgets(trackedMetrics, budgets, metadata.hardware.cpu_model);
  gateErrors.push(...budgetEval.errors);
}

const fullReport = {
  metadata,
  host_coverage: hostCoverage,
  wow_addon_packages: wowAddonStatus,
  wow_profiler_guard: profilerGuard,
  tracked_metrics: trackedMetrics,
  budgets: budgetEval,
  workloads: workloadReports,
  errors: gateErrors,
};

writeFileSync(join(out, "report.json"), `${JSON.stringify(fullReport, null, 2)}\n`);
if (recordBaseline) {
  const compactWorkloads = Object.fromEntries(
    Object.entries(workloadReports).map(([name, w]) => [
      name,
      {
        kind: w.kind,
        work_n: w.work_n,
        equal_work: { ok: w.equal_work.ok, checksum: w.equal_work.checksum, trace_digest: w.equal_work.trace_digest },
        build: {
          release_app_bytes: w.build.flick_release.app_bytes,
          release_total_bytes: w.build.flick_release.total_bytes,
          cold_compile_ms: w.build.flick_release.cold_compile_ms,
          warm_compile_ms: w.build.flick_release.warm_compile_ms,
          app_bytecode: w.build.flick_release.static_bytecode_app,
          handwritten_bytes: w.build.handwritten_lua.total_bytes,
        },
        hosts: Object.fromEntries(
          Object.entries(w.hosts).map(([h, impls]) => [
            h,
            Object.fromEntries(
              Object.entries(impls).map(([im, m]) => [
                im,
                {
                  sim_p50_p95_p99_ms: [m.sim_latency.p50_ms, m.sim_latency.p95_ms, m.sim_latency.p99_ms],
                  sim_iqr_ms: m.sim_latency.iqr_ms,
                  render_p50_ms: m.render_submit_latency?.p50_ms ?? null,
                  alloc_bytes: m.memory.allocated_bytes_gc_stopped,
                  retained_delta_bytes: m.memory.retained_heap_delta_bytes,
                  coroutines: m.memory.coroutines_created,
                  profiler_overhead_ms: m.profiler.profiler_overhead_ms,
                  love_stats_alloc_bytes: m.love_graphics_stats?.reused_table_alloc_bytes ?? null,
                },
              ]),
            ),
          ]),
        ),
      },
    ]),
  );
  const compact = {
    metadata,
    host_coverage: hostCoverage,
    wow_addon_packages: wowAddonStatus,
    wow_profiler_guard: profilerGuard,
    tracked_metrics: trackedMetrics,
    workloads: compactWorkloads,
  };
  writeFileSync(join(here, "baseline.json"), formatCompactBaseline(compact));
  console.log(`wrote recorded baseline to ${join(here, "baseline.json")}`);
}

console.log(`Lua benchmark report (${metadata.git_rev.slice(0, 9)}, ${metadata.hardware.cpu_model})`);
console.log(`hosts: ${Object.values(versions).join("; ")}`);
console.log("");
console.log("| workload | host | impl | sim p50/p95/p99 (ms) | render/UI p50 (ms) | alloc B (GC off) | retained ΔB | co | eq |");
console.log("| - | - | - | -: | -: | -: | -: | -: | - |");
for (const [wName, wData] of Object.entries(workloadReports)) {
  for (const [hName, impls] of Object.entries(wData.hosts)) {
    for (const [iName, m] of Object.entries(impls)) {
      const s = m.sim_latency;
      const r = m.render_submit_latency;
      console.log(
        `| ${wName} | ${hName} | ${iName} | ${s.p50_ms}/${s.p95_ms}/${s.p99_ms} (IQR ${s.iqr_ms}) | ${r ? r.p50_ms : "—"} | ${m.memory.allocated_bytes_gc_stopped} | ${m.memory.retained_heap_delta_bytes} | ${m.memory.coroutines_created} | ${wData.equal_work.ok ? "ok" : "FAIL"} |`,
      );
    }
  }
}
console.log("");
console.log(`production_support_claim_blocked: ${hostCoverage.production_support_claim_blocked}`);
console.log(`blocking_missing_hosts: ${hostCoverage.blocking_missing_hosts.join(", ")}`);
for (const n of budgetEval.notes) console.log(`note: ${n}`);
for (const e of gateErrors) console.error(`error: ${e}`);
if (gateErrors.length > 0) process.exit(1);
