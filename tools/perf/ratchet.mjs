#!/usr/bin/env node
// Budgets go down: compares `tools/perf/lua/budgets.json` and the `component.wasm`
// raw-byte budget in `justfile` against a base git ref and prints every change.
// Tightening a budget needs nothing; loosening one (raising a lower-is-better
// limit, lowering a higher-is-better limit, widening tolerance, or setting a
// budget back to null) requires a `reason` string that the base did not have.
//
//   node tools/perf/ratchet.mjs <base ref>
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const LUA_PERF = "tools/perf/lua/budgets.json";

/** Extract the `component.wasm` byte budget in `justfile` (required on HEAD, optional on historical base refs). */
export const wasmBudget = (text, { allowMissing = false } = {}) => {
  const match = /test \$\(wc -c < backends\/lua\/package\/component\.wasm\) -le (\d+)(?:[ \t]*# reason: ([^\n]+))?/.exec(text);
  if (!match) {
    if (allowMissing) return undefined;
    throw new Error("missing Lua backend WASM budget in justfile");
  }
  return { budget: Number(match[1]), reason: match[2]?.trim() };
};

export const budgets = (luaPerf = {}, wasm = undefined) => ({
  ...(wasm === undefined
    ? {}
    : {
        "wasm.backend.lua.raw": {
          better: "lower",
          unit: "bytes",
          budget: wasm.budget,
          tolerance: 0,
          ...(wasm.reason ? { reason: wasm.reason } : {}),
        },
      }),
  ...Object.fromEntries(
    Object.entries(luaPerf).flatMap(([metric, { runners = {}, ...b }]) => {
      const entry = { better: "lower", unit: "", tolerance: 0, ...b };
      const own = Object.entries(runners).map(([cpu, r]) => [
        `${metric} on ${cpu}`,
        { ...entry, reason: undefined, ...r },
      ]);
      return [[metric, entry], ...own];
    }),
  ),
});

const limit = ({ better, budget, tolerance }) =>
  budget === null ? null : budget * (better === "lower" ? 1 + tolerance : 1 - tolerance);

const show = ({ budget, unit, tolerance }) =>
  `${budget === null ? "null" : `${budget}${unit ? ` ${unit}` : ""}`}${tolerance ? ` ±${tolerance * 100}%` : ""}`;

export const compare = (base, head) =>
  [...new Set([...Object.keys(base), ...Object.keys(head)])].sort().flatMap((name) => {
    const [was, now] = [base[name] ?? base[name.split(" on ")[0]], head[name]];
    if (now === undefined) return [{ line: `${name}: removed` }];
    if (was === undefined) return [{ line: `${name}: new, ${show(now)}` }];
    if (was.budget === now.budget && was.tolerance === now.tolerance) return [];
    const [from, to] = [limit(was), limit(now)];
    const line = `${name}: ${show(was)} -> ${show(now)}`;
    const looser = from !== null && (to === null || (now.better === "lower" ? to > from : to < from));
    if (!looser) return [{ line: to === from ? line : `${line}, tighter` }];
    const trimmed = (b) => (typeof b.reason === "string" ? b.reason.trim() : "");
    const reason = trimmed(now);
    if (reason !== "" && reason !== trimmed(was)) return [{ line: `${line}, looser: ${reason}` }];
    return [
      {
        line: `${line}, looser`,
        error: `${name} has a looser budget without a new \`reason\` beside it`,
      },
    ];
  });

const git = (...args) =>
  execFileSync("git", args, { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });

const at = (ref, file) => {
  try {
    return git("show", `${ref}:${file}`);
  } catch {
    return null;
  }
};

const main = () => {
  const ref = process.argv[2];
  if (!ref) {
    console.error("usage: ratchet.mjs <base ref>");
    process.exit(2);
  }
  try {
    git("rev-parse", "--verify", "--quiet", `${ref}^{commit}`);
  } catch {
    console.error(`error: ${ref} is not a commit; fetch it first`);
    process.exit(2);
  }
  const basePerf = at(ref, LUA_PERF);
  const baseJust = at(ref, "justfile") ?? "";
  const base = budgets(
    basePerf === null ? {} : JSON.parse(basePerf),
    wasmBudget(baseJust, { allowMissing: true }),
  );
  const head = budgets(
    JSON.parse(readFileSync(path.join(root, LUA_PERF), "utf8")),
    wasmBudget(readFileSync(path.join(root, "justfile"), "utf8")),
  );
  const changes = compare(base, head);
  if (changes.length === 0) console.log(`no budget changed since ${ref}`);
  for (const { line } of changes) console.log(line);
  for (const { error } of changes) if (error) console.error(`error: ${error}`);
  if (changes.some((c) => c.error)) process.exitCode = 1;
};

if (process.argv[1] === fileURLToPath(import.meta.url)) main();
