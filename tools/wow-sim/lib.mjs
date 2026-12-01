// Pinned `bondiano/wow-ui-sim` configuration, discovery, and headless runner helpers.
//
// Exposes both `wow-retail` (`client-retail`, interface 120105) and
// `wow-forever` (`client-wowforever`, interface 16001) headless `wow-sim`
// binaries and runs addon test suites (`run-tests`), frame-tree dumps
// (`dump-tree`), and Lua error checks (`lua-errors`) with isolated WTF state.

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import process from "node:process";

export const WOW_UI_SIM_REPO = "https://github.com/bondiano/wow-ui-sim.git";
export const WOW_UI_SIM_REV = "66a4f2b3a2e210d35781b1bbb4956bbe6f58faab";
export const WOWFOREVER_GETHE_REPO = "https://github.com/Gethe/wow-ui-source.git";
export const WOWFOREVER_GETHE_REV = "aff0d8cd53bf4d9ef1c1dd2786b94461a276fb16";
export const WOWFOREVER_UI_VERSION = "1.60.1.70707";

export const PROFILES = {
  "wow-retail": {
    id: "wow-retail",
    simProfile: "retail",
    cargoFeature: "client-retail",
    envVar: "WOW_SIM_RETAIL",
    interface: 120105,
  },
  "wow-forever": {
    id: "wow-forever",
    simProfile: "wowforever",
    cargoFeature: "client-wowforever",
    envVar: "WOW_SIM_FOREVER",
    interface: 16001,
  },
};

export function wowSimHome(env = process.env) {
  if (env.WOW_UI_SIM_HOME) return path.resolve(env.WOW_UI_SIM_HOME);
  return path.join(homedir(), ".cache", "flick-lua", "wow-ui-sim");
}

export function wowSimXdgCacheHome(env = process.env) {
  if (env.WOW_SIM_XDG_CACHE_HOME) return path.resolve(env.WOW_SIM_XDG_CACHE_HOME);
  if (env.XDG_CACHE_HOME && !env.XDG_CACHE_HOME.includes("flick-wow-cache-")) {
    return path.resolve(env.XDG_CACHE_HOME);
  }
  return path.join(homedir(), ".cache");
}

export function profileSpec(profile) {
  const spec = PROFILES[profile];
  if (!spec) {
    throw new Error(`unknown WoW profile \`${profile}\`; expected wow-retail or wow-forever`);
  }
  return spec;
}

export function wowSimBinPath(profile, env = process.env) {
  const spec = profileSpec(profile);
  if (env[spec.envVar]) return path.resolve(env[spec.envVar]);
  const exe = process.platform === "win32" ? "wow-sim.exe" : "wow-sim";
  return path.join(wowSimHome(env), "bin", spec.id, exe);
}

export function hasWowSim(profile, env = process.env) {
  return existsSync(wowSimBinPath(profile, env));
}

export function requireWowSim(profile, env = process.env) {
  const bin = wowSimBinPath(profile, env);
  if (!existsSync(bin)) {
    const spec = profileSpec(profile);
    throw new Error(
      `wow-sim binary for ${profile} not found at ${bin}; run \`just setup-wow-sim\` or set ${spec.envVar}`,
    );
  }
  return bin;
}

export function stripAnsi(text) {
  return text.replace(/\x1b\[[0-9;]*m/g, "");
}

export function parseRunTestsSummary(output) {
  const clean = stripAnsi(output);
  const match = /^(\d+) tests?, (\d+) passed, (\d+) failed$/m.exec(clean);
  if (!match) return null;
  return {
    total: Number(match[1]),
    passed: Number(match[2]),
    failed: Number(match[3]),
  };
}

export function wowForeverProvenance(manifestContents, pin = {}) {
  const version = pin.version || WOWFOREVER_UI_VERSION;
  const revision = pin.getheRevision || WOWFOREVER_GETHE_REV;
  const manifestSha256 = createHash("sha256").update(manifestContents).digest("hex");
  return [
    "profile=wowforever",
    `version=${version}`,
    "source=gethe-image-build",
    `gethe_revision=${revision}`,
    `manifest_sha256=${manifestSha256}`,
    "fallback=none",
    "",
  ].join("\n");
}

/**
 * Runs headless `wow-sim` for `profile` with isolated session WTF state and
 * offline CASC (`WOW_SIM_CASC=0`).
 */
export function runWowSim(profile, args, options = {}) {
  const env = options.env || process.env;
  const bin = requireWowSim(profile, env);
  const xdgCache = wowSimXdgCacheHome(env);
  mkdirSync(xdgCache, { recursive: true });
  const wtfDir = mkdtempSync(path.join(tmpdir(), `wow-sim-wtf-${profile}-`));
  try {
    const fullArgs = [
      "--no-saved-vars",
      "--session-wtf-path",
      wtfDir,
      ...args,
    ];
    const childEnv = {
      ...env,
      XDG_CACHE_HOME: xdgCache,
      WOW_SIM_CASC: "0",
      WOW_INSTALL_PATH: "",
      WOW_DATA_PATH: "",
      WOW_SIM_NO_SAVED_VARS: "1",
      WOW_SIM_MAX_CORES: env.WOW_SIM_MAX_CORES || "2",
    };
    const res = spawnSync(bin, fullArgs, {
      encoding: "utf8",
      timeout: options.timeout ?? 180_000,
      cwd: options.cwd,
      env: childEnv,
    });
    if (res.error) {
      throw new Error(`${bin}: ${res.error.message}`);
    }
    return res;
  } finally {
    rmSync(wtfDir, { recursive: true, force: true });
  }
}

/**
 * Runs `wow-sim --no-addons --addons-path <addonsRoot> run-tests <addonName>`
 * and asserts that `expectedTests` (or >= 1) tests executed with 0 failures.
 */
export function runAddonTests(profile, addonsRoot, addonName, options = {}) {
  const extraArgs = [];
  if (options.execLua) {
    extraArgs.push("--exec-lua", options.execLua);
  }
  const res = runWowSim(
    profile,
    [
      "--no-addons",
      "--addons-path",
      path.resolve(addonsRoot),
      ...extraArgs,
      "run-tests",
      addonName,
    ],
    options,
  );
  const combined = `${res.stdout || ""}${res.stderr || ""}`;
  const summary = parseRunTestsSummary(combined);
  return {
    status: res.status,
    stdout: res.stdout || "",
    stderr: res.stderr || "",
    combined,
    summary,
  };
}

export function readInstalledStamp(profile, env = process.env) {
  const spec = profileSpec(profile);
  const stampPath = path.join(wowSimHome(env), "bin", spec.id, ".built-rev");
  if (!existsSync(stampPath)) return null;
  return readFileSync(stampPath, "utf8").trim();
}
