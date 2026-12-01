#!/usr/bin/env node
// Fetches, builds, and populates offline Blizzard UI + DB2 caches for pinned
// `bondiano/wow-ui-sim` across both `wow-retail` (120105) and `wow-forever` (16001).
//
// Usage: node tools/wow-sim/setup.mjs [wow-retail|wow-forever ...]

import { spawnSync } from "node:child_process";
import {
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";
import {
  PROFILES,
  WOWFOREVER_GETHE_REPO,
  WOWFOREVER_GETHE_REV,
  WOW_UI_SIM_REPO,
  WOW_UI_SIM_REV,
  profileSpec,
  readInstalledStamp,
  runWowSim,
  wowForeverProvenance,
  wowSimBinPath,
  wowSimHome,
  wowSimXdgCacheHome,
} from "./lib.mjs";

function execChecked(cmd, args, options = {}) {
  const label = `${cmd} ${args.join(" ")}`;
  const res = spawnSync(cmd, args, {
    stdio: options.capture ? "pipe" : "inherit",
    encoding: "utf8",
    timeout: options.timeout ?? 1_800_000,
    cwd: options.cwd,
    env: options.env || process.env,
  });
  if (res.error) {
    throw new Error(`${label}: ${res.error.message}`);
  }
  if (res.status !== 0) {
    const details = options.capture ? `\n${res.stdout || ""}${res.stderr || ""}` : "";
    throw new Error(`${label} exited with code ${res.status}${details}`);
  }
  return res;
}

function ensureSimSource(home) {
  const srcDir = path.join(home, "src");
  const gitDir = path.join(srcDir, ".git");
  if (existsSync(gitDir)) {
    const head = spawnSync("git", ["rev-parse", "HEAD"], {
      cwd: srcDir,
      encoding: "utf8",
    });
    if (head.status === 0 && head.stdout.trim() === WOW_UI_SIM_REV) {
      copyFileSync(
        path.join(srcDir, ".cargo", "config.ci.toml"),
        path.join(srcDir, ".cargo", "config.toml"),
      );
      return srcDir;
    }
  }

  console.log(`[wow-sim] checking out ${WOW_UI_SIM_REPO}@${WOW_UI_SIM_REV.slice(0, 12)}...`);
  rmSync(srcDir, { recursive: true, force: true });
  mkdirSync(srcDir, { recursive: true });
  execChecked("git", ["init"], { cwd: srcDir, capture: true });
  execChecked("git", ["remote", "add", "origin", WOW_UI_SIM_REPO], { cwd: srcDir, capture: true });
  execChecked("git", ["fetch", "--depth=1", "origin", WOW_UI_SIM_REV], { cwd: srcDir });
  execChecked("git", ["checkout", "--detach", "FETCH_HEAD"], { cwd: srcDir, capture: true });
  const actual = execChecked("git", ["rev-parse", "HEAD"], { cwd: srcDir, capture: true }).stdout.trim();
  if (actual !== WOW_UI_SIM_REV) {
    throw new Error(`expected HEAD ${WOW_UI_SIM_REV}, got ${actual}`);
  }
  copyFileSync(
    path.join(srcDir, ".cargo", "config.ci.toml"),
    path.join(srcDir, ".cargo", "config.toml"),
  );
  return srcDir;
}

function buildProfileBinaries(home, srcDir, profile) {
  const spec = profileSpec(profile);
  const exeSuffix = process.platform === "win32" ? ".exe" : "";
  const binDir = path.join(home, "bin", spec.id);
  const simDest = path.join(binDir, `wow-sim${exeSuffix}`);
  const cliDest = path.join(binDir, `wow-cli${exeSuffix}`);
  const tfDest = path.join(binDir, "Interface", "AddOns", "TestFramework");

  if (
    process.env[spec.envVar] &&
    existsSync(path.resolve(process.env[spec.envVar]))
  ) {
    console.log(`[wow-sim] using external ${spec.envVar}=${process.env[spec.envVar]}`);
    return { simBin: path.resolve(process.env[spec.envVar]), cliBin: existsSync(cliDest) ? cliDest : null };
  }

  if (
    readInstalledStamp(profile) === WOW_UI_SIM_REV &&
    existsSync(simDest) &&
    existsSync(cliDest) &&
    existsSync(path.join(tfDest, "TestFramework.toc"))
  ) {
    console.log(`[wow-sim] ${profile} binaries already built at ${WOW_UI_SIM_REV.slice(0, 12)}`);
    return { simBin: simDest, cliBin: cliDest };
  }

  const targetDir = path.join(home, "cargo-target");
  mkdirSync(binDir, { recursive: true });
  console.log(`[wow-sim] building headless wow-sim + wow-cli for ${profile} (${spec.cargoFeature})...`);
  const cargoEnv = {
    ...process.env,
    CARGO_TARGET_DIR: targetDir,
  };
  // Override config.ci.toml's conservative `jobs = 4` when running locally with more cores.
  const jobsArgs = process.env.CARGO_BUILD_JOBS ? [] : ["-j", "8"];
  execChecked(
    "cargo",
    [
      "build",
      "--release",
      ...jobsArgs,
      "--bin",
      "wow-sim",
      "--bin",
      "wow-cli",
      "--no-default-features",
      "--features",
      `${spec.cargoFeature},casc,tools`,
      "--locked",
    ],
    { cwd: srcDir, env: cargoEnv, timeout: 3_600_000 },
  );

  copyFileSync(path.join(targetDir, "release", `wow-sim${exeSuffix}`), simDest);
  copyFileSync(path.join(targetDir, "release", `wow-cli${exeSuffix}`), cliDest);
  rmSync(tfDest, { recursive: true, force: true });
  mkdirSync(path.dirname(tfDest), { recursive: true });
  cpSync(path.join(srcDir, "Interface", "AddOns", "TestFramework"), tfDest, { recursive: true });
  writeFileSync(path.join(binDir, ".built-rev"), `${WOW_UI_SIM_REV}\n`);
  return { simBin: simDest, cliBin: cliDest };
}

function syncRetailCaches(cliBin, xdgCache) {
  const rarityFile = path.join(xdgCache, "wow-ui-sim", "dungeon-score-rarity", "retail", "rarity.json");
  const uiComplete = path.join(
    xdgCache,
    "wow-ui-sim",
    "blizzard-ui",
    "retail",
    "AddOns",
    ".wow-ui-sim-blizzard-ui-complete",
  );
  const childEnv = {
    ...process.env,
    XDG_CACHE_HOME: xdgCache,
    WOW_INSTALL_PATH: "",
    WOW_DATA_PATH: "",
  };
  if (!existsSync(rarityFile)) {
    console.log("[wow-sim] syncing Retail dungeon-score-rarity cache from CDN...");
    execChecked(cliBin, ["casc", "sync-dungeon-score-rarity", "--output", rarityFile], {
      env: childEnv,
    });
  }
  if (!existsSync(uiComplete)) {
    console.log("[wow-sim] syncing Retail Blizzard UI cache from pinned CDN...");
    execChecked(cliBin, ["casc", "sync-blizzard-ui"], { env: childEnv });
  }
}

function syncForeverCaches(srcDir, cliBin, xdgCache, home) {
  const spellsFile = path.join(xdgCache, "wow-ui-sim", "spells", "wowforever", "spells.json");
  const childEnv = {
    ...process.env,
    XDG_CACHE_HOME: xdgCache,
    WOW_INSTALL_PATH: "",
    WOW_DATA_PATH: "",
  };
  if (!existsSync(spellsFile)) {
    console.log("[wow-sim] syncing Forever spell DB2 cache from CDN...");
    execChecked(cliBin, ["casc", "sync-forever-spells", "--source", "cdn", "--output", spellsFile], {
      env: childEnv,
    });
  }

  const addonsDir = path.join(xdgCache, "wow-ui-sim", "blizzard-ui", "wowforever", "AddOns");
  const pinPath = path.join(srcDir, "data", "blizzard-ui-builds", "wowforever.json");
  const pinJson = existsSync(pinPath)
    ? JSON.parse(readFileSync(pinPath, "utf8"))
    : { version: undefined, gethe_revision: WOWFOREVER_GETHE_REV };
  const getheRev = pinJson.gethe_revision || WOWFOREVER_GETHE_REV;
  const manifestPath = path.join(srcDir, "data", "blizzard-ui-files", "wowforever.txt");
  const manifestBytes = readFileSync(manifestPath);
  const expectedProv = wowForeverProvenance(manifestBytes, {
    version: pinJson.version,
    getheRevision: getheRev,
  });
  const provFile = path.join(addonsDir, ".wow-ui-sim-blizzard-ui-provenance");
  const completeFile = path.join(addonsDir, ".wow-ui-sim-blizzard-ui-complete");

  if (
    existsSync(completeFile) &&
    existsSync(provFile) &&
    readFileSync(provFile, "utf8") === expectedProv
  ) {
    return;
  }

  console.log(`[wow-sim] syncing Forever Blizzard UI from Gethe/wow-ui-source@${getheRev.slice(0, 12)}...`);
  const tmpCheckout = path.join(home, "tmp-forever-ui");
  rmSync(tmpCheckout, { recursive: true, force: true });
  mkdirSync(tmpCheckout, { recursive: true });
  execChecked("git", ["init"], { cwd: tmpCheckout, capture: true });
  execChecked("git", ["remote", "add", "origin", WOWFOREVER_GETHE_REPO], {
    cwd: tmpCheckout,
    capture: true,
  });
  execChecked("git", ["fetch", "--depth=1", "origin", getheRev], {
    cwd: tmpCheckout,
  });
  execChecked("git", ["sparse-checkout", "init", "--cone"], { cwd: tmpCheckout, capture: true });
  execChecked("git", ["sparse-checkout", "set", "Interface/AddOns"], {
    cwd: tmpCheckout,
    capture: true,
  });
  execChecked("git", ["checkout", "--detach", "FETCH_HEAD"], { cwd: tmpCheckout, capture: true });

  const entries = manifestBytes
    .toString("utf8")
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean);
  const checkedAddons = path.join(tmpCheckout, "Interface", "AddOns");
  for (const rel of entries) {
    if (!existsSync(path.join(checkedAddons, rel))) {
      throw new Error(`Forever Blizzard UI manifest entry missing in Gethe checkout: ${rel}`);
    }
  }

  rmSync(addonsDir, { recursive: true, force: true });
  mkdirSync(path.dirname(addonsDir), { recursive: true });
  cpSync(checkedAddons, addonsDir, { recursive: true });
  writeFileSync(provFile, expectedProv);
  writeFileSync(completeFile, "");
  rmSync(tmpCheckout, { recursive: true, force: true });
}

function verifyProfileBoot(profile) {
  console.log(`[wow-sim] verifying clean startup of ${profile}...`);
  const res = runWowSim(profile, ["--no-addons", "lua-errors"]);
  if (res.status !== 0) {
    throw new Error(
      `wow-sim lua-errors failed on ${profile} (exit ${res.status}):\n${res.stdout}\n${res.stderr}`,
    );
  }
  const errors = JSON.parse((res.stdout || "[]").trim());
  if (!Array.isArray(errors) || errors.length > 0) {
    throw new Error(
      `wow-sim startup produced ${errors.length} Lua error(s) on ${profile}:\n${JSON.stringify(errors, null, 2)}`,
    );
  }
  console.log(`[wow-sim] PASS ${profile} (${wowSimBinPath(profile)}) — 0 startup Lua errors`);
}

function main(argv = process.argv.slice(2)) {
  const requested = argv.length > 0 ? argv : Object.keys(PROFILES);
  for (const p of requested) profileSpec(p);

  const home = wowSimHome();
  const xdgCache = wowSimXdgCacheHome();
  mkdirSync(home, { recursive: true });
  mkdirSync(xdgCache, { recursive: true });

  const srcDir = ensureSimSource(home);
  for (const profile of requested) {
    const { cliBin } = buildProfileBinaries(home, srcDir, profile);
    if (cliBin) {
      if (profile === "wow-retail") {
        syncRetailCaches(cliBin, xdgCache);
      } else if (profile === "wow-forever") {
        syncForeverCaches(srcDir, cliBin, xdgCache, home);
      }
    }
    verifyProfileBoot(profile);
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  main();
}
