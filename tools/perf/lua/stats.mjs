// Statistical aggregation, equal-work verification, luac bytecode counters,
// and budget evaluation for the reproducible Lua performance harness (#840).

export function percentile(sorted, p) {
  if (sorted.length === 0) return NaN;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return sorted[idx];
}

export function round(value, digits = 4) {
  if (!Number.isFinite(value)) return value;
  const scale = 10 ** digits;
  return Math.round(value * scale) / scale;
}

/** Summarize raw millisecond samples with median, tail percentiles, and noise/IQR. */
export function summarizeSamples(samples) {
  if (!Array.isArray(samples) || samples.length === 0) {
    throw new Error("summarizeSamples requires at least one sample");
  }
  const sorted = [...samples].sort((a, b) => a - b);
  const mean = sorted.reduce((acc, x) => acc + x, 0) / sorted.length;
  const variance = sorted.reduce((acc, x) => acc + (x - mean) ** 2, 0) / sorted.length;
  const stddev = Math.sqrt(variance);
  const p25 = percentile(sorted, 25);
  const p50 = percentile(sorted, 50);
  const p75 = percentile(sorted, 75);
  const p95 = percentile(sorted, 95);
  const p99 = percentile(sorted, 99);
  return {
    count: sorted.length,
    min_ms: round(sorted[0]),
    p25_ms: round(p25),
    p50_ms: round(p50),
    p75_ms: round(p75),
    p95_ms: round(p95),
    p99_ms: round(p99),
    max_ms: round(sorted[sorted.length - 1]),
    iqr_ms: round(p75 - p25),
    mean_ms: round(mean),
    stddev_ms: round(stddev),
    cv_pct: mean > 0 ? round((stddev / mean) * 100, 2) : 0,
  };
}

/**
 * Verify equal-work checksums and trace digests across reference (debug),
 * optimized (release), and equivalent handwritten Lua implementations.
 */
export function verifyEqualWork(workload, entries) {
  if (entries.length < 2) return { ok: true, checksum: entries[0]?.checksum, trace_digest: entries[0]?.trace_digest };
  const ref = entries[0];
  const mismatches = [];
  for (const entry of entries.slice(1)) {
    if (String(entry.checksum) !== String(ref.checksum)) {
      mismatches.push(
        `${workload}: checksum mismatch between ${ref.impl} (${ref.checksum}) and ${entry.impl} (${entry.checksum})`,
      );
    }
    if (String(entry.trace_digest) !== String(ref.trace_digest)) {
      mismatches.push(
        `${workload}: trace_digest mismatch between ${ref.impl} (${ref.trace_digest}) and ${entry.impl} (${entry.trace_digest})`,
      );
    }
  }
  return { ok: mismatches.length === 0, checksum: ref.checksum, trace_digest: ref.trace_digest, mismatches };
}

/** Parse `luac -p -l` listing to count static NEWTABLE, CLOSURE, CALL, TAILCALL, and instructions. */
export function parseLuacStats(listing) {
  let instructions = 0;
  let newtable = 0;
  let closure = 0;
  let call = 0;
  let tailcall = 0;
  for (const line of listing.split("\n")) {
    const m = /^\s+\d+\s+\[\d+\]\s+([A-Z0-9]+)\b/.exec(line);
    if (!m) continue;
    instructions++;
    switch (m[1]) {
      case "NEWTABLE":
        newtable++;
        break;
      case "CLOSURE":
        closure++;
        break;
      case "CALL":
        call++;
        break;
      case "TAILCALL":
        tailcall++;
        break;
    }
  }
  return { instructions, newtable, closure, call, tailcall };
}

/** Pick CPU-specific runner override when present, otherwise the metric's own budget. */
export function selectBudget(entry, cpu = "") {
  const [model, own] = Object.entries(entry.runners ?? {}).find(([m]) => cpu.startsWith(m)) ?? [];
  return own === undefined ? entry : { ...entry, budget: own.budget, runner: model };
}

/** Evaluate measured Lua metrics against ratcheted budgets in tools/perf/lua/budgets.json. */
export function evaluateLuaBudgets(measured, budgets, cpu = "") {
  const rows = [];
  const errors = [];
  const notes = [];
  for (const [metric, rawEntry] of Object.entries(budgets)) {
    const entry = selectBudget(rawEntry, cpu);
    const value = measured[metric];
    const better = entry.better ?? "lower";
    const unit = entry.unit ?? "";
    const tolerance = entry.tolerance ?? 0;
    if (!Number.isFinite(value)) {
      errors.push(`${metric} was not measured`);
      rows.push({ metric, value: null, unit, budget: entry.budget, pass: false });
      continue;
    }
    let failed = false;
    if (entry.budget !== null && entry.budget !== undefined) {
      const limit = better === "lower" ? entry.budget * (1 + tolerance) : entry.budget * (1 - tolerance);
      failed = better === "lower" ? value > limit : value < limit;
      if (failed) {
        errors.push(
          `${metric} is ${value} ${unit}, past its budget of ${entry.budget} ${unit} (±${Math.round(tolerance * 100)}%)`,
        );
      } else if (entry.budget > 0) {
        const far =
          better === "lower"
            ? value * (1 + 2 * tolerance) < entry.budget
            : value > entry.budget * (1 + 2 * tolerance);
        if (far) {
          notes.push(`${metric} (${value} ${unit}) is well within budget ${entry.budget} ${unit}`);
        }
      }
    }
    rows.push({ metric, value, unit, budget: entry.budget, tolerance, pass: !failed });
  }
  return { rows, errors, notes };
}

/** Format recorded baseline JSON compactly (keeping leaf impl rows on one line so file stays <= 20 KB). */
export function formatCompactBaseline(report) {
  const inline = (obj) => JSON.stringify(obj);
  const lines = ["{"];
  const topKeys = ["metadata", "host_coverage", "wow_addon_packages", "wow_profiler_guard", "tracked_metrics"];
  for (const key of topKeys) {
    lines.push(`  ${JSON.stringify(key)}: ${JSON.stringify(report[key], null, 2).replace(/\n/g, "\n  ")},`);
  }
  lines.push('  "workloads": {');
  const wEntries = Object.entries(report.workloads);
  wEntries.forEach(([wName, w], wi) => {
    lines.push(`    ${JSON.stringify(wName)}: {`);
    lines.push(`      "kind": ${JSON.stringify(w.kind)}, "work_n": ${w.work_n},`);
    lines.push(`      "equal_work": ${inline(w.equal_work)},`);
    lines.push(`      "build": ${inline(w.build)},`);
    lines.push('      "hosts": {');
    const hEntries = Object.entries(w.hosts);
    hEntries.forEach(([hName, impls], hi) => {
      lines.push(`        ${JSON.stringify(hName)}: {`);
      const iEntries = Object.entries(impls);
      iEntries.forEach(([iName, m], ii) => {
        lines.push(`          ${JSON.stringify(iName)}: ${inline(m)}${ii + 1 < iEntries.length ? "," : ""}`);
      });
      lines.push(`        }${hi + 1 < hEntries.length ? "," : ""}`);
    });
    lines.push("      }");
    lines.push(`    }${wi + 1 < wEntries.length ? "," : ""}`);
  });
  lines.push("  }");
  lines.push("}");
  return `${lines.join("\n")}\n`;
}
