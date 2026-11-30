#!/usr/bin/env node
// Checks relative Markdown links and `#heading` anchors across the repository's
// documentation (`README.md`, `AGENTS.md`, `CONTRIBUTING.md`, `docs/**/*.md`,
// `tools/**/README.md`). External `http(s)://` and `mailto:` URLs are ignored;
// every relative file path and heading fragment must resolve in this checkout.
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const skipDirs = new Set(["target", "node_modules", ".git", ".flick-lang", "dist", ".flick"]);

export function markdownFiles(dir = root, out = []) {
  for (const name of readdirSync(dir)) {
    if (skipDirs.has(name)) continue;
    const full = path.join(dir, name);
    const st = statSync(full);
    if (st.isDirectory()) markdownFiles(full, out);
    else if (name.endsWith(".md")) out.push(full);
  }
  return out.sort();
}

/** GitHub-compatible heading slug (ASCII + Unicode letters/digits, spaces -> `-`). */
export function githubSlug(rawHeading) {
  const cleaned = rawHeading
    .trim()
    .replace(/`([^`]*)`/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s_-]/gu, "")
    .trim()
    .replace(/\s+/g, "-");
  return cleaned;
}

export function extractAnchors(markdown) {
  const anchors = new Set();
  const counts = new Map();
  let inFence = false;
  for (const rawLine of markdown.split(/\r?\n/)) {
    const trimmed = rawLine.trimStart();
    if (/^(`{3,}|~{3,})/.test(trimmed)) {
      inFence = !inFence;
      continue;
    }
    if (inFence) continue;
    const m = /^#{1,6}\s+(.+?)\s*#*$/.exec(trimmed);
    if (!m) continue;
    const base = githubSlug(m[1]);
    if (!base) continue;
    const seen = counts.get(base) ?? 0;
    counts.set(base, seen + 1);
    anchors.add(seen === 0 ? base : `${base}-${seen}`);
  }
  return anchors;
}

/** Strip fenced and inline code so `[x](y)` inside code snippets is not treated as a Markdown link. */
export function stripCode(markdown) {
  const lines = [];
  let inFence = false;
  for (const rawLine of markdown.split(/\r?\n/)) {
    if (/^\s*(`{3,}|~{3,})/.test(rawLine)) {
      inFence = !inFence;
      lines.push("");
      continue;
    }
    lines.push(inFence ? "" : rawLine.replace(/`[^`]*`/g, ""));
  }
  return lines.join("\n");
}

export function checkMarkdownLinks(files, { repoRoot = root } = {}) {
  const anchorCache = new Map();
  const anchorsFor = (filePath) => {
    let set = anchorCache.get(filePath);
    if (!set) {
      set = extractAnchors(readFileSync(filePath, "utf8"));
      anchorCache.set(filePath, set);
    }
    return set;
  };

  const errors = [];
  const linkRe = /!?\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g;

  for (const file of files) {
    const stripped = stripCode(readFileSync(file, "utf8"));
    const lines = stripped.split("\n");
    for (let idx = 0; idx < lines.length; idx++) {
      const line = lines[idx];
      let match;
      linkRe.lastIndex = 0;
      while ((match = linkRe.exec(line))) {
        const href = match[1];
        if (
          href.startsWith("http://") ||
          href.startsWith("https://") ||
          href.startsWith("mailto:") ||
          href.startsWith("file://")
        ) {
          continue;
        }
        const [relPart, rawHash] = href.split("#", 2);
        const targetPath = relPart === "" ? file : path.resolve(path.dirname(file), decodeURIComponent(relPart));
        if (!existsSync(targetPath)) {
          errors.push(
            `${path.relative(repoRoot, file)}:${idx + 1}: broken relative link \`${href}\` (missing ${path.relative(repoRoot, targetPath)})`,
          );
          continue;
        }
        if (rawHash !== undefined && rawHash !== "") {
          const st = statSync(targetPath);
          const mdFile = st.isDirectory() ? path.join(targetPath, "README.md") : targetPath;
          if (mdFile.endsWith(".md") && existsSync(mdFile)) {
            const slug = decodeURIComponent(rawHash).toLowerCase();
            // Line-range fragments such as `lua-profiles.md#L10-L20` are valid if the lines exist.
            const lineMatch = /^l(\d+)(?:-l?(\d+))?$/i.exec(rawHash);
            if (lineMatch) {
              const total = readFileSync(mdFile, "utf8").split(/\r?\n/).length;
              const end = Number(lineMatch[2] ?? lineMatch[1]);
              if (end > total) {
                errors.push(
                  `${path.relative(repoRoot, file)}:${idx + 1}: line anchor \`#${rawHash}\` exceeds ${total} lines in ${path.relative(repoRoot, mdFile)}`,
                );
              }
            } else if (!anchorsFor(mdFile).has(slug)) {
              errors.push(
                `${path.relative(repoRoot, file)}:${idx + 1}: unknown heading anchor \`#${rawHash}\` in ${path.relative(repoRoot, mdFile)}`,
              );
            }
          }
        }
      }
    }
  }
  return errors;
}

function main(argv = process.argv.slice(2)) {
  const files = argv.length > 0 ? argv.map((f) => path.resolve(f)) : markdownFiles();
  const errors = checkMarkdownLinks(files);
  if (errors.length === 0) {
    console.log(`checked ${files.length} Markdown file(s): all relative links and anchors resolve`);
    return 0;
  }
  for (const err of errors) console.error(`error: ${err}`);
  return 1;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.exit(main());
