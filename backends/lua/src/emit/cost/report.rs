//! Structured optimization explanations and module-level VM-limit protection
//! finalizer used by `emit::build`.

use std::fmt::Write as _;

use flick_ir::{Program, Span};

use super::super::ast::Stmt;
use super::super::cache::{CacheKey, CachedOutcome, OptimizationCache};
use super::super::outline;
use super::super::print::{self, Printed};
use super::super::{Refusal, Target, limits};
use super::{DecisionKind, optimize_module_items};
use crate::profiles::HostProfile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OptimizationDecision {
    pub kind: DecisionKind,
    pub site: String,
    pub accepted: bool,
    pub reason: String,
    pub compile_work_units: u64,
    pub before_bytes: usize,
    pub after_bytes: usize,
    pub fallback_retained: bool,
    pub cached: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OptimizationReport {
    pub module: String,
    pub profile: String,
    pub dialect: String,
    pub cache_key: String,
    pub decisions: Vec<OptimizationDecision>,
    pub compile_work_units: u64,
    pub emitted_bytes: usize,
    pub emitted_chunks: usize,
    pub peak_locals_before: usize,
    pub peak_locals_after: usize,
    pub peak_registers_before: usize,
    pub peak_registers_after: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
}

#[allow(dead_code)]
impl OptimizationReport {
    pub(crate) fn to_summary_lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "lua-opt module={} profile={} dialect={} chunks={} bytes={} locals={}->{} regs={}->{} work={} cache={}/{}",
            self.module,
            self.profile,
            self.dialect,
            self.emitted_chunks,
            self.emitted_bytes,
            self.peak_locals_before,
            self.peak_locals_after,
            self.peak_registers_before,
            self.peak_registers_after,
            self.compile_work_units,
            self.cache_hits,
            self.cache_hits + self.cache_misses,
        )];
        for d in &self.decisions {
            let tag = if d.accepted { "accept" } else { "decline" };
            lines.push(format!(
                "  [{tag}] {} at {}: {} (bytes {}->{}, work={}, fallback={}, cached={})",
                d.kind.as_str(),
                d.site,
                d.reason,
                d.before_bytes,
                d.after_bytes,
                d.compile_work_units,
                d.fallback_retained,
                d.cached,
            ));
        }
        lines
    }

    pub(crate) fn to_json(&self) -> String {
        let mut out = String::new();
        let _ = write!(
            out,
            "{{\"module\":\"{}\",\"profile\":\"{}\",\"dialect\":\"{}\",\"cache_key\":\"{}\",\"emitted_chunks\":{},\"emitted_bytes\":{},\"compile_work_units\":{},\"peak_locals_before\":{},\"peak_locals_after\":{},\"peak_registers_before\":{},\"peak_registers_after\":{},\"cache_hits\":{},\"cache_misses\":{},\"decisions\":[",
            esc(&self.module),
            esc(&self.profile),
            esc(&self.dialect),
            esc(&self.cache_key),
            self.emitted_chunks,
            self.emitted_bytes,
            self.compile_work_units,
            self.peak_locals_before,
            self.peak_locals_after,
            self.peak_registers_before,
            self.peak_registers_after,
            self.cache_hits,
            self.cache_misses,
        );
        for (i, d) in self.decisions.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"kind\":\"{}\",\"site\":\"{}\",\"accepted\":{},\"reason\":\"{}\",\"compile_work_units\":{},\"before_bytes\":{},\"after_bytes\":{},\"fallback_retained\":{},\"cached\":{}}}",
                d.kind.as_str(),
                esc(&d.site),
                d.accepted,
                esc(&d.reason),
                d.compile_work_units,
                d.before_bytes,
                d.after_bytes,
                d.fallback_retained,
                d.cached,
            );
        }
        out.push_str("]}");
        out
    }
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Runs release-mode slot reuse, guarded outlining, multi-chunk partitioning,
/// final VM-limit verification, and deterministic cache bookkeeping.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_module_chunks(
    program: &Program,
    module_idx: usize,
    base_path: &str,
    span: Span,
    preambles: &[Stmt],
    aliases: &[Stmt],
    mut item_groups: Vec<Vec<Stmt>>,
    target: &Target<'_>,
    profile: Option<&'static HostProfile>,
    key: Option<CacheKey>,
    cache: Option<&mut OptimizationCache>,
) -> (Vec<(String, Printed)>, Vec<Refusal>, OptimizationReport) {
    let module_name = &program.modules[module_idx].name;
    let cached_hit = key
        .as_ref()
        .zip(cache.as_deref())
        .is_some_and(|(k, c)| c.get(k).is_some());
    let should_opt = key
        .as_ref()
        .zip(cache.as_deref())
        .is_none_or(|(k, c)| c.should_retry(k));
    let mut report = OptimizationReport {
        module: module_name.clone(),
        profile: profile.map_or_else(|| target.name.to_owned(), |p| p.id.to_owned()),
        dialect: target.dialect.id.to_owned(),
        cache_key: key.as_ref().map_or_else(String::new, |k| k.0.clone()),
        cache_hits: usize::from(cached_hit),
        cache_misses: usize::from(!cached_hit),
        ..OptimizationReport::default()
    };

    let (slots_reused, helpers_created) = if target.release && should_opt {
        optimize_module_items(
            program,
            module_idx,
            module_name,
            span,
            target.dialect,
            profile,
            &mut item_groups,
            cached_hit,
            &mut report,
        )
    } else {
        (0, 0)
    };

    let part = outline::partition_module_chunks(
        module_name,
        base_path,
        span,
        preambles,
        aliases,
        item_groups,
        target.dialect,
    );
    if part.split_count > 0 || part.decline.is_some() {
        let (accepted, reason, work) = match part.decline {
            Some(d) => (false, d.as_str().to_owned(), 1),
            None => (
                true,
                format!("split into {} chunks", part.chunks.len()),
                part.chunks.len() as u64,
            ),
        };
        report.decisions.push(OptimizationDecision {
            kind: DecisionKind::PartitionChunk,
            site: module_name.clone(),
            accepted,
            reason,
            compile_work_units: work,
            before_bytes: 0,
            after_bytes: 0,
            fallback_retained: !accepted,
            cached: cached_hit,
        });
    }

    let mut printed_chunks = Vec::with_capacity(part.chunks.len());
    let mut refusals = Vec::new();
    for (part_path, block) in part.chunks {
        let (over, metrics) = limits::analyze(&block, span, target.dialect);
        report.peak_locals_after = report.peak_locals_after.max(metrics.max_function_locals);
        report.peak_registers_after = report
            .peak_registers_after
            .max(metrics.max_function_registers);
        if !target.release {
            report.peak_locals_before = report.peak_locals_after;
            report.peak_registers_before = report.peak_registers_after;
        }
        refusals.extend(over);
        let printed = print::chunk(&block);
        report.emitted_bytes += printed.code.len();
        printed_chunks.push((part_path, printed));
    }
    report.emitted_chunks = printed_chunks.len();

    if let (Some(k), Some(c)) = (key, cache) {
        if refusals.is_empty() {
            c.insert(
                k,
                CachedOutcome {
                    slots_reused,
                    outlined_helpers: helpers_created,
                    split_chunks: part.split_count,
                    peak_locals: report.peak_locals_after,
                    peak_registers: report.peak_registers_after,
                },
            );
        } else {
            c.record_failure(&k);
        }
    }
    (printed_chunks, refusals, report)
}
