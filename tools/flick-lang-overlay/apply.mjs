#!/usr/bin/env node
// Applies the portable `List.{Core,Slice,Search,Transform}` Flick bodies (#1195)
// onto a checked-out `bondiano/flick-lang` tree before building `flick` in CI.
// Once `bondiano/flick-lang` main lands #1195 and `Cargo.toml` bumps its rev,
// this overlay becomes an identical-file no-op and can be removed.
import { cpSync, existsSync } from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const target = process.argv[2] ? path.resolve(process.argv[2]) : null;
if (!target || !existsSync(path.join(target, "packages/core/src/List"))) {
  console.error("usage: node tools/flick-lang-overlay/apply.mjs <path-to-flick-lang>");
  process.exit(2);
}

for (const sub of ["packages", "tests"]) {
  cpSync(path.join(here, sub), path.join(target, sub), { recursive: true });
}
console.log(`applied portable List/*.fl overlay (#1195) to ${target}`);
