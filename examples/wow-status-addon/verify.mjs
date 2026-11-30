// End-to-end verification harness for `packages/wow` and `examples/wow-status-addon`.
// Exercises:
//  1. `packages/wow/api-snapshot.json` provenance audit against `wow-retail.txt` & `wow-forever.txt`
//  2. Full `flick build` for both `lua/wow-retail` (120105) and `lua/wow-forever` (16001)
//  3. `luac -p` syntax validation of every `.toc` Lua chunk
//  4. Sandboxed PUC-Rio Lua 5.1.5 simulator (`wow_sim.lua`, stripped of io/os/debug/require/loadfile)
//  5. Negative compile/check tests (wrong flavor, wrong platform, restricted snippets, missing snapshot API)
//
// NOTE: This harness verifies behavior in PUC-Rio Lua 5.1.5 + `luac -p`.
// No live Blizzard WoW client binary runs on this Linux CI host.
//
// Usage: node examples/wow-status-addon/verify.mjs [FLICK_BIN]

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const addonDir = dirname(fileURLToPath(import.meta.url));
const root = resolve(addonDir, "../..");
const flick = process.argv[2] ? resolve(process.argv[2]) : (process.env.FLICK_BIN ? resolve(process.env.FLICK_BIN) : "flick");
const lua51 = process.env.LUA51 || "lua";
const luac = process.env.LUAC || "luac";
const outRoot = join(root, "target/wow-addon-verify");
const componentPath = join(root, "backends/lua/package/component.wasm");
const componentBytes = readFileSync(componentPath);
const componentSha = createHash("sha256").update(componentBytes).digest("hex");

function run(cmd, args, options = {}) {
  const res = spawnSync(cmd, args, { encoding: "utf8", timeout: 180_000, ...options });
  if (res.error) throw new Error(`${cmd}: ${res.error.message}`);
  return res;
}

const luaVer = `${run(lua51, ["-v"]).stdout}${run(lua51, ["-v"]).stderr}`.trim().split("\n")[0];
const luacVer = `${run(luac, ["-v"]).stdout}${run(luac, ["-v"]).stderr}`.trim().split("\n")[0];
assert.match(luaVer, /^Lua 5\.1\.5 /, `expected Lua 5.1.5, got ${luaVer}`);
assert.match(luacVer, /^Lua 5\.1\.5 /, `expected luac 5.1.5, got ${luacVer}`);

// 1. Provenance manifest audit
const manifest = JSON.parse(readFileSync(join(root, "packages/wow/api-snapshot.json"), "utf8"));
const retailApi = new Set(readFileSync(join(root, "backends/lua/profiles/api/wow-retail.txt"), "utf8").split("\n"));
const foreverApi = new Set(readFileSync(join(root, "backends/lua/profiles/api/wow-forever.txt"), "utf8").split("\n"));
for (const entry of manifest.bindings) {
  if (entry.kind !== "global") continue;
  if (entry.flavors.includes("wow-retail")) {
    assert.ok(retailApi.has(entry.symbol), `provenance mismatch: ${entry.symbol} missing in wow-retail.txt`);
  } else {
    assert.ok(!retailApi.has(entry.symbol), `provenance mismatch: ${entry.symbol} unexpectedly present in wow-retail.txt`);
  }
  if (entry.flavors.includes("wow-forever")) {
    assert.ok(foreverApi.has(entry.symbol), `provenance mismatch: ${entry.symbol} missing in wow-forever.txt`);
  } else {
    assert.ok(!foreverApi.has(entry.symbol), `provenance mismatch: ${entry.symbol} unexpectedly present in wow-forever.txt`);
  }
}
console.log(`PASS provenance audit (${manifest.bindings.length} curated bindings verified against wow-retail.txt & wow-forever.txt)`);

// Locate exact line of `Wow.Errors.raise_mapped "deliberate status fault"` in Main.fl
const mainSource = readFileSync(join(addonDir, "src/StatusAddon/Main.fl"), "utf8");
const faultLine = mainSource.split("\n").findIndex((l) => l.includes('Wow.Errors.raise_mapped "deliberate status fault"')) + 1;
assert.ok(faultLine > 0, "could not locate fault line in Main.fl");

rmSync(outRoot, { recursive: true, force: true });
mkdirSync(outRoot, { recursive: true });
const cacheDir = mkdtempSync(join(tmpdir(), "flick-wow-cache-"));
const baseEnv = {
  ...process.env,
  XDG_CACHE_HOME: cacheDir,
  FLICK_BACKENDS_PATH: process.env.FLICK_BACKENDS_PATH || join(root, "backends"),
  ...(process.env.FLICK_STD_PATH ? { FLICK_STD_PATH: process.env.FLICK_STD_PATH } : {}),
};

try {
  // 2-4. Build, luac -p, and run Lua 5.1.5 simulator for BOTH wow-retail and wow-forever
  for (const profile of ["wow-retail", "wow-forever"]) {
    const work = join(outRoot, profile);
    cpSync(addonDir, work, {
      recursive: true,
      filter: (p) => !p.includes("/dist") && !p.includes("/.flick"),
    });
    const toml = readFileSync(join(addonDir, "flick.toml"), "utf8")
      .replace('environment = "lua/wow-retail"', `environment = "lua/${profile}"`)
      .replace('../../packages/wow', join(root, "packages/wow"))
      .replace('../../backends/lua/package/component.wasm', componentPath)
      .replace(/sha256 = "[0-9a-f]{64}"/, `sha256 = "${componentSha}"`);
    writeFileSync(join(work, "flick.toml"), toml);

    const build = run(flick, ["build", "--offline"], { cwd: work, env: baseEnv });
    assert.equal(build.status, 0, `build failed on ${profile}:\n${build.stdout}\n${build.stderr}`);

    const dist = join(work, "dist");
    const toc = readFileSync(join(dist, "FlickStatus.toc"), "utf8");
    const luaChunks = toc
      .split("\n")
      .map((l) => l.trim())
      .filter((l) => l.endsWith(".lua"));
    assert.ok(luaChunks.length > 0, `${profile}: empty .toc chunk list`);

    const parsed = run(luac, ["-p", ...luaChunks], { cwd: dist });
    assert.equal(parsed.status, 0, `luac -p failed on ${profile}:\n${parsed.stderr}`);
    console.log(`PASS luac -p (${profile}, ${luaChunks.length} chunks)`);

    const sim = run(lua51, [join(addonDir, "wow_sim.lua"), dist, profile, String(faultLine)]);
    assert.equal(sim.status, 0, `wow_sim failed on ${profile}:\n${sim.stdout}\n${sim.stderr}`);
    process.stdout.write(sim.stdout);

    const perf = run(lua51, [join(addonDir, "wow_perf_sim.lua"), dist, profile]);
    assert.equal(perf.status, 0, `wow_perf_sim failed on ${profile}:\n${perf.stdout}\n${perf.stderr}`);
    process.stdout.write(perf.stdout);
  }

  // 5. Negative compile/check tests (wrong flavor, wrong platform, restricted snippet, unsupported API)
  const negativeCases = [
    {
      name: "retail_api_on_forever",
      env: "lua/wow-forever",
      code: `module Bad exposing (main)\nimport Wow.Retail\nmain : Unit ->{} Unit\nlet main () =\n  let _ = Wow.Retail.can_cursor_go_in_slot 1\n  ()\n`,
      needle: "Wow.Retail",
    },
    {
      name: "forever_api_on_retail",
      env: "lua/wow-retail",
      code: `module Bad exposing (main)\nimport Wow.Forever\nmain : Unit ->{} Unit\nlet main () =\n  let _ = Wow.Forever.should_show_keyring ()\n  ()\n`,
      needle: "Wow.Forever",
    },
    {
      name: "wow_package_on_love",
      env: "lua/love",
      code: `module Bad exposing (main)\nimport Wow.Frame\nmain : Unit ->{} Unit\nlet main () =\n  let _ = Wow.Frame.ui_parent ()\n  ()\n`,
      needle: "wow",
    },
    {
      name: "restricted_snippet_refused",
      env: "lua/wow-retail",
      code: `module Bad exposing (main)\nrun_sec : String ->{} Unit\nforeign run_sec from global "SecureHandlerExecute"\n  arity 1\nmain : Unit ->{} Unit\nlet main () = run_sec "return 1"\n`,
      needle: "restricted snippet",
    },
    {
      name: "io_open_refused_on_wow",
      env: "lua/wow-retail",
      code: `module Bad exposing (main)\nopen_it : String ->{} Unit\nforeign open_it from global "io.open"\n  arity 1\nmain : Unit ->{} Unit\nlet main () = open_it "x"\n`,
      needle: "not in the API snapshot",
    },
  ];

  for (const tc of negativeCases) {
    const dir = join(outRoot, "neg", tc.name);
    mkdirSync(join(dir, "src"), { recursive: true });
    writeFileSync(
      join(dir, "flick.toml"),
      `schema-version = 1\n[project]\nkind = "app"\nentry = "Bad"\n[dependencies]\nwow = { path = "${join(root, "packages/wow")}" }\n[build]\nenvironment = "${tc.env}"\n[build.backend]\nid = "flick/lua"\nversion = "0.1.0"\nsha256 = "${componentSha}"\ncomponent = "${componentPath}"\n`,
    );
    writeFileSync(join(dir, "src/Bad.fl"), tc.code);
    const res = run(flick, ["check", "--offline"], { cwd: dir, env: baseEnv });
    const combined = `${res.stdout}\n${res.stderr}`;
    assert.notEqual(res.status, 0, `expected failure for ${tc.name}, but check succeeded`);
    assert.ok(
      combined.toLowerCase().includes(tc.needle.toLowerCase()),
      `expected diagnostic containing "${tc.needle}" for ${tc.name}, got:\n${combined}`,
    );
    console.log(`PASS negative check (${tc.name})`);
  }

  console.log("NOTE: Verified in PUC-Rio Lua 5.1.5 simulator + luac -p; NO live Blizzard WoW client binary executed on this Linux host.");
} finally {
  rmSync(cacheDir, { recursive: true, force: true });
}
