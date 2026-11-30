import assert from "node:assert/strict";
import { test } from "node:test";
import { buildHostCoverage, evaluateDeclinedCase, evaluateRuntimePair } from "./lib.mjs";

test("two equally wrong debug/release outputs are rejected against independent expected", () => {
  const res = evaluateRuntimePair({
    expectedStdout: "sum=42\n",
    expectedError: undefined,
    debugRun: { status: 0, stdout: "sum=99\n", stderr: "", error: undefined },
    releaseRun: { status: 0, stdout: "sum=99\n", stderr: "", error: undefined },
  });
  assert.equal(res.pass, false);
  assert.equal(res.equalBetweenProfiles, true);
  assert.ok(res.reasons.some((r) => r.includes("agree on wrong output")));
});

test("debug/release divergence fails even when debug matches expected", () => {
  const res = evaluateRuntimePair({
    expectedStdout: "sum=42\n",
    expectedError: undefined,
    debugRun: { status: 0, stdout: "sum=42\n", stderr: "", error: undefined },
    releaseRun: { status: 0, stdout: "sum=0\n", stderr: "", error: undefined },
  });
  assert.equal(res.pass, false);
  assert.equal(res.equalBetweenProfiles, false);
  assert.ok(res.reasons.some((r) => r.includes("diverge")));
});

test("negative runtime error case requires exact non-zero error and fails on silent pass", () => {
  const silentPass = evaluateRuntimePair({
    expectedStdout: "before\n",
    expectedError: "raw: expected_defect",
    debugRun: { status: 0, stdout: "before\n", stderr: "", error: undefined },
    releaseRun: { status: 0, stdout: "before\n", stderr: "", error: undefined },
  });
  assert.equal(silentPass.pass, false);

  const exactFail = evaluateRuntimePair({
    expectedStdout: "before\n",
    expectedError: "raw: expected_defect",
    debugRun: { status: 1, stdout: "before\n", stderr: "expected_defect\n", error: "raw: expected_defect" },
    releaseRun: { status: 1, stdout: "before\n", stderr: "expected_defect\n", error: "raw: expected_defect" },
  });
  assert.equal(exactFail.pass, true);
});

test("compile-time declined case requires non-zero status, code, and no emitted chunks", () => {
  assert.equal(
    evaluateDeclinedCase({
      status: 1,
      stdout: "",
      stderr: "error[FLICK-P012]: profile does not allow require",
      expectedCode: "P012",
      expectedPattern: "require",
      chunksEmitted: false,
    }).pass,
    true,
  );
  assert.equal(
    evaluateDeclinedCase({
      status: 0,
      stdout: "",
      stderr: "",
      expectedCode: "P012",
      chunksEmitted: false,
    }).pass,
    false,
  );
  assert.equal(
    evaluateDeclinedCase({
      status: 1,
      stdout: "",
      stderr: "error[FLICK-P012]: refused",
      expectedCode: "P012",
      chunksEmitted: true,
    }).pass,
    false,
  );
});

test("missing live WoW hosts stay visible and block production support claims", () => {
  const cov = buildHostCoverage({
    lua51: "Lua 5.1.5",
    luac: "Lua 5.1.5",
    luajit: "LuaJIT 2.1.0",
    love: "LOVE 11.5",
  });
  assert.equal(cov.production_support_claim_blocked, true);
  assert.deepEqual(cov.blocking_missing_hosts, ["wow-retail-live", "wow-forever-live"]);
  assert.equal(cov.hosts["wow-retail-live"].executed, false);
  assert.equal(cov.hosts["wow-forever-live"].executed, false);
});
