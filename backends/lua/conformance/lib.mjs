// Shared host discovery, source-map decoding, and independent conformance
// verification helpers for the Lua semantic conformance harness (#840).
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

export function runProcess(command, args, options = {}) {
  const result = spawnSync(command, args, { encoding: "utf8", timeout: 120_000, ...options });
  if (result.error?.code === "ENOENT") {
    throw new Error(`${command} is not on PATH: run in \`nix develop\` or set LUA51, LUAC, LUAJIT and LOVE`);
  }
  if (result.error) throw new Error(`${command}: ${result.error.message}`);
  return result;
}

export function checkHostVersion(command, args, pattern) {
  const result = runProcess(command, args);
  const text = `${result.stdout}${result.stderr}`.trim().split("\n")[0];
  if (!pattern.test(text)) {
    throw new Error(`${command} is \`${text}\`, not the pinned host ${pattern}`);
  }
  return text;
}

export function resolveHosts(env = process.env) {
  const pick = (key, fallback) => env[key] || fallback;
  const bins = {
    lua51: pick("LUA51", "lua"),
    luac: pick("LUAC", "luac"),
    luajit: pick("LUAJIT", "luajit"),
    love: pick("LOVE", "love"),
  };
  const versions = {
    lua51: checkHostVersion(bins.lua51, ["-v"], /^Lua 5\.1\.5 /),
    luac: checkHostVersion(bins.luac, ["-v"], /^Lua 5\.1\.5 /),
    luajit: checkHostVersion(bins.luajit, ["-v"], /^LuaJIT 2\.1\./),
    love: checkHostVersion(bins.love, ["--version"], /^LOVE 11\.5 /),
  };
  return { bins, versions };
}

/** Decode base64 VLQ values of one source-map segment. */
export function decodeVlq(segment) {
  const digits = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  const values = [];
  let value = 0;
  let shift = 0;
  for (const ch of segment) {
    const digit = digits.indexOf(ch);
    value += (digit & 31) << shift;
    if (digit & 32) {
      shift += 5;
      continue;
    }
    values.push(value & 1 ? -(value >> 1) : value >> 1);
    value = 0;
    shift = 0;
  }
  return values;
}

/** Map 1-based generated Lua line to Flick `source:line`. */
export function mapSourceLine(map, line) {
  let src = 0;
  let srcLine = 0;
  const lines = map.mappings.split(";");
  for (let i = 0; i < lines.length; i++) {
    for (const segment of lines[i].split(",").filter(Boolean)) {
      const [, ds, dl] = decodeVlq(segment);
      src += ds;
      srcLine += dl;
      if (i === line - 1) return `${map.sources[src]}:${srcLine + 1}`;
    }
  }
  return undefined;
}

/** Locate a Lua runtime error via its chunk's `.map`, or return the raw defect line. */
export function locateLuaError(stderr, dist) {
  const lines = stderr
    .split("\n")
    .map((l) => l.trimEnd())
    .filter((l) => l && !l.startsWith("[ALSOFT]"));
  const at = lines.map((l) => /^(.+?\.lua):(\d+): (.*)$/.exec(l)).find(Boolean);
  if (!at) return lines[0] ? `raw: ${lines[0]}` : "unlocated: (empty stderr)";
  const chunk = at[1];
  const file = join(dist, `${chunk}.map`);
  if (!existsSync(file)) return `no map for ${chunk}: ${at[0]}`;
  const mapped = mapSourceLine(JSON.parse(readFileSync(file, "utf8")), Number(at[2]));
  return `${mapped ?? `${chunk}:${at[2]} unmapped`}: ${at[3]}`;
}

/**
 * Evaluate debug and release runs independently against the expected output/error.
 * Two equally wrong outputs MUST fail even when debug === release.
 */
export function evaluateRuntimePair({ expectedStdout, expectedError, debugRun, releaseRun }) {
  const reasons = [];
  const checkOne = (label, run) => {
    if (expectedError) {
      if (run.status === 0) {
        reasons.push(`${label}: expected runtime error \`${expectedError}\`, but exited 0`);
      } else if (run.error !== expectedError) {
        reasons.push(`${label}: error \`${run.error}\` != expected \`${expectedError}\``);
      }
      if (run.stdout !== expectedStdout) {
        reasons.push(`${label}: stdout differs from independent expected before error`);
      }
    } else {
      if (run.status !== 0) {
        reasons.push(`${label}: unexpected exit ${run.status} (${run.error ?? run.stderr.trim()})`);
      }
      if (run.stdout !== expectedStdout) {
        reasons.push(`${label}: stdout differs from independent expected`);
      }
    }
  };
  checkOne("debug", debugRun);
  checkOne("release", releaseRun);
  const equalBetweenProfiles =
    debugRun.status === releaseRun.status &&
    debugRun.stdout === releaseRun.stdout &&
    debugRun.error === releaseRun.error;
  if (!equalBetweenProfiles) {
    reasons.push("debug and release outputs diverge");
  } else if (reasons.length > 0) {
    reasons.push("debug and release agree on wrong output (differs from independent expected)");
  }
  return { pass: reasons.length === 0, equalBetweenProfiles, reasons };
}

/** Evaluate a compile-time declined case: must exit non-zero, contain code, and emit no chunks. */
export function evaluateDeclinedCase({ status, stdout, stderr, expectedCode, expectedPattern, chunksEmitted }) {
  const combined = `${stdout}\n${stderr}`;
  const reasons = [];
  if (status === 0) reasons.push(`expected build refusal (${expectedCode}), but exited 0`);
  if (expectedCode && !combined.includes(expectedCode)) {
    reasons.push(`expected diagnostic code \`${expectedCode}\` not found in output`);
  }
  if (expectedPattern && !new RegExp(expectedPattern, "i").test(combined)) {
    reasons.push(`expected pattern /${expectedPattern}/i not found in output`);
  }
  if (chunksEmitted) reasons.push("declined build unexpectedly emitted dist/chunks.txt");
  return { pass: reasons.length === 0, reasons };
}

/** Honest host-coverage summary: missing live WoW runs stay visible and block production claims. */
export function buildHostCoverage(versions) {
  const hosts = {
    "lua-5.1": { executed: true, host_version: versions.lua51, mode: "interpreter" },
    "luajit-2.1-jit-on": { executed: true, host_version: versions.luajit, jit: true },
    "luajit-2.1-jit-off": { executed: true, host_version: versions.luajit, jit: false },
    "love-11.5-headless": {
      executed: true,
      host_version: versions.love,
      graphics_active: false,
      note: "Headless LÖVE 11.5 (t.window = false, SDL dummy drivers); real windowed GPU rendering not exercised",
    },
    "wow-retail-live": {
      executed: false,
      status: "missing_host",
      blocks_production_claim: true,
      note: "No live World of Warcraft Retail 12.1.5 client binary on this Linux host; verified with luac -p and Lua 5.1 deterministic simulator only",
    },
    "wow-forever-live": {
      executed: false,
      status: "missing_host",
      blocks_production_claim: true,
      note: "No live World of Warcraft Forever 1.60.1 client binary on this Linux host; verified with luac -p and Lua 5.1 deterministic simulator only",
    },
  };
  const blockingMissingHosts = Object.entries(hosts)
    .filter(([, h]) => !h.executed && h.blocks_production_claim)
    .map(([name]) => name);
  return {
    hosts,
    production_support_claim_blocked: blockingMissingHosts.length > 0,
    blocking_missing_hosts: blockingMissingHosts,
  };
}
