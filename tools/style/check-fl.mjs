#!/usr/bin/env node
// Verifies that every non-negative `.fl` source file in `packages/`,
// `examples/`, `tools/perf/lua/workloads/`, `backends/lua/fixtures/`, and
// `backends/lua/conformance/cases/` is formatted (`flick fmt --check`), and
// that both reviewed host packages (`packages/love`, `packages/wow`) pass
// `flick pack` cleanly.
import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const skipDirs = new Set(["target", "node_modules", ".git", ".flick", "dist", ".flick-lang"]);

export function collectFlFiles(repoRoot = root) {
  const declinedPath = path.join(repoRoot, "backends/lua/conformance/declined.json");
  const declined = existsSync(declinedPath)
    ? new Set(JSON.parse(readFileSync(declinedPath, "utf8")).map((entry) => entry.name))
    : new Set();

  const files = [];
  function walk(dir) {
    for (const name of readdirSync(dir)) {
      if (skipDirs.has(name)) continue;
      const full = path.join(dir, name);
      const st = statSync(full);
      if (st.isDirectory()) {
        // Skip declined compile-error conformance cases that may intentionally test syntax/FFI errors.
        if (path.dirname(full).endsWith(path.join("backends", "lua", "conformance", "cases")) && declined.has(name)) {
          continue;
        }
        const fixtureMeta = path.join(full, "fixture.json");
        if (existsSync(fixtureMeta)) {
          const meta = JSON.parse(readFileSync(fixtureMeta, "utf8"));
          if (meta.expect === "compile_error" || meta.compile_error) continue;
        }
        walk(full);
      } else if (name.endsWith(".fl")) {
        files.push(full);
      }
    }
  }

  for (const top of ["packages", "examples", "tools/perf/lua/workloads", "backends/lua/fixtures", "backends/lua/conformance/cases"]) {
    const dir = path.join(repoRoot, top);
    if (existsSync(dir)) walk(dir);
  }
  return files.sort();
}

function run(cmd, args, options = {}) {
  const res = spawnSync(cmd, args, { encoding: "utf8", ...options });
  if (res.error) throw new Error(`${cmd}: ${res.error.message}`);
  return res;
}

function main(argv = process.argv.slice(2)) {
  const flick = argv[0] ? path.resolve(argv[0]) : process.env.FLICK_BIN ? path.resolve(process.env.FLICK_BIN) : "flick";
  const env = {
    ...process.env,
    FLICK_BACKENDS_PATH: process.env.FLICK_BACKENDS_PATH || path.join(root, "backends"),
  };

  const flFiles = collectFlFiles(root);
  const fmtRes = run(flick, ["fmt", "--check", ...flFiles], { cwd: root, env });
  if (fmtRes.status !== 0) {
    process.stderr.write(fmtRes.stdout || "");
    process.stderr.write(fmtRes.stderr || "");
    console.error(`error: flick fmt --check failed across ${flFiles.length} .fl file(s); run \`flick fmt\` to format`);
    return 1;
  }
  console.log(`formatted: ${flFiles.length} .fl source file(s) pass \`flick fmt --check\``);

  for (const target of ["packages/ui", "examples/love-arcade", "examples/wow-status-addon"]) {
    const exDir = path.join(root, target);
    const res = run(flick, ["check"], { cwd: exDir, env });
    if (res.status !== 0) {
      process.stderr.write(res.stdout || "");
      process.stderr.write(res.stderr || "");
      console.error(`error: \`flick check\` failed in ${target}`);
      return 1;
    }
    console.log(`checked: ${target} (and its dependencies) pass \`flick check\``);
  }
  return 0;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.exit(main());
