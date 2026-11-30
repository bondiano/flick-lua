import assert from "node:assert/strict";
import { test } from "node:test";

import { budgets, compare, wasmBudget } from "./ratchet.mjs";

test("tightening a Lua performance budget passes without a reason", () => {
  const base = budgets({ "lua.sim.p50_ms": { unit: "ms", budget: 10, tolerance: 0 } });
  const head = budgets({ "lua.sim.p50_ms": { unit: "ms", budget: 8, tolerance: 0 } });
  const res = compare(base, head);
  assert.equal(res.length, 1);
  assert.equal(res[0].error, undefined);
  assert.match(res[0].line, /tighter/);
});

test("loosening a Lua performance budget fails without a new reason and passes with one", () => {
  const base = budgets({ "lua.sim.p50_ms": { unit: "ms", budget: 10, tolerance: 0, reason: "old" } });
  const unreasoned = budgets({ "lua.sim.p50_ms": { unit: "ms", budget: 12, tolerance: 0, reason: "old" } });
  assert.equal(compare(base, unreasoned)[0].error !== undefined, true);

  const reasoned = budgets({ "lua.sim.p50_ms": { unit: "ms", budget: 12, tolerance: 0, reason: "added AoS pass" } });
  const ok = compare(base, reasoned);
  assert.equal(ok[0].error, undefined);
  assert.match(ok[0].line, /looser: added AoS pass/);
});

test("a runner-specific budget is held to its metric budget in the base", () => {
  const base = budgets({ "lua.sim.p50_ms": { unit: "ms", budget: 10, tolerance: 0 } });
  const badRunner = budgets({
    "lua.sim.p50_ms": {
      unit: "ms",
      budget: 10,
      tolerance: 0,
      runners: { "AMD EPYC": { budget: 15 } },
    },
  });
  assert.equal(compare(base, badRunner).some((c) => c.error), true);
});

test("component WASM budget is ratcheted and cannot disappear on HEAD", () => {
  assert.throws(() => wasmBudget("check-component:\n\techo hi\n"));
  assert.equal(wasmBudget("echo hi\n", { allowMissing: true }), undefined);
  const parsed = wasmBudget(
    "test $(wc -c < backends/lua/package/component.wasm) -le 4220000 # reason: initial component\n",
  );
  assert.deepEqual(parsed, { budget: 4220000, reason: "initial component" });
});
