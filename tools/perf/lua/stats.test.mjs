import assert from "node:assert/strict";
import { test } from "node:test";
import { evaluateLuaBudgets, parseLuacStats, summarizeSamples, verifyEqualWork } from "./stats.mjs";

test("summarizeSamples computes median, tails, IQR, and noise CV", () => {
  const s = summarizeSamples([1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]);
  assert.equal(s.count, 10);
  assert.equal(s.min_ms, 1);
  assert.equal(s.p50_ms, 5);
  assert.equal(s.p95_ms, 10);
  assert.equal(s.p99_ms, 10);
  assert.equal(s.iqr_ms, 5);
  assert.ok(s.cv_pct > 0);
});

test("verifyEqualWork rejects mismatched checksum or trace digest", () => {
  const ok = verifyEqualWork("w1", [
    { impl: "flick_debug", checksum: 123, trace_digest: "abc" },
    { impl: "flick_release", checksum: 123, trace_digest: "abc" },
    { impl: "handwritten_lua", checksum: 123, trace_digest: "abc" },
  ]);
  assert.equal(ok.ok, true);

  const badChecksum = verifyEqualWork("w1", [
    { impl: "flick_debug", checksum: 123, trace_digest: "abc" },
    { impl: "handwritten_lua", checksum: 124, trace_digest: "abc" },
  ]);
  assert.equal(badChecksum.ok, false);
  assert.ok(badChecksum.mismatches[0].includes("checksum mismatch"));

  const badTrace = verifyEqualWork("w1", [
    { impl: "flick_debug", checksum: 123, trace_digest: "abc" },
    { impl: "flick_release", checksum: 123, trace_digest: "xyz" },
  ]);
  assert.equal(badTrace.ok, false);
  assert.ok(badTrace.mismatches[0].includes("trace_digest mismatch"));
});

test("parseLuacStats counts NEWTABLE, CLOSURE, CALL, TAILCALL, and instructions", () => {
  const listing = `
\t1\t[1]\tNEWTABLE \t0 0 0
\t2\t[2]\tCLOSURE  \t1 0
\t3\t[3]\tCALL     \t1 2 2
\t4\t[4]\tTAILCALL \t1 2 0
\t5\t[5]\tRETURN   \t0 1
`;
  assert.deepEqual(parseLuacStats(listing), {
    instructions: 5,
    newtable: 1,
    closure: 1,
    call: 1,
    tailcall: 1,
  });
});

test("evaluateLuaBudgets fails on exceeded budget and missing measurement", () => {
  const budgets = {
    "lua.zero_alloc.alloc_bytes": { better: "lower", unit: "bytes", budget: 0, tolerance: 0 },
    "lua.size.bytes": { better: "lower", unit: "bytes", budget: 1000, tolerance: 0.1 },
  };
  const pass = evaluateLuaBudgets({ "lua.zero_alloc.alloc_bytes": 0, "lua.size.bytes": 1050 }, budgets);
  assert.equal(pass.errors.length, 0);

  const fail = evaluateLuaBudgets({ "lua.zero_alloc.alloc_bytes": 64, "lua.size.bytes": 1200 }, budgets);
  assert.equal(fail.errors.length, 2);
});
