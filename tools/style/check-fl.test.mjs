import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";

import { collectFlFiles } from "./check-fl.mjs";

test("collectFlFiles gathers package/example/fixture .fl files and skips compile_error fixtures", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "flick-lua-fl-"));
  try {
    mkdirSync(path.join(dir, "packages/love/src"), { recursive: true });
    writeFileSync(path.join(dir, "packages/love/src/Love.fl"), "module Love exposing ()\n");

    mkdirSync(path.join(dir, "backends/lua/fixtures/ok_case/src"), { recursive: true });
    writeFileSync(path.join(dir, "backends/lua/fixtures/ok_case/src/App.fl"), "module App exposing ()\n");

    mkdirSync(path.join(dir, "backends/lua/fixtures/bad_case/src"), { recursive: true });
    writeFileSync(path.join(dir, "backends/lua/fixtures/bad_case/fixture.json"), JSON.stringify({ expect: "compile_error" }));
    writeFileSync(path.join(dir, "backends/lua/fixtures/bad_case/src/App.fl"), "broken\n");

    const found = collectFlFiles(dir).map((f) => path.relative(dir, f));
    assert.deepEqual(found, ["backends/lua/fixtures/ok_case/src/App.fl", "packages/love/src/Love.fl"]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
