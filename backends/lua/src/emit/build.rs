//! A program as the artifacts of a build: one chunk per reached module,
//! each with its source map, in the order they load.
//!
//! - A chunk starts with `local _, ns = ...`: whoever loads it passes the
//!   program's private namespace second, as World of Warcraft passes an
//!   addon's table to each file its `.toc` lists. The chunk puts its module's
//!   table there, `ns["App"] = M`, and defines the reached items into `M` each
//!   after what it uses in the module.
//! - Modules load each after the modules its items use, from the roots'
//!   modules first; a cycle between modules is cut where it closes.
//! - The Lua kernel loads first (`_flick/lua-kernel/*.lua`, then `lang.lua`),
//!   followed by reached module chunks, and optional `_flick/exports.lua`.
//! - A refusal inside a built-in module is reported at the own expression
//!   that reached it, as `check-target` reports what it finds there.

use std::collections::{BTreeMap, BTreeSet};

use flick_backend::{
    Artifact, ArtifactKind, BuildRequest, Diagnostic, Inputs, ModuleRole, Span as SourceSpan,
};
use flick_backend_support::order::post_order;
use flick_backend_support::reach::{self, Key};
use flick_ir::{FileId, ItemKind, Program, Span};

use super::artifacts::{
    CHUNKS, EXPORTS_CHUNK, KERNEL_CHUNKS, RUNNER, TEST_ENTRY, artifact, kernel_path,
    kernel_prologue, love_game_main, love_main, module_path, prologue, read_texts, source_map,
    test_entry,
};
use super::ast::{Block, Stmt, StmtKind};
use super::cache::{BuildCacheContext, CacheKey, OptimizationCache};
use super::cost::{OptimizationReport, bridge, finalize_module_chunks};
use super::love_bundle::{self, LoveBundleOptions};
use super::lower::Lowering;
use super::print::{self, Printed};
use super::sync_analysis::SyncAnalysis;
use super::wow::{self, SOURCEMAP_CHUNK};
use super::{Refusal, Target};
use crate::exports;
use crate::kernel;
use crate::opt::{LuaOptPlan, OptimizationReport as IrOptReport};
use crate::profiles;
use crate::reach::{Blame, Reached};
use crate::refusal;

/// What the build knows of the program.
struct Plan<'p> {
    program: &'p Program,
    reached: &'p Reached,
    builtin: BTreeSet<&'p str>,
    /// Every top-level name, by module and name.
    index: BTreeMap<Key, (usize, usize)>,
}

impl Plan<'_> {
    /// The reached items `at` uses.
    fn uses(&self, at: (usize, usize)) -> Vec<(usize, usize)> {
        let mut keys = Vec::new();
        reach::uses(&self.program.modules[at.0].items[at.1], &mut keys);
        let mut out: Vec<(usize, usize)> = (keys.iter())
            .filter_map(|key| self.index.get(key).copied())
            .filter(|at| self.reached.contains_key(at))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The reached items of module `m`, in index order.
    fn items(&self, m: usize) -> Vec<usize> {
        (self.reached.keys())
            .filter(|&&(mi, _)| mi == m)
            .map(|&(_, i)| i)
            .collect()
    }

    /// The reached modules, each after those its items use.
    fn modules(&self, request: &BuildRequest) -> Vec<usize> {
        let program = self.program;
        let by_name = |name: &str| program.modules.iter().position(|m| m.name == name);
        let roots = (request.entries.iter().map(|e| &e.symbol))
            .chain(&request.test_roots)
            .chain(request.exports.iter().map(|e| &e.symbol))
            .filter_map(|s| by_name(&s.module));
        let reached: BTreeSet<usize> = self.reached.keys().map(|&(m, _)| m).collect();
        let starts: Vec<usize> = roots.chain(reached.iter().copied()).collect();
        let mut deps = |m: usize| {
            let mut out: Vec<usize> = (self.items(m).into_iter())
                .flat_map(|i| self.uses((m, i)))
                .map(|(mi, _)| mi)
                .filter(|&mi| mi != m)
                .collect();
            out.sort_unstable();
            out.dedup();
            out
        };
        post_order(program.modules.len(), starts, &mut deps)
            .into_iter()
            .filter(|m| reached.contains(m))
            .collect()
    }

    /// The reached items of module `m`, each after what it uses in `m`.
    fn order(&self, m: usize) -> Vec<usize> {
        let items = self.items(m);
        let mut deps = |i: usize| {
            (self.uses((m, i)).into_iter())
                .filter(|&(mi, _)| mi == m)
                .map(|(_, j)| j)
                .collect()
        };
        post_order(self.program.modules[m].items.len(), items, &mut deps)
    }

    /// `refused` of module `m` as a diagnostic: at its own span in an own
    /// module, and in a built-in one at the own expression that reached
    /// the item it is in.
    fn locate(&self, m: usize, refused: Refusal) -> Diagnostic {
        let module = &self.program.modules[m];
        if !self.builtin.contains(module.name.as_str()) {
            return refused.diagnostic();
        }
        let blame = (module.items.iter().enumerate())
            .filter(|(_, item)| {
                item.span.file == refused.span.file
                    && item.span.start <= refused.span.start
                    && refused.span.end <= item.span.end
            })
            .find_map(|(i, _)| self.reached.get(&(m, i)).cloned().flatten())
            .or_else(|| (self.items(m).iter()).find_map(|&i| self.reached[&(m, i)].clone()));
        match blame {
            Some(Blame { span, via }) => refusal(
                refused.message,
                Some(SourceSpan {
                    file: span.file.index(),
                    start: span.start,
                    end: span.end,
                }),
                vec![format!("reached through `{via}`")],
            ),
            None => refusal(
                refused.message,
                None,
                vec![format!("in the built-in module `{}`", module.name)],
            ),
        }
    }
}

/// The chunk(s) of module `m`, optimization report, and any target refusals.
#[allow(clippy::too_many_arguments)]
fn module_chunks(
    plan: &Plan<'_>,
    m: usize,
    lowering: &mut Lowering<'_>,
    ir_opt: Option<&IrOptReport>,
    target: &Target<'_>,
    profile: Option<&'static profiles::HostProfile>,
    key_ctx: Option<&mut BuildCacheContext>,
    cache: Option<&mut OptimizationCache>,
    errors: &mut Vec<Diagnostic>,
) -> (Vec<(String, Printed)>, OptimizationReport) {
    let module = &plan.program.modules[m];
    let order = plan.order(m);
    let span = module.items[order[0]].span;
    if !module.initialization.is_empty() {
        let message = format!(
            "the lexical module prefixes of `{}` are not available on the {} target yet: \
             their values need per-item initialization, which the Lua chunks do not have",
            module.name, target.name
        );
        errors.push(plan.locate(m, Refusal { message, span }));
    }
    let path = module_path(&module.name, plan.builtin.contains(module.name.as_str()));
    if target.name == "lua/love" && path.eq_ignore_ascii_case("main.lua") {
        let message = format!(
            "the module `{}` is not available on the lua/love target: its chunk would be \
             the game's `main.lua`, which loads the chunks",
            module.name
        );
        errors.push(plan.locate(m, Refusal { message, span }));
    }
    if target.name == "lua/love" && path.eq_ignore_ascii_case("conf.lua") {
        let message = format!(
            "the module `{}` is not available on the lua/love target: its chunk would \
             collide with LÖVE's early-initialization `conf.lua`",
            module.name
        );
        errors.push(plan.locate(m, Refusal { message, span }));
    }
    let preambles: Vec<Stmt> = module
        .preambles
        .iter()
        .map(|p| Stmt::new(StmtKind::Raw(p.code.clone()), p.span))
        .collect();
    let aliases = lowering.module_aliases(m, &order, span);
    let mark = lowering.refusals().len();
    let (item_groups, backed_off) =
        bridge::lower_module_items(module, &order, m, span, lowering, target, profile);
    let refused = lowering.refusals()[mark..].to_vec();
    let key = key_ctx.map(|ctx| CacheKey::compute(&ctx.inputs_for_module(plan.program, m, &order)));
    if !refused.is_empty() {
        errors.extend(refused.into_iter().map(|r| plan.locate(m, r)));
        let mut block = Block::default();
        for s in prologue(&module.name, span)
            .into_iter()
            .chain(preambles)
            .chain(aliases)
            .chain(item_groups.into_iter().flatten())
        {
            block.push(s);
        }
        let report = OptimizationReport {
            module: module.name.clone(),
            cache_key: key.map_or_else(String::new, |k| k.0),
            ..OptimizationReport::default()
        };
        return (vec![(path, print::chunk(&block))], report);
    }

    let collect_decisions = key.is_some();
    let (printed_chunks, limit_refusals, mut report) = finalize_module_chunks(
        plan.program,
        m,
        &path,
        span,
        &preambles,
        &aliases,
        item_groups,
        target,
        profile,
        key,
        cache,
    );
    if target.release && collect_decisions {
        bridge::record_cross_lane_decisions(
            plan.program,
            m,
            lowering.opt_plan(),
            ir_opt,
            target.dialect,
            profile,
            report.cache_hits > 0,
            &backed_off,
            &mut report,
        );
    }
    errors.extend(limit_refusals.into_iter().map(|r| plan.locate(m, r)));
    (printed_chunks, report)
}

/// Emits `_flick/lua-kernel/lang.lua` and optional `_flick/exports.lua`.
fn emit_support_chunks(
    lowering: &mut Lowering<'_>,
    valid_exports: &[exports::ValidExport<'_>],
    errors: &mut Vec<Diagnostic>,
) -> (String, Option<String>) {
    let span = Span::new(FileId::new(0), 0, 0);
    let mark = lowering.refusals().len();
    let lang = {
        let mut block = Block::default();
        for stmt in kernel_prologue(span).into_iter().chain(lowering.lang(span)) {
            block.push(stmt);
        }
        print::chunk(&block).code
    };
    let refused = lowering.refusals()[mark..].iter();
    errors.extend(refused.map(|r| refusal(r.message.clone(), None, vec![])));
    let exports_chunk = (!valid_exports.is_empty()).then(|| {
        let mark = lowering.refusals().len();
        let mut block = Block::default();
        for stmt in kernel_prologue(span)
            .into_iter()
            .chain(lowering.exports(valid_exports, span))
        {
            block.push(stmt);
        }
        let refused = lowering.refusals()[mark..].iter();
        errors.extend(refused.map(|r| r.clone().diagnostic()));
        print::chunk(&block).code
    });
    (lang, exports_chunk)
}

/// Locates the primary entry `(module, symbol)` for `format = "love"`:
/// uses `request.entries` when populated, otherwise falls back to the own
/// module defining `main` (which is how `kind = "library"` builds pass roots).
fn love_entry<'a>(program: &'a Program, request: &'a BuildRequest) -> Option<(&'a str, &'a str)> {
    request
        .entries
        .first()
        .map(|e| (e.symbol.module.as_str(), e.symbol.name.as_str()))
        .or_else(|| {
            request
                .modules
                .iter()
                .filter(|m| m.role == ModuleRole::Own)
                .find_map(|m| {
                    let module = program.modules.iter().find(|pm| pm.name == m.name)?;
                    let has_main = module.items.iter().any(
                        |item| matches!(&item.kind, ItemKind::Value { name, .. } if name == "main"),
                    );
                    has_main.then_some((m.name.as_str(), "main"))
                })
        })
}

/// Appends target-specific entry points (LÖVE `main.lua`, `conf.lua`, assets,
/// deterministic `.love` archive, and test runner chunks) to `artifacts`.
#[allow(clippy::too_many_arguments)]
fn append_entry_artifacts(
    program: &Program,
    target: &Target<'_>,
    love_opts: &LoveBundleOptions,
    request: &BuildRequest,
    paths: &[String],
    suites: Option<&[&str]>,
    inputs: &mut dyn Inputs,
    artifacts: &mut Vec<Artifact>,
) -> Result<(), Vec<Diagnostic>> {
    if target.name == "lua/love" {
        let main = if love_opts.enabled && suites.is_none() {
            love_game_main(paths, love_entry(program, request))
        } else {
            love_main(paths)
        };
        artifacts.push(artifact("main.lua".into(), ArtifactKind::Source, main));
        if love_opts.enabled && suites.is_none() {
            love_bundle::append_bundle_artifacts(love_opts, request, inputs, artifacts)?;
        }
    }
    if let Some(suites) = suites {
        let (name, runner) = RUNNER;
        artifacts.push(artifact(
            kernel_path(name),
            ArtifactKind::Source,
            runner.to_owned(),
        ));
        artifacts.push(artifact(
            TEST_ENTRY.into(),
            ArtifactKind::Source,
            test_entry(suites),
        ));
    }
    Ok(())
}

/// Builds `program` and also returns per-module optimization & VM-limit reports.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn build_with_report(
    program: &Program,
    request: &BuildRequest,
    reached: &Reached,
    target: &Target<'_>,
    suites: Option<&[&str]>,
    inputs: &mut dyn Inputs,
) -> Result<(Vec<Artifact>, Vec<OptimizationReport>), Vec<Diagnostic>> {
    build_with_plan(
        program, request, reached, target, suites, None, None, true, inputs,
    )
}

/// Builds `program` incorporating `#836`/`#837` IR optimization telemetry and
/// reusing an optional precomputed [`LuaOptPlan`]. When `collect_reports` is
/// `true`, computes deterministic SHA-256 cache keys and full optimization
/// explanation reports.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_with_plan(
    program: &Program,
    request: &BuildRequest,
    reached: &Reached,
    target: &Target<'_>,
    suites: Option<&[&str]>,
    ir_opt: Option<&IrOptReport>,
    opt_plan: Option<LuaOptPlan>,
    collect_reports: bool,
    inputs: &mut dyn Inputs,
) -> Result<(Vec<Artifact>, Vec<OptimizationReport>), Vec<Diagnostic>> {
    let mut index = BTreeMap::new();
    for (mi, module) in program.modules.iter().enumerate() {
        for (ii, item) in module.items.iter().enumerate() {
            for name in reach::defined(item) {
                index.insert((module.name.clone(), name), (mi, ii));
            }
        }
    }
    let plan = Plan {
        program,
        reached,
        builtin: (request.modules.iter())
            .filter(|m| m.role == ModuleRole::Builtin)
            .map(|m| m.name.as_str())
            .collect(),
        index,
    };
    let sync = SyncAnalysis::analyze_reached(program, &kernel::table(), Some(reached));
    let love_opts: LoveBundleOptions = love_bundle::parse_options(request)?;
    let valid_exports = exports::validate(program, request, &sync)?;
    let profile = profiles::find(&request.target.environment.platform);
    let wow_opts = if profile.is_some_and(profiles::HostProfile::is_wow) {
        Some(wow::parse_wow_options(request)?)
    } else {
        None
    };
    let mut errors: Vec<Diagnostic> = Vec::new();
    let mut lowering =
        Lowering::with_sync_and_plan(program, target, &plan.builtin, sync, profile, opt_plan);
    let mut key_ctx = collect_reports.then(|| {
        BuildCacheContext::new(
            program,
            reached,
            request,
            target.dialect,
            profile,
            target.name,
        )
    });
    let mut cache = collect_reports.then(OptimizationCache::default);
    let mut chunks: Vec<(String, Printed)> = Vec::new();
    let mut reports: Vec<OptimizationReport> = Vec::new();
    for m in plan.modules(request) {
        let (part_chunks, report) = module_chunks(
            &plan,
            m,
            &mut lowering,
            ir_opt,
            target,
            profile,
            key_ctx.as_mut(),
            cache.as_mut(),
            &mut errors,
        );
        chunks.extend(part_chunks);
        reports.push(report);
    }
    let (lang, exports_chunk) = emit_support_chunks(&mut lowering, &valid_exports, &mut errors);
    if !errors.is_empty() {
        let mut seen = BTreeSet::new();
        errors.retain(|d| {
            let span = d.span.as_ref().map(|s| (s.file, s.start, s.end));
            seen.insert((d.message.clone(), span))
        });
        return Err(errors);
    }
    let texts = read_texts(&chunks, request, inputs)?;
    let artifacts = package_artifacts(
        program,
        chunks,
        lang,
        exports_chunk,
        &texts,
        request,
        target,
        profile,
        wow_opts.as_ref(),
        &love_opts,
        suites,
        inputs,
    )?;
    Ok((artifacts, reports))
}

#[allow(clippy::too_many_arguments)]
fn package_artifacts(
    program: &Program,
    chunks: Vec<(String, Printed)>,
    lang: String,
    exports_chunk: Option<String>,
    texts: &BTreeMap<u32, String>,
    request: &BuildRequest,
    target: &Target<'_>,
    profile: Option<&'static profiles::HostProfile>,
    wow_opts: Option<&wow::WowAddonOptions>,
    love_opts: &LoveBundleOptions,
    suites: Option<&[&str]>,
    inputs: &mut dyn Inputs,
) -> Result<Vec<Artifact>, Vec<Diagnostic>> {
    let mut artifacts = Vec::with_capacity(2 * chunks.len() + KERNEL_CHUNKS.len() + 7);
    let mut paths = Vec::with_capacity(chunks.len() + KERNEL_CHUNKS.len() + 3);
    for &(name, text) in KERNEL_CHUNKS {
        paths.push(kernel_path(name));
        artifacts.push(artifact(
            kernel_path(name),
            ArtifactKind::Source,
            text.to_owned(),
        ));
    }
    paths.push(kernel_path("lang"));
    artifacts.push(artifact(kernel_path("lang"), ArtifactKind::Source, lang));
    if let Some(opts) = wow_opts {
        let sm = wow::sourcemap_chunk(&chunks, request, &opts.addon_name);
        paths.push(SOURCEMAP_CHUNK.into());
        artifacts.push(artifact(SOURCEMAP_CHUNK.into(), ArtifactKind::Source, sm));
    }
    for (path, printed) in &chunks {
        let map = source_map(path, printed, request, texts);
        artifacts.push(artifact(
            path.clone(),
            ArtifactKind::Source,
            printed.code.clone(),
        ));
        artifacts.push(artifact(
            format!("{path}.map"),
            ArtifactKind::SourceMap,
            map,
        ));
    }
    paths.extend(chunks.into_iter().map(|(path, _)| path));
    if let Some(exports_code) = exports_chunk {
        paths.push(EXPORTS_CHUNK.into());
        artifacts.push(artifact(
            EXPORTS_CHUNK.into(),
            ArtifactKind::Source,
            exports_code,
        ));
    }
    let order = paths.iter().fold(String::new(), |mut order, path| {
        order.push_str(path);
        order.push('\n');
        order
    });
    artifacts.push(artifact(CHUNKS.into(), ArtifactKind::Metadata, order));
    if let (Some(opts), Some(prof)) = (wow_opts, profile) {
        let toc = wow::toc_file(opts, prof, &paths);
        artifacts.push(artifact(opts.toc_path(), ArtifactKind::Metadata, toc));
    }
    append_entry_artifacts(
        program,
        target,
        love_opts,
        request,
        &paths,
        suites,
        inputs,
        &mut artifacts,
    )?;
    Ok(artifacts)
}
