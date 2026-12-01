import assert from "node:assert/strict";
import test from "node:test";
import {
  PROFILES,
  WOWFOREVER_GETHE_REV,
  WOW_UI_SIM_REV,
  parseRunTestsSummary,
  profileSpec,
  stripAnsi,
  wowForeverProvenance,
  wowSimBinPath,
  wowSimXdgCacheHome,
} from "./lib.mjs";

test("profileSpec resolves wow-retail and wow-forever metadata", () => {
  assert.equal(profileSpec("wow-retail").interface, 120105);
  assert.equal(profileSpec("wow-forever").interface, 16001);
  assert.equal(PROFILES["wow-retail"].cargoFeature, "client-retail");
  assert.equal(PROFILES["wow-forever"].cargoFeature, "client-wowforever");
  assert.throws(() => profileSpec("love"), /unknown WoW profile/);
});

test("wowSimBinPath honors profile environment overrides", () => {
  assert.equal(
    wowSimBinPath("wow-retail", { WOW_SIM_RETAIL: "/opt/sim/wow-sim-retail" }),
    "/opt/sim/wow-sim-retail",
  );
  assert.equal(
    wowSimBinPath("wow-forever", { WOW_UI_SIM_HOME: "/tmp/wsim" }),
    process.platform === "win32"
      ? "/tmp/wsim/bin/wow-forever/wow-sim.exe"
      : "/tmp/wsim/bin/wow-forever/wow-sim",
  );
});

test("wowSimXdgCacheHome ignores temporary flick-wow-cache overrides", () => {
  const got = wowSimXdgCacheHome({ XDG_CACHE_HOME: "/tmp/flick-wow-cache-abc123" });
  assert.ok(!got.includes("flick-wow-cache-"));
  assert.equal(
    wowSimXdgCacheHome({ WOW_SIM_XDG_CACHE_HOME: "/custom/xdg" }),
    "/custom/xdg",
  );
});

test("parseRunTestsSummary parses ANSI-colored TestFramework output", () => {
  const sample = "\x1b[32m  PASS counter clicks\x1b[0m\n4 tests, 4 passed, 0 failed\n";
  assert.equal(stripAnsi("\x1b[31mFAIL\x1b[0m"), "FAIL");
  assert.deepEqual(parseRunTestsSummary(sample), { total: 4, passed: 4, failed: 0 });
  assert.deepEqual(parseRunTestsSummary("1 test, 1 passed, 0 failed"), {
    total: 1,
    passed: 1,
    failed: 0,
  });
  assert.equal(parseRunTestsSummary("no summary line"), null);
});

test("wowForeverProvenance formats deterministic cache marker", () => {
  const prov = wowForeverProvenance(Buffer.from("Blizzard_UIParent/Mainline.toc\n"));
  assert.match(prov, /^profile=wowforever\n/);
  assert.ok(prov.includes(`gethe_revision=${WOWFOREVER_GETHE_REV}`));
  assert.equal(WOW_UI_SIM_REV.length, 40);
});
