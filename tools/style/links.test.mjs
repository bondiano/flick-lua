import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";

import { checkMarkdownLinks, extractAnchors } from "./links.mjs";

test("extractAnchors produces GitHub slugs and skips fenced code", () => {
  const md = [
    "# Title (`flick/lua`)",
    "```sh",
    "# Not A Heading",
    "```",
    "## Sub Section",
    "## Sub Section",
  ].join("\n");
  assert.deepEqual([...extractAnchors(md)], ["title-flicklua", "sub-section", "sub-section-1"]);
});

test("checkMarkdownLinks catches missing files and bad anchors while ignoring code blocks", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "flick-lua-links-"));
  try {
    const target = path.join(dir, "guide.md");
    const doc = path.join(dir, "README.md");
    writeFileSync(target, "# Getting Started\n\nHello.\n");
    writeFileSync(
      doc,
      [
        "# Overview",
        "Good: [guide](guide.md#getting-started) and [line](guide.md#L1-L3).",
        "Ignored in code: `[missing](nope.md)`",
        "```md",
        "[also ignored](nope2.md)",
        "```",
        "Bad file: [missing](missing.md)",
        "Bad anchor: [wrong](guide.md#does-not-exist)",
      ].join("\n"),
    );
    const errors = checkMarkdownLinks([doc, target], { repoRoot: dir });
    assert.equal(errors.length, 2);
    assert.match(errors[0], /missing\.md/);
    assert.match(errors[1], /does-not-exist/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
