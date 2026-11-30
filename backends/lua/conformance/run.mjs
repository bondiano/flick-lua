// Independent Lua semantic conformance harness (#840).
//
// Runs independent expected-value and trace fixtures (kernels, ABI, staged calls,
// effects/handlers/scopes/resources, host observations, and explicit negative
// runtime + compile-time declined cases) across BOTH `--profile debug` and
// `--profile release` on Lua 5.1.5, LuaJIT 2.1 (JIT on & -joff), LÖVE 11.5
// headless, and WoW `luac -p` + Lua 5.1 simulator.
//
// usage: node backends/lua/conformance/run.mjs [FLICK_BIN]
import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  buildHostCoverage,
  evaluateDeclinedCase,
  evaluateRuntimePair,
  locateLuaError,
  resolveHosts,
  runProcess,
} from "./lib.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const luaDir = resolve(here, "..");
const root = resolve(luaDir, "../..");
const out = join(root, "target/lua-conformance");
const flick = process.argv[2] ? resolve(process.argv[2]) : (process.env.FLICK_BIN ? resolve(process.env.FLICK_BIN) : "flick");
const headless = { ...process.env, SDL_VIDEODRIVER: "dummy", SDL_AUDIODRIVER: "dummy", ALSOFT_DRIVERS: "null" };
const buildEnv = {
  ...process.env,
  FLICK_BACKENDS_PATH: process.env.FLICK_BACKENDS_PATH || join(root, "backends"),
  ...(process.env.FLICK_STD_PATH ? { FLICK_STD_PATH: process.env.FLICK_STD_PATH } : {}),
};

const { bins, versions } = resolveHosts(process.env);
rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });

const component = readFileSync(join(luaDir, "package/component.wasm"));
const componentSha = createHash("sha256").update(component).digest("hex");

const shim = join(out, "shim.lua");
writeFileSync(
  shim,
  `local ns = {}
local ok, err = pcall(function()
  for path in io.lines("chunks.txt") do
    assert(loadfile(path))(nil, ns)
  end
  local post = loadfile("post.lua")
  if post then post(nil, ns) end
end)
if not ok then
  io.stderr:write(tostring(err), "\\n")
  os.exit(1)
end
`,
);

const loveConf = "function love.conf(t)\n  t.window = false\nend\n";
const loveMain = `local failed = false
function love.load()
  local ok, err = pcall(function()
    local ns = assert(love.filesystem.load("flick-main.lua"))()
    if love.filesystem.getInfo("post.lua") then
      assert(love.filesystem.load("post.lua"))(nil, ns)
    end
  end)
  if not ok then
    io.stderr:write(tostring(err), "\\n")
    failed = true
  end
end
function love.update()
  love.event.quit(failed and 1 or 0)
end
`;

const profiles = [
  { name: "love-lua51", environment: "lua/love", dialect: "lua51", hosts: ["lua51", "luajit", "luajit-joff", "love"] },
  { name: "love-luajit", environment: "lua/love", dialect: "luajit", hosts: ["luajit", "luajit-joff", "love"] },
  { name: "wow-retail", environment: "lua/wow-retail", dialect: "lua51", hosts: ["luac", "lua51"] },
  { name: "wow-forever", environment: "lua/wow-forever", dialect: "lua51", hosts: ["luac", "lua51"] },
];

function makeToml(environment, dialect) {
  const target = dialect === "luajit" ? '[target.lua]\ndialect = "luajit"\n\n' : "";
  return `schema-version = 1\n[project]\nkind = "app"\nentry = "App"\n\n${target}[build]\nenvironment = "${environment}"\n\n[build.backend]\nid = "flick/lua"\nversion = "0.1.0"\nsha256 = "${componentSha}"\ncomponent = "backend.wasm"\n`;
}

function runOnHost(hostName, dist, chunks) {
  switch (hostName) {
    case "lua51":
      return runProcess(bins.lua51, [shim], { cwd: dist });
    case "luajit":
      return runProcess(bins.luajit, [shim], { cwd: dist });
    case "luajit-joff":
      return runProcess(bins.luajit, ["-joff", shim], { cwd: dist });
    case "luac":
      return runProcess(bins.luac, ["-p", ...chunks.map((c) => join(dist, c))]);
    case "love": {
      const dir = `${dist}-love`;
      rmSync(dir, { recursive: true, force: true });
      cpSync(dist, dir, { recursive: true });
      renameSync(join(dir, "main.lua"), join(dir, "flick-main.lua"));
      writeFileSync(join(dir, "conf.lua"), loveConf);
      writeFileSync(join(dir, "main.lua"), loveMain);
      return runProcess(bins.love, [dir], { env: headless });
    }
    default:
      throw new Error(`unknown host ${hostName}`);
  }
}

function buildProject(projectDir, buildProfile) {
  return runProcess(flick, ["build", "--offline", "--profile", buildProfile, "--color", "never"], {
    cwd: projectDir,
    env: buildEnv,
    timeout: 600_000,
  });
}

const casesDir = join(here, "cases");
const caseNames = readdirSync(casesDir, { withFileTypes: true })
  .filter((e) => e.isDirectory())
  .map((e) => e.name)
  .sort();

const runtimeResults = [];
const declinedResults = [];
let failed = 0;

// 1. Positive and negative runtime cases: debug vs release AND independent expected.
for (const caseName of caseNames) {
  const dir = join(casesDir, caseName);
  const defaultExpected = readFileSync(join(dir, "expected"), "utf8");
  const loveExpectedPath = join(dir, "expected.love");
  const loveExpected = existsSync(loveExpectedPath) ? readFileSync(loveExpectedPath, "utf8") : defaultExpected;
  const expectedError = existsSync(join(dir, "error"))
    ? readFileSync(join(dir, "error"), "utf8").trim()
    : undefined;
  const postFile = join(dir, "post.lua");
  const isNegative = Boolean(expectedError);

  for (const profile of profiles) {
    const builtByMode = {};
    let buildFailed = false;
    for (const mode of ["debug", "release"]) {
      const project = join(out, "runtime", caseName, profile.name, mode);
      mkdirSync(project, { recursive: true });
      cpSync(join(dir, "src"), join(project, "src"), { recursive: true });
      writeFileSync(join(project, "flick.toml"), makeToml(profile.environment, profile.dialect));
      writeFileSync(join(project, "backend.wasm"), component);
      const built = buildProject(project, mode);
      if (built.status !== 0) {
        failed++;
        buildFailed = true;
        console.error(`FAIL ${caseName} [${profile.name}/${mode}]: build failed\n${built.stdout}${built.stderr}`);
        runtimeResults.push({
          case: caseName,
          kind: isNegative ? "negative-runtime" : "positive-runtime",
          profile: profile.name,
          host: `build:${mode}`,
          pass: false,
        });
        break;
      }
      const dist = join(project, "dist");
      if (existsSync(postFile)) cpSync(postFile, join(dist, "post.lua"));
      const chunks = readFileSync(join(dist, "chunks.txt"), "utf8").split("\n").filter(Boolean);
      builtByMode[mode] = { dist, chunks };
    }
    if (buildFailed) continue;

    for (const hostName of profile.hosts) {
      if (hostName === "luac") {
        const dRes = runOnHost("luac", builtByMode.debug.dist, builtByMode.debug.chunks);
        const rRes = runOnHost("luac", builtByMode.release.dist, builtByMode.release.chunks);
        const pass = dRes.status === 0 && rRes.status === 0;
        if (!pass) {
          failed++;
          console.error(`FAIL ${caseName} [${profile.name}/luac]\n${dRes.stderr}${rRes.stderr}`);
        }
        runtimeResults.push({
          case: caseName,
          kind: isNegative ? "negative-runtime" : "positive-runtime",
          profile: profile.name,
          host: "luac",
          pass,
        });
        continue;
      }

      const execMode = (mode) => {
        const { dist, chunks } = builtByMode[mode];
        const res = runOnHost(hostName, dist, chunks);
        const error = res.status === 0 ? undefined : locateLuaError(res.stderr, dist);
        return { status: res.status, stdout: res.stdout, stderr: res.stderr, error };
      };
      const debugRun = execMode("debug");
      const releaseRun = execMode("release");
      const expectedStdout = hostName === "love" ? loveExpected : defaultExpected;
      const verdict = evaluateRuntimePair({ expectedStdout, expectedError, debugRun, releaseRun });
      if (!verdict.pass) {
        failed++;
        console.error(
          `FAIL ${caseName} [${profile.name}/${hostName}]: ${verdict.reasons.join("; ")}\n` +
            `--- debug (exit ${debugRun.status}, err=${debugRun.error ?? "none"})\n${debugRun.stdout}` +
            `--- release (exit ${releaseRun.status}, err=${releaseRun.error ?? "none"})\n${releaseRun.stdout}` +
            `--- expected (err=${expectedError ?? "none"})\n${expectedStdout}`,
        );
      }
      runtimeResults.push({
        case: caseName,
        kind: isNegative ? "negative-runtime" : "positive-runtime",
        profile: profile.name,
        host: hostName,
        debugReleaseEqual: verdict.equalBetweenProfiles,
        pass: verdict.pass,
      });
    }
  }
}

// 2. Compile-time / check-target declined negative cases (both debug and release).
const declinedCases = JSON.parse(readFileSync(join(here, "declined.json"), "utf8"));
for (const dc of declinedCases) {
  for (const mode of ["debug", "release"]) {
    const project = join(out, "declined", dc.name, mode);
    mkdirSync(join(project, "src"), { recursive: true });
    writeFileSync(join(project, "src/App.fl"), dc.source);
    writeFileSync(join(project, "flick.toml"), makeToml(dc.environment, dc.dialect));
    writeFileSync(join(project, "backend.wasm"), component);
    const built = buildProject(project, mode);
    const verdict = evaluateDeclinedCase({
      status: built.status,
      stdout: built.stdout,
      stderr: built.stderr,
      expectedCode: dc.expectedCode,
      expectedPattern: dc.expectedPattern,
      chunksEmitted: existsSync(join(project, "dist/chunks.txt")),
    });
    if (!verdict.pass) {
      failed++;
      console.error(
        `FAIL declined:${dc.name} [${mode}]: ${verdict.reasons.join("; ")}\n${built.stdout}${built.stderr}`,
      );
    }
    declinedResults.push({
      case: dc.name,
      kind: "declined-compile",
      environment: dc.environment,
      mode,
      expectedCode: dc.expectedCode,
      pass: verdict.pass,
    });
  }
}

const total = runtimeResults.length + declinedResults.length;
const report = {
  date: new Date().toISOString(),
  component_sha256: componentSha,
  versions,
  host_coverage: buildHostCoverage(versions),
  summary: {
    total,
    passed: total - failed,
    failed,
    positive_runtime: runtimeResults.filter((r) => r.kind === "positive-runtime").length,
    negative_runtime: runtimeResults.filter((r) => r.kind === "negative-runtime").length,
    declined_compile: declinedResults.length,
  },
  runtime_results: runtimeResults,
  declined_results: declinedResults,
};
writeFileSync(join(out, "report.json"), `${JSON.stringify(report, null, 2)}\n`);

console.log(`hosts: ${Object.values(versions).join("; ")}`);
for (const r of runtimeResults) {
  console.log(`${r.pass ? "pass" : "FAIL"}  ${r.case.padEnd(20)} ${r.profile.padEnd(12)} ${r.host.padEnd(11)} (${r.kind}, debug+release)`);
}
for (const r of declinedResults) {
  console.log(`${r.pass ? "pass" : "FAIL"}  declined:${r.case.padEnd(26)} ${r.environment.padEnd(15)} ${r.mode.padEnd(7)} (expect ${r.expectedCode})`);
}
console.log(
  `missing live hosts (blocks production claim): ${report.host_coverage.blocking_missing_hosts.join(", ")}`,
);
console.log(`${total - failed} of ${total} Lua conformance checks passed`);
if (failed > 0) process.exit(1);
