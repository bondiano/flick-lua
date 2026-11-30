// End-to-end acceptance verifier for Issue #835:
// - Builds `examples/love-arcade` twice (clean cache between builds) and verifies
//   byte-identical deterministic `.love` archive SHA-256, root `main.lua`, sorted
//   ZIP entries, fixed MS-DOS timestamps, and case-preserved asset paths.
// - Runs the built game on real LÖVE 11.5 headlessly from BOTH the output
//   directory and the `.love` archive, with both JIT-on and JIT-off.
// - Verifies title -> play -> movement/collectible/audio -> pause -> resize ->
//   3x scene restart (bounded pools/listeners, shared SoundData intact) ->
//   quit veto (root scope/resources kept alive) -> accepted quit (LIFO once release).
// - Verifies deliberate init/update/draw errors map to `src/Arcade/Main.fl:<line>`.
// - Verifies compile-time `Contact (s : Region)` non-escape through both outer
//   storage (`Ref`) and captured closures.
//
// Usage: node backends/lua/fixtures/love_acceptance.mjs [FLICK_BIN]
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../../..");
const flick = process.argv[2] ? resolve(process.argv[2]) : (process.env.FLICK_BIN ? resolve(process.env.FLICK_BIN) : "flick");
const love = process.env.LOVE || "love";
const work = join(root, "target/love-acceptance");
const arcadeSrc = join(root, "examples/love-arcade");
const lovePkg = join(root, "packages/love");
const luaComponent = join(root, "backends/lua/package/component.wasm");

const baseEnv = {
  ...process.env,
  FLICK_BACKENDS_PATH: process.env.FLICK_BACKENDS_PATH || join(root, "backends"),
  ...(process.env.FLICK_STD_PATH ? { FLICK_STD_PATH: process.env.FLICK_STD_PATH } : {}),
  XDG_CACHE_HOME: join(work, "xdg-cache"),
};
const headlessEnv = {
  ...baseEnv,
  SDL_VIDEODRIVER: "dummy",
  SDL_AUDIODRIVER: "dummy",
  ALSOFT_DRIVERS: "null",
};

function run(cmd, args, opts = {}) {
  const res = spawnSync(cmd, args, { encoding: "utf8", timeout: 120_000, ...opts });
  if (res.error) throw new Error(`${cmd}: ${res.error.message}`);
  return res;
}

function assert(cond, msg) {
  if (!cond) throw new Error(`ASSERTION FAILED: ${msg}`);
}

function sha256(buf) {
  return createHash("sha256").update(buf).digest("hex");
}

function parseZipCentralDir(buf) {
  const entries = [];
  for (let i = 0; i + 46 <= buf.length; i++) {
    if (buf.readUInt32LE(i) === 0x02014b50) {
      const method = buf.readUInt16LE(i + 10);
      const time = buf.readUInt16LE(i + 12);
      const date = buf.readUInt16LE(i + 14);
      const nameLen = buf.readUInt16LE(i + 28);
      const extraLen = buf.readUInt16LE(i + 30);
      const commentLen = buf.readUInt16LE(i + 32);
      const name = buf.subarray(i + 46, i + 46 + nameLen).toString("utf8");
      entries.push({ name, method, time, date });
      i += 45 + nameLen + extraLen + commentLen;
    }
  }
  return entries;
}

function findLineNumber(filePath, needle) {
  const lines = readFileSync(filePath, "utf8").split("\n");
  const idx = lines.findIndex((line) => line.includes(needle));
  assert(idx >= 0, `could not find \`${needle}\` in ${filePath}`);
  return idx + 1;
}

// 0. Check pinned LÖVE 11.5 binary.
const ver = run(love, ["--version"]);
const verLine = `${ver.stdout}${ver.stderr}`.trim().split("\n")[0];
assert(/^LOVE 11\.5 /.test(verLine), `expected LOVE 11.5, got \`${verLine}\``);

rmSync(work, { recursive: true, force: true });
mkdirSync(work, { recursive: true });

// 1. Copy example to isolated work dir with headless = true for build determinism + headless run.
const proj = join(work, "love-arcade");
cpSync(arcadeSrc, proj, { recursive: true });
const tomlPath = join(proj, "flick.toml");
const toml = readFileSync(tomlPath, "utf8")
  .replace('path = "../../packages/love"', `path = ${JSON.stringify(lovePkg)}`)
  .replace('component = "../../backends/lua/package/component.wasm"', `component = ${JSON.stringify(luaComponent)}`)
  .replace("resizable = true", "resizable = true\nheadless = true");
writeFileSync(tomlPath, toml);

// Build #1.
const build1 = run(flick, ["build", "--offline"], { cwd: proj, env: baseEnv });
assert(build1.status === 0, `build #1 failed:\n${build1.stdout}\n${build1.stderr}`);
const dist = join(proj, "dist");
const loveArchive = join(dist, "love-arcade.love");
assert(existsSync(join(dist, "main.lua")), "dist/main.lua missing");
assert(existsSync(join(dist, "conf.lua")), "dist/conf.lua missing");
assert(existsSync(join(dist, "assets/Levels/StageOne.txt")), "dist/assets/Levels/StageOne.txt missing");
assert(existsSync(join(dist, "assets/Sprites/Palette.txt")), "dist/assets/Sprites/Palette.txt missing");
assert(existsSync(loveArchive), "dist/love-arcade.love missing");

const archiveBytes1 = readFileSync(loveArchive);
const hash1 = sha256(archiveBytes1);

// Clean cache and build #2 to verify byte-identical deterministic `.love` output.
const cleaned = run(flick, ["clean", "--cache"], { cwd: proj, env: baseEnv });
assert(cleaned.status === 0, `clean failed:\n${cleaned.stderr}`);
const build2 = run(flick, ["build", "--offline"], { cwd: proj, env: baseEnv });
assert(build2.status === 0, `build #2 failed:\n${build2.stdout}\n${build2.stderr}`);
const archiveBytes2 = readFileSync(loveArchive);
const hash2 = sha256(archiveBytes2);
assert(hash1 === hash2, `non-deterministic .love archive: ${hash1} != ${hash2}`);

// Inspect ZIP metadata: root main.lua, sorted entries, fixed 1980-01-01 timestamps, case-correct assets.
const entries = parseZipCentralDir(archiveBytes1);
const names = entries.map((e) => e.name);
const sortedNames = [...names].sort();
assert(JSON.stringify(names) === JSON.stringify(sortedNames), `ZIP entries not sorted: ${names}`);
assert(names.includes("main.lua"), "ZIP missing root main.lua");
assert(names.includes("conf.lua"), "ZIP missing root conf.lua");
assert(names.includes("assets/Levels/StageOne.txt"), "ZIP missing case-correct StageOne.txt");
assert(names.includes("assets/Sprites/Palette.txt"), "ZIP missing case-correct Palette.txt");
assert(names.includes("Arcade/Main.lua.map"), "ZIP missing Arcade/Main.lua.map");
for (const entry of entries) {
  assert(entry.time === 0x0000 && entry.date === 0x0021, `non-fixed DOS timestamp on ${entry.name}`);
}

// 2. Execute real LÖVE 11.5 on BOTH directory and `.love` archive, JIT-on and JIT-off.
const matrix = [
  { label: "dir/jit-on", target: dist, flag: "--smoke", expectJit: "true" },
  { label: "dir/jit-off", target: dist, flag: "--smoke-joff", expectJit: "false" },
  { label: "love/jit-on", target: loveArchive, flag: "--smoke", expectJit: "true" },
  { label: "love/jit-off", target: loveArchive, flag: "--smoke-joff", expectJit: "false" },
];

for (const runCase of matrix) {
  const res = run(love, [runCase.target, runCase.flag], { env: headlessEnv });
  assert(
    res.status === 0,
    `${runCase.label} exited ${res.status}\nstdout:\n${res.stdout}\nstderr:\n${res.stderr}`
  );
  const lines = res.stdout.trim().split("\n");
  const wantLines = [
    `smoke_load:api=11.5:jit=${runCase.expectJit}:identity=flick_love_arcade:level=true:wrong_case_err=true:palette=true:contacts=1:touching=true:cap_diag=NoGraphicsContext`,
    "smoke_title:screen=title:draw=clear,title,hud",
    "smoke_play:screen=playing:score=100:gained=1:audio=true",
    "smoke_pause_resize:draw=clear,world,collectibles,player,hud:moved_paused=false:size=1024x768:resizes=1:resumed=playing",
    "smoke_restart:restarts=3:scene_pool=4:listeners=1:shared_refs=2:shared_released=false",
    "smoke_after_veto:quits=1:root_closed=false:shared_refs=2:shared_released=false:atlas_released=false",
  ];
  for (const want of wantLines) {
    assert(
      lines.includes(want),
      `${runCase.label}: missing expected line:\n  want: ${want}\n  got:\n${res.stdout}`
    );
  }
  const cleanupLine = lines.find((l) => l.startsWith("smoke_quit_cleanup:releases="));
  assert(cleanupLine, `${runCase.label}: missing smoke_quit_cleanup line:\n${res.stdout}`);
  const releases = cleanupLine.slice("smoke_quit_cleanup:releases=".length).split(",");
  assert(
    releases.filter((r) => r === "root_chime").length === 1,
    `${runCase.label}: root_chime must release exactly once, got ${releases}`
  );
  assert(
    releases.filter((r) => r === "root_atlas").length === 1,
    `${runCase.label}: root_atlas must release exactly once, got ${releases}`
  );
  assert(
    releases.slice(-4).join(",") === "scene_world,scene_source,root_chime,root_atlas",
    `${runCase.label}: expected LIFO quit teardown tail scene_world,scene_source,root_chime,root_atlas, got ${releases}`
  );
  console.log(`pass  smoke ${runCase.label}`);
}

// 3. Verify deliberate source-mapped errors in init / update / draw on BOTH dir and `.love`.
const mainFl = join(proj, "src/Arcade/Main.fl");
const errorCases = [
  { flag: "--error-init", needle: "deliberate_init_error", line: findLineNumber(mainFl, '"deliberate_init_error"') },
  { flag: "--error-update", needle: "deliberate_update_error", line: findLineNumber(mainFl, '"deliberate_update_error"') },
  { flag: "--error-draw", needle: "deliberate_draw_error", line: findLineNumber(mainFl, '"deliberate_draw_error"') },
];

for (const [mode, target] of [["dir", dist], ["love", loveArchive]]) {
  for (const ec of errorCases) {
    const res = run(love, [target, ec.flag], { env: headlessEnv });
    assert(res.status !== 0, `${mode}/${ec.flag}: expected non-zero exit`);
    const expected = `FLICK_LOVE_ERROR: src/Arcade/Main.fl:${ec.line}: ${ec.needle}`;
    assert(
      res.stderr.includes(expected),
      `${mode}/${ec.flag}: expected source-mapped error \`${expected}\`, got:\n${res.stderr}`
    );
    console.log(`pass  error-map ${mode}/${ec.flag} -> src/Arcade/Main.fl:${ec.line}`);
  }
}

// 4. Verify compile-time `Contact (s : Region)` non-escape negative fixtures (storage + closure).
const negativeFixtures = [
  {
    name: "contact_escape_storage",
    code: `module EscapeStorage exposing (main)

import Love.Physics as Physics
import Ref

main : Unit ->{} Unit
let main () =
  let world = Physics.new_world 0.0 0.0 true
  let leaked = Ref.make None
  Physics.set_begin_contact world (fun _ _ contact ->
    Ref.set leaked (Some contact)
  )
`,
  },
  {
    name: "contact_escape_closure",
    code: `module EscapeClosure exposing (main)

import Love.Physics as Physics
import Ref

main : Unit ->{} Unit
let main () =
  let world = Physics.new_world 0.0 0.0 true
  let leaked = Ref.make (fun () -> false)
  Physics.set_begin_contact world (fun _ _ contact ->
    Ref.set leaked (fun () -> Physics.contact_is_touching contact)
  )
`,
  },
];

for (const neg of negativeFixtures) {
  const negDir = join(work, neg.name);
  mkdirSync(join(negDir, "src"), { recursive: true });
  const modName = neg.name === "contact_escape_storage" ? "EscapeStorage" : "EscapeClosure";
  writeFileSync(
    join(negDir, "flick.toml"),
    `schema-version = 1
[project]
kind = "app"
entry = "${modName}"
[dependencies]
love = { path = ${JSON.stringify(lovePkg)} }
[build]
environment = "lua/love"
`
  );
  writeFileSync(join(negDir, `src/${modName}.fl`), neg.code);
  const chk = run(flick, ["check", "--diagnostics", "json", "--offline"], { cwd: negDir, env: baseEnv });
  assert(
    chk.status !== 0,
    `${neg.name}: escaping Contact MUST be rejected at compile time!\nstdout:\n${chk.stdout}\nstderr:\n${chk.stderr}`
  );
  console.log(`pass  negative ${neg.name} (rejected at compile time)`);
}

console.log(`LOVE acceptance passed (${verLine}; love-arcade.love sha256=${hash1})`);

const bench841 = run(process.execPath, [join(here, "love_buffers_batch_bench.mjs"), flick], {
  env: { ...process.env, LOVE: love },
});
if (bench841.stdout) process.stdout.write(bench841.stdout);
if (bench841.stderr) process.stderr.write(bench841.stderr);
assert(bench841.status === 0, `love_buffers_batch_bench.mjs failed (exit ${bench841.status})`);
