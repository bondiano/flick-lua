//! Per-phrase Lua chunk emission and incremental built-in delta chunks.

use std::collections::{BTreeMap, BTreeSet};

use flick_backend::session::{PhraseOutput, PhraseRequest};
use flick_backend::{Artifact, ArtifactKind, Diagnostic, OptionValue, Span as SourceSpan};
use flick_backend_support::order::post_order;
use flick_backend_support::reach::{self as ir_reach, Key};
use flick_ir::{FileId, Program, Span};

use super::check::check_phrase;
use super::rewrite::{emit_phrase_with_sourcemap, prepare_phrase_module};
use super::{option_str, select_dialect};
use crate::emit::ast::{
    BinOp, Block, Expr as LuaExpr, ExprKind as LuaExprKind, Name as LuaName, Stmt as LuaStmt,
    StmtKind as LuaStmtKind,
};
use crate::emit::lower::Lowering;
use crate::emit::names::{MODULE, NAMESPACE};
use crate::emit::print::{self, Printed};
use crate::emit::{self, Refusal, Target, limits};
use crate::reach::{Blame, Reached};
use crate::refusal;

pub(super) fn emit_phrase(request: &PhraseRequest) -> Result<PhraseOutput, Vec<Diagnostic>> {
    let dialect = select_dialect(&[], &request.options)?;
    let mut program = Program::from_cbor(&request.program).map_err(|e| {
        vec![refusal(
            format!("failed to decode phrase IR: {e}"),
            None,
            vec![],
        )]
    })?;

    let Some(phrase_pos) = program
        .modules
        .iter()
        .position(|m| m.name == request.module)
    else {
        return Err(vec![refusal(
            format!("phrase IR does not contain module `{}`", request.module),
            None,
            vec![],
        )]);
    };

    let (extra_tail, entry_symbol) =
        prepare_phrase_module(&mut program.modules[phrase_pos], request);

    let prior_modules: BTreeSet<&str> = request
        .prior_phrases
        .iter()
        .map(|p| p.module.as_str())
        .collect();
    let builtins: BTreeSet<&str> = program
        .modules
        .iter()
        .filter(|m| m.name != request.module && !prior_modules.contains(m.name.as_str()))
        .map(|m| m.name.as_str())
        .collect();

    let reached = check_phrase(&program, phrase_pos, &prior_modules, &builtins, dialect)?;

    let target = Target {
        name: "lua/repl",
        dialect,
        release: false,
    };
    let index = build_item_index(&program);
    let mut lowering = Lowering::new(&program, &target, &builtins);
    let mut errors: Vec<Diagnostic> = Vec::new();

    let seq = option_str(&request.options, "session.chunk_seq").unwrap_or("0");
    let mut artifacts: Vec<Artifact> = Vec::new();
    let mut dep_paths: Vec<String> = Vec::new();

    emit_lang_chunk(
        seq,
        &mut lowering,
        &mut errors,
        &mut dep_paths,
        &mut artifacts,
    );

    let builtin_order = ordered_builtin_modules(&program, phrase_pos, &reached, &index, &builtins);
    for m in builtin_order {
        let module = &program.modules[m];
        let printed = emit_module_chunk(
            &program,
            m,
            &reached,
            &index,
            &mut lowering,
            &target,
            true,
            &mut errors,
        );
        let path = format!("_flick/{}_c{seq}.lua", module.name.replace('.', "/"));
        dep_paths.push(path.clone());
        artifacts.push(emit::artifact(path, ArtifactKind::Source, printed.code));
    }

    let phrase_path = phrase_chunk_path(&request.module, &request.options);
    let phrase_printed = emit_module_chunk(
        &program,
        phrase_pos,
        &reached,
        &index,
        &mut lowering,
        &target,
        false,
        &mut errors,
    );
    dedup_errors(errors)?;

    let mut phrase_code = phrase_printed.code.clone();
    if !extra_tail.is_empty() {
        phrase_code.push_str(&extra_tail);
    }

    emit_phrase_with_sourcemap(
        &phrase_path,
        phrase_code,
        &phrase_printed,
        &request.options,
        &mut artifacts,
    );
    push_deps_manifest(&phrase_path, &dep_paths, &mut artifacts);
    artifacts.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(PhraseOutput {
        artifacts,
        entry_artifact: phrase_path,
        entry_symbol,
        diagnostics: Vec::new(),
    })
}

fn emit_lang_chunk(
    seq: &str,
    lowering: &mut Lowering<'_>,
    errors: &mut Vec<Diagnostic>,
    dep_paths: &mut Vec<String>,
    artifacts: &mut Vec<Artifact>,
) {
    let lang_mark = lowering.refusals().len();
    let span = Span::new(FileId::new(0), 0, 0);
    let lang_stmts = lowering.lang(span);
    errors.extend(
        lowering.refusals()[lang_mark..]
            .iter()
            .map(|r| refusal(r.message.clone(), None, vec![])),
    );
    if !lang_stmts.is_empty() {
        let mut block = Block::default();
        for stmt in emit::kernel_prologue(span).into_iter().chain(lang_stmts) {
            block.push(stmt);
        }
        let lang_path = format!("_flick/lua-kernel/lang_c{seq}.lua");
        dep_paths.push(lang_path.clone());
        artifacts.push(emit::artifact(
            lang_path,
            ArtifactKind::Source,
            print::chunk(&block).code,
        ));
    }
}

fn dedup_errors(mut errors: Vec<Diagnostic>) -> Result<(), Vec<Diagnostic>> {
    if errors.is_empty() {
        return Ok(());
    }
    let mut seen = BTreeSet::new();
    errors.retain(|d| {
        let span = d.span.as_ref().map(|s| (s.file, s.start, s.end));
        seen.insert((d.message.clone(), span))
    });
    Err(errors)
}

fn push_deps_manifest(phrase_path: &str, dep_paths: &[String], artifacts: &mut Vec<Artifact>) {
    if dep_paths.is_empty() {
        return;
    }
    let mut deps_text = String::new();
    for p in dep_paths {
        deps_text.push_str(p);
        deps_text.push('\n');
    }
    artifacts.push(emit::artifact(
        format!("{phrase_path}.deps"),
        ArtifactKind::Metadata,
        deps_text,
    ));
}

fn build_item_index(program: &Program) -> BTreeMap<Key, (usize, usize)> {
    let mut index = BTreeMap::new();
    for (mi, module) in program.modules.iter().enumerate() {
        for (ii, item) in module.items.iter().enumerate() {
            for name in ir_reach::defined(item) {
                index.insert((module.name.clone(), name), (mi, ii));
            }
        }
    }
    index
}

fn uses_of(
    program: &Program,
    reached: &Reached,
    index: &BTreeMap<Key, (usize, usize)>,
    at: (usize, usize),
) -> Vec<(usize, usize)> {
    let mut keys = Vec::new();
    ir_reach::uses(&program.modules[at.0].items[at.1], &mut keys);
    let mut out: Vec<(usize, usize)> = keys
        .iter()
        .filter_map(|key| index.get(key).copied())
        .filter(|at| reached.contains_key(at))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn reached_items(reached: &Reached, m: usize) -> Vec<usize> {
    reached
        .keys()
        .filter(|&&(mi, _)| mi == m)
        .map(|&(_, i)| i)
        .collect()
}

fn ordered_builtin_modules(
    program: &Program,
    phrase_pos: usize,
    reached: &Reached,
    index: &BTreeMap<Key, (usize, usize)>,
    builtins: &BTreeSet<&str>,
) -> Vec<usize> {
    let reached_mods: BTreeSet<usize> = reached
        .keys()
        .map(|&(m, _)| m)
        .filter(|&m| m != phrase_pos && builtins.contains(program.modules[m].name.as_str()))
        .collect();
    let starts: Vec<usize> = reached_mods.iter().copied().collect();
    let mut deps = |m: usize| {
        let mut out: Vec<usize> = reached_items(reached, m)
            .into_iter()
            .flat_map(|i| uses_of(program, reached, index, (m, i)))
            .map(|(mi, _)| mi)
            .filter(|&mi| mi != m && reached_mods.contains(&mi))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    };
    post_order(program.modules.len(), starts, &mut deps)
        .into_iter()
        .filter(|m| reached_mods.contains(m))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn emit_module_chunk(
    program: &Program,
    m: usize,
    reached: &Reached,
    index: &BTreeMap<Key, (usize, usize)>,
    lowering: &mut Lowering<'_>,
    target: &Target<'_>,
    additive_builtin: bool,
    errors: &mut Vec<Diagnostic>,
) -> Printed {
    let module = &program.modules[m];
    let items = reached_items(reached, m);
    let mut deps = |i: usize| {
        uses_of(program, reached, index, (m, i))
            .into_iter()
            .filter(|&(mi, _)| mi == m)
            .map(|(_, j)| j)
            .collect()
    };
    let order = post_order(module.items.len(), items, &mut deps);
    let span = order
        .first()
        .and_then(|&i| module.items.get(i))
        .map_or_else(|| Span::new(FileId::new(0), 0, 0), |item| item.span);

    let mut block = Block::default();
    let head_stmts = if additive_builtin {
        additive_prologue(&module.name, span)
    } else {
        emit::prologue(&module.name, span)
    };
    for stmt in head_stmts {
        block.push(stmt);
    }

    let mark = lowering.refusals().len();
    for &i in &order {
        for stmt in lowering.item(m, i) {
            block.push(stmt);
        }
    }
    let refused = lowering.refusals()[mark..].to_vec();
    if refused.is_empty() {
        let over = limits::check(&block, span, target.dialect);
        errors.extend(
            over.into_iter()
                .map(|r| locate_refusal(program, reached, m, additive_builtin, r)),
        );
    }
    errors.extend(
        refused
            .into_iter()
            .map(|r| locate_refusal(program, reached, m, additive_builtin, r)),
    );
    print::chunk(&block)
}

/// `local _, ns = ...; local K = ns.k; local M = ns["Mod"]; if M == nil then M = {}; ns["Mod"] = M end`
fn additive_prologue(module: &str, span: Span) -> Vec<LuaStmt> {
    let ns = LuaName::new(NAMESPACE.to_owned());
    let m = LuaName::new(MODULE.to_owned());
    let slot = LuaExpr::name(&ns, span).index(LuaExpr::str(module, span));
    let mut stmts = emit::kernel_prologue(span);
    stmts.push(LuaStmt::new(
        LuaStmtKind::Local(m.clone(), Some(slot.clone())),
        span,
    ));
    let is_nil = LuaExpr::binary(
        BinOp::Eq,
        LuaExpr::name(&m, span),
        LuaExpr::new(LuaExprKind::Nil, span),
        span,
    );
    let mut init = Block::default();
    init.push(LuaStmt::new(
        LuaStmtKind::Assign(
            LuaExpr::name(&m, span),
            LuaExpr::new(LuaExprKind::Table(vec![]), span),
        ),
        span,
    ));
    init.push(LuaStmt::new(
        LuaStmtKind::Assign(slot, LuaExpr::name(&m, span)),
        span,
    ));
    stmts.push(LuaStmt::new(
        LuaStmtKind::If(vec![(is_nil, init)], None),
        span,
    ));
    stmts
}

fn locate_refusal(
    program: &Program,
    reached: &Reached,
    m: usize,
    is_builtin: bool,
    refused: Refusal,
) -> Diagnostic {
    if !is_builtin {
        return refused.diagnostic();
    }
    let module = &program.modules[m];
    let blame = module
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.span.file == refused.span.file
                && item.span.start <= refused.span.start
                && refused.span.end <= item.span.end
        })
        .find_map(|(i, _)| reached.get(&(m, i)).cloned().flatten())
        .or_else(|| {
            reached_items(reached, m)
                .into_iter()
                .find_map(|i| reached[&(m, i)].clone())
        });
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

fn phrase_chunk_path(module: &str, options: &[OptionValue]) -> String {
    match option_str(options, "session.chunk_seq") {
        Some(seq) if !seq.is_empty() => format!("{}_c{seq}.lua", module.replace('.', "/")),
        _ => format!("{}.lua", module.replace('.', "/")),
    }
}
