// Host execution, reproducibility metadata, bytecode audit, cold startup, and
// WoW addon/capability-guard helpers for tools/perf/lua (#840).
import { createHash } from "node:crypto";
import { cpSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { arch, cpus, platform, release, totalmem } from "node:os";
import { join, resolve } from "node:path";
import { runProcess } from "../../../backends/lua/conformance/lib.mjs";
import { parseLuacStats, round, summarizeSamples } from "./stats.mjs";

export const HEADLESS_ENV = {
  ...process.env,
  SDL_VIDEODRIVER: "dummy",
  SDL_AUDIODRIVER: "dummy",
  ALSOFT_DRIVERS: "null",
};

export function collectMetadata({ root, flick, luaDir, versions, settings }) {
  const gitRev = runProcess("git", ["rev-parse", "HEAD"], { cwd: root }).stdout.trim();
  const gitDirty = runProcess("git", ["status", "--porcelain"], { cwd: root }).stdout.trim().length > 0;
  const flickVer = runProcess(flick, ["--version"], { cwd: root }).stdout.trim().split("\n")[0];
  const compPath = join(luaDir, "package/component.wasm");
  const compBytes = readFileSync(compPath);
  const compSha = createHash("sha256").update(compBytes).digest("hex");
  const cpuList = cpus();
  return {
    recorded_at: new Date().toISOString(),
    git_rev: gitRev,
    git_dirty: gitDirty,
    compiler: { binary: flickVer, rust_profile: "e2e" },
    component: {
      id: "flick/lua",
      version: "0.1.0",
      sha256: compSha,
      bytes: compBytes.length,
    },
    runtimes: { ...versions, node: process.versions.node },
    hardware: {
      os: `${platform()} ${release()}`,
      arch: arch(),
      cpu_model: cpuList[0]?.model ?? "unknown",
      cpu_cores: cpuList.length,
      total_mem_mib: Math.round(totalmem() / (1024 * 1024)),
    },
    settings,
  };
}

export function measureBytecodeAndSize(luacBin, distDir, chunks) {
  let totalBytes = 0;
  let kernelBytes = 0;
  let appBytes = 0;
  const totals = { instructions: 0, newtable: 0, closure: 0, call: 0, tailcall: 0 };
  const appStats = { instructions: 0, newtable: 0, closure: 0, call: 0, tailcall: 0 };
  for (const chunk of chunks) {
    const full = join(distDir, chunk);
    const sz = statSync(full).size;
    totalBytes += sz;
    const isKernel = chunk.startsWith("_flick/");
    if (isKernel) kernelBytes += sz;
    else appBytes += sz;
    const listed = runProcess(luacBin, ["-p", "-l", full]);
    if (listed.status !== 0) {
      throw new Error(`luac -p -l failed on ${chunk}: ${listed.stderr}`);
    }
    const parsed = parseLuacStats(listed.stdout);
    for (const k of Object.keys(totals)) {
      totals[k] += parsed[k];
      if (!isKernel) appStats[k] += parsed[k];
    }
  }
  return {
    chunk_count: chunks.length,
    total_bytes: totalBytes,
    kernel_bytes: kernelBytes,
    app_bytes: appBytes,
    static_bytecode_total: totals,
    static_bytecode_app: appStats,
  };
}

export function measureColdStartup(bins, hostKey, mode, entry, baseDir, outDir, runs = 5) {
  const bootScript = join(outDir, "cold_boot.lua");
  writeFileSync(
    bootScript,
    `local mode, entry, base = arg[1], arg[2], arg[3]
if mode == "handwritten" then
  assert(loadfile(entry))()
else
  local ns = {}
  local prefix = (base and base ~= "" and base ~= ".") and (base .. "/") or ""
  for p in io.lines(entry) do
    if p ~= "" then assert(loadfile(prefix .. p))(nil, ns) end
  end
end
`,
  );
  const samples = [];
  for (let i = 0; i < runs; i++) {
    const t0 = performance.now();
    let res;
    if (hostKey === "lua51") {
      res = runProcess(bins.lua51, [bootScript, mode, entry, baseDir]);
    } else if (hostKey === "luajit-on") {
      res = runProcess(bins.luajit, [bootScript, mode, entry, baseDir]);
    } else if (hostKey === "luajit-off") {
      res = runProcess(bins.luajit, ["-joff", bootScript, mode, entry, baseDir]);
    } else {
      throw new Error(`cold startup unsupported for ${hostKey}`);
    }
    const dt = performance.now() - t0;
    if (res.status !== 0) throw new Error(`cold startup failed on ${hostKey}: ${res.stderr}`);
    samples.push(dt);
  }
  return summarizeSamples(samples);
}

export function runLuaMeasure({ bins, hostKey, measureLua, args, loveDir }) {
  let res;
  if (hostKey === "lua51") {
    res = runProcess(bins.lua51, [measureLua, ...args]);
  } else if (hostKey === "luajit-on") {
    res = runProcess(bins.luajit, [measureLua, ...args]);
  } else if (hostKey === "luajit-off") {
    res = runProcess(bins.luajit, ["-joff", measureLua, ...args]);
  } else if (hostKey === "love-headless") {
    rmSync(loveDir, { recursive: true, force: true });
    mkdirSync(loveDir, { recursive: true });
    writeFileSync(join(loveDir, "conf.lua"), "function love.conf(t)\n  t.window = false\nend\n");
    const luaArgs = args.map((a) => JSON.stringify(String(a))).join(", ");
    writeFileSync(
      join(loveDir, "main.lua"),
      `local failed = false
function love.load()
  _G.__BENCH_ARGS = { ${luaArgs} }
  local ok, err = pcall(function()
    assert(loadfile(${JSON.stringify(resolve(measureLua))}))()
  end)
  if not ok then
    io.stderr:write(tostring(err), "\\n")
    failed = true
  end
end
function love.update()
  love.event.quit(failed and 1 or 0)
end
`,
    );
    res = runProcess(bins.love, [loveDir], { env: HEADLESS_ENV });
  } else {
    throw new Error(`unknown hostKey ${hostKey}`);
  }
  if (res.status !== 0) {
    throw new Error(`measure.lua failed on ${hostKey}: ${res.stderr}\n${res.stdout}`);
  }
  const line = res.stdout.split("\n").find((l) => l.startsWith("LUA_BENCH_JSON:"));
  if (!line) throw new Error(`measure.lua produced no JSON on ${hostKey}:\n${res.stdout}\n${res.stderr}`);
  return JSON.parse(line.slice("LUA_BENCH_JSON:".length));
}

export function verifyAddonProfilerGuard(bins, measureLua, handwrittenPath, outDir) {
  const probe = join(outDir, "wow_profiler_guard.lua");
  writeFileSync(
    probe,
    `local calls = 0
C_AddOnProfiler = {
  MeasureCall = function(fn, ...)
    calls = calls + 1
    return fn(...)
  end
}
_G.__BENCH_ARGS = { "wow_event_burst", "handwritten_lua", "handwritten", ${JSON.stringify(handwrittenPath)}, "100", "17", "1", "3", "." }
assert(loadfile(${JSON.stringify(measureLua)}))()
print("WOW_PROFILER_CALLS:" .. tostring(calls))
`,
  );
  const res = runProcess(bins.lua51, [probe]);
  if (res.status !== 0) throw new Error(`profiler guard check failed: ${res.stderr}`);
  const line = res.stdout.split("\n").find((l) => l.startsWith("LUA_BENCH_JSON:"));
  const callsLine = res.stdout.split("\n").find((l) => l.startsWith("WOW_PROFILER_CALLS:"));
  const parsed = JSON.parse(line.slice("LUA_BENCH_JSON:".length));
  const count = Number(callsLine?.split(":")[1] ?? 0);
  if (!parsed.addon_profiler_available || count !== 1) {
    throw new Error(`C_AddOnProfiler.MeasureCall guard mismatch: available=${parsed.addon_profiler_available}, calls=${count}`);
  }
  return {
    guarded_without_capability: true,
    invoked_with_capability: count === 1,
    synthetic_measured_ms: round(parsed.addon_profiler_measured_ms ?? 0),
    note: "Verified guard behavior on Lua 5.1 synthetic stub; no live WoW client ran",
  };
}

export function emitWowBenchAddon({ outDir, distDir, chunks, luacBin, luaDir }) {
  const results = {};
  for (const profile of ["wow-retail", "wow-forever"]) {
    const toml = readFileSync(join(luaDir, `profiles/${profile}.toml`), "utf8");
    const iface = /^interface = (\d+)$/m.exec(toml)?.[1] ?? "0";
    const build = /^build = "([^"]+)"$/m.exec(toml)?.[1] ?? "unknown";
    const addonDir = join(outDir, "wow-addon", profile, "FlickBench");
    rmSync(addonDir, { recursive: true, force: true });
    mkdirSync(addonDir, { recursive: true });
    cpSync(distDir, addonDir, { recursive: true });
    const driver = `local addonName, ns = ...
local frame = CreateFrame("Frame")
frame:RegisterEvent("ADDON_LOADED")
frame:SetScript("OnEvent", function(_, event, loaded)
  if loaded ~= addonName then return end
  local run = function()
    local sim = ns.exports.bench_wow_sim(1000, 17)
    local ui = ns.exports.bench_wow_ui(1000, 17)
    return sim, ui
  end
  if type(C_AddOnProfiler) == "table" and type(C_AddOnProfiler.MeasureCall) == "function" then
    C_AddOnProfiler.MeasureCall(run)
  else
    run()
  end
end)
`;
    writeFileSync(join(addonDir, "FlickBench.lua"), driver);
    const files = [...chunks, "FlickBench.lua"];
    writeFileSync(
      join(addonDir, "FlickBench.toc"),
      [
        `## Interface: ${iface}`,
        "## Title: Flick Lua Benchmark Addon (#840)",
        `## Notes: Generated for ${profile} ${build}; validated with luac -p, not executed on live WoW client`,
        ...files,
        "",
      ].join("\n"),
    );
    const parsed = runProcess(luacBin, ["-p", ...files], { cwd: addonDir });
    if (parsed.status !== 0) {
      throw new Error(`WoW bench addon ${profile} failed luac -p: ${parsed.stderr}`);
    }
    results[profile] = {
      interface: Number(iface),
      build,
      luac_valid: true,
      executed_on_live_client: false,
      status: "missing_host",
      blocks_production_claim: true,
    };
  }
  return results;
}
