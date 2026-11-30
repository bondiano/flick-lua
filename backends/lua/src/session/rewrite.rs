//! Phrase IR rewrites (`let!`, pure expressions) and `<repl:N>` source-map
//! emission for Lua REPL sessions.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::mem;

use flick_backend::session::{PhraseKind, PhraseRequest};
use flick_backend::{Artifact, ArtifactKind, OptionValue};
use flick_backend_support::sourcemap;
use flick_ir::{
    Expr, ExprKind, FileId, Item, ItemKind, Lit, Module, Param, Pat, Span, Stage, Stmt,
};

use super::option_str;
use crate::emit;
use crate::emit::names::is_identifier;
use crate::emit::print::{self, Printed};

const LET_BANG_UNWRAP: &str = "__repl_let_bang_unwrap";
const LET_BANG_RHS: &str = "__repl_let_bang_rhs";
const LET_BANG_VAL: &str = "__repl_let_bang_val";
const LET_BANG_EXTRACT: &str = "__repl_let_bang_extract";
const EVAL_LET_BANG_ENTRY: &str = "__repl_eval_let_bang";
const EVAL_HELPER: &str = "__repl_eval";
const EVAL_IT_ENTRY: &str = "__repl_eval_it";

struct LetBangBinders {
    names: Vec<String>,
    use_extractor: bool,
    wrapped_thunk: bool,
}

/// Applies `let!` or pure-expression rewrites to `module`, returning any Lua
/// tail snippet to append to the emitted chunk and the entry symbol to invoke.
pub(super) fn prepare_phrase_module(
    module: &mut Module,
    request: &PhraseRequest,
) -> (String, Option<String>) {
    let mut extra_tail = String::new();
    let mut entry_symbol = request.entry.clone();

    if request.kind == PhraseKind::LetBang {
        let binders = rewrite_let_bang(module, &request.options, request.is_task);
        append_let_bang_commit(&mut extra_tail, &binders);
        if binders.wrapped_thunk {
            entry_symbol = Some(EVAL_LET_BANG_ENTRY.to_owned());
        }
    } else if request.kind == PhraseKind::Expression
        && !request.is_task
        && request.entry.as_deref() == Some("it")
        && rewrite_pure_expression(module)
    {
        let _ = writeln!(extra_tail);
        let _ = writeln!(extra_tail, "M.{EVAL_IT_ENTRY} = function()");
        let _ = writeln!(extra_tail, "  M.it = M.{EVAL_HELPER}(true)");
        let _ = writeln!(extra_tail, "  return M.it");
        let _ = writeln!(extra_tail, "end");
        entry_symbol = Some(EVAL_IT_ENTRY.to_owned());
    }
    (extra_tail, entry_symbol)
}

fn rewrite_let_bang(module: &mut Module, options: &[OptionValue], is_task: bool) -> LetBangBinders {
    let hint_binders: Vec<String> =
        option_str(options, "session.let_bang_binders").map_or_default(|raw| {
            raw.split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        });
    let hint_set: BTreeSet<&str> = hint_binders.iter().map(String::as_str).collect();

    let mut kept = Vec::with_capacity(module.items.len());
    let mut found_binders = Vec::new();
    let mut use_extractor = false;
    let mut wrapped_thunk = false;

    for item in module.items.drain(..) {
        let span = item.span;
        match item.kind {
            ItemKind::Value { ref name, .. } if name == LET_BANG_UNWRAP || name == LET_BANG_VAL => {
            }
            ItemKind::Value { ref name, .. } if hint_set.contains(name.as_str()) => {
                found_binders.push(name.clone());
            }
            ItemKind::Value {
                name,
                type_params,
                dicts,
                dict_constraints,
                ty,
                body,
            } if name == LET_BANG_RHS && !is_task && dicts.is_empty() => {
                wrapped_thunk = true;
                let thunk = Expr::new(
                    ExprKind::Lambda {
                        params: vec![Param {
                            pat: Pat::Bind("__repl_unit".to_owned()),
                            ty: None,
                            stage: Stage::Pure,
                            binder_types: Vec::new(),
                        }],
                        body: Box::new(body),
                    },
                    span,
                );
                kept.push(Item {
                    kind: ItemKind::Value {
                        name: EVAL_LET_BANG_ENTRY.to_owned(),
                        type_params,
                        dicts,
                        dict_constraints,
                        ty,
                        body: thunk,
                    },
                    span,
                });
            }
            ItemKind::Destructure {
                pattern,
                binder_types,
                ..
            } => {
                let (extractor, owned) = build_destructure_extractor(pattern, binder_types, span);
                kept.push(extractor);
                found_binders.extend(owned);
                use_extractor = true;
            }
            other => kept.push(Item { kind: other, span }),
        }
    }
    module.items = kept;
    let names = if found_binders.is_empty() {
        hint_binders
    } else {
        found_binders
    };
    LetBangBinders {
        names,
        use_extractor,
        wrapped_thunk,
    }
}

fn build_destructure_extractor(
    pattern: Pat,
    binder_types: Vec<(String, flick_ir::TypeRef)>,
    span: Span,
) -> (Item, Vec<String>) {
    let mut names = Vec::new();
    pattern.binders(&mut names);
    let owned: Vec<String> = names.into_iter().map(str::to_owned).collect();
    let result_expr = match owned.as_slice() {
        [] => Expr::new(ExprKind::Lit(Lit::Unit), span),
        [only] => Expr::new(ExprKind::Local(only.clone()), span),
        many => Expr::new(
            ExprKind::Tuple(
                many.iter()
                    .map(|n| Expr::new(ExprKind::Local(n.clone()), span))
                    .collect(),
            ),
            span,
        ),
    };
    let extract_body = Expr::new(
        ExprKind::Lambda {
            params: vec![Param {
                pat: Pat::Bind("__repl_v".to_owned()),
                ty: None,
                stage: Stage::Pure,
                binder_types: Vec::new(),
            }],
            body: Box::new(Expr::new(
                ExprKind::Block(
                    vec![Stmt::Let {
                        pat: pattern,
                        binder_types,
                        value: Expr::new(ExprKind::Local("__repl_v".to_owned()), span),
                    }],
                    Box::new(result_expr),
                ),
                span,
            )),
        },
        span,
    );
    let item = Item {
        kind: ItemKind::Value {
            name: LET_BANG_EXTRACT.to_owned(),
            type_params: Vec::new(),
            dicts: Vec::new(),
            dict_constraints: Vec::new(),
            ty: None,
            body: extract_body,
        },
        span,
    };
    (item, owned)
}

fn lua_member(table: &str, field: &str) -> String {
    if is_identifier(field) {
        format!("{table}.{field}")
    } else {
        format!("{table}[{}]", print::string(field))
    }
}

fn append_let_bang_commit(out: &mut String, binders: &LetBangBinders) {
    let _ = writeln!(out);
    let _ = writeln!(out, "M.__repl_let_bang_commit = function(__v)");
    if binders.use_extractor {
        match binders.names.as_slice() {
            [] => {
                let _ = writeln!(out, "  M.{LET_BANG_EXTRACT}(__v)");
            }
            [only] => {
                let target = lua_member("M", only);
                let _ = writeln!(out, "  {target} = M.{LET_BANG_EXTRACT}(__v)");
            }
            many => {
                let _ = writeln!(out, "  local __r = M.{LET_BANG_EXTRACT}(__v)");
                for (i, name) in many.iter().enumerate() {
                    let target = lua_member("M", name);
                    let idx = i + 1;
                    let _ = writeln!(out, "  {target} = __r[{idx}]");
                }
            }
        }
    } else if let [only] = binders.names.as_slice() {
        let target = lua_member("M", only);
        let _ = writeln!(out, "  {target} = __v");
    }
    let _ = writeln!(out, "end");
}

fn rewrite_pure_expression(module: &mut Module) -> bool {
    for item in &mut module.items {
        if let ItemKind::Value {
            name, dicts, body, ..
        } = &mut item.kind
            && name == "it"
            && dicts.is_empty()
        {
            let span = item.span;
            let inner = mem::replace(body, Expr::new(ExprKind::Lit(Lit::Unit), span));
            EVAL_HELPER.clone_into(name);
            *body = Expr::new(
                ExprKind::Lambda {
                    params: vec![Param {
                        pat: Pat::Bind("__repl_unit".to_owned()),
                        ty: None,
                        stage: Stage::Pure,
                        binder_types: Vec::new(),
                    }],
                    body: Box::new(inner),
                },
                span,
            );
            return true;
        }
    }
    false
}

/// Emits `file` alongside its `<repl:N>` version-3 source map when session
/// source metadata options are present.
pub(super) fn emit_phrase_with_sourcemap(
    file: &str,
    code: String,
    printed: &Printed,
    options: &[OptionValue],
    artifacts: &mut Vec<Artifact>,
) {
    let base = file.rsplit('/').next().unwrap_or(file);
    if let (Some(source_name), Some(source_text)) = (
        option_str(options, "session.source_name"),
        option_str(options, "session.source_text"),
    ) {
        let header_lines: u32 = option_str(options, "session.source_header_lines")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let line_starts = compute_line_starts(source_text);
        let mappings: Vec<sourcemap::Mapping> = printed
            .lines
            .iter()
            .map(|&(line, span)| (line, 0, span, None))
            .collect();
        let source_path = |_id: FileId| source_name.to_owned();
        let position = |span: Span| {
            let start_off = (span.start as usize).min(source_text.len());
            let start_u32 = u32::try_from(start_off).unwrap_or(u32::MAX);
            let line = line_starts
                .partition_point(|&start| start <= start_u32)
                .saturating_sub(1);
            let line_start = line_starts[line] as usize;
            let col = source_text[line_start..start_off].encode_utf16().count();
            let mapped_line = u32::try_from(line)
                .unwrap_or(0)
                .saturating_sub(header_lines);
            (mapped_line, col)
        };
        let map = sourcemap::source_map(base, &mappings, &source_path, &position);
        artifacts.push(emit::artifact(
            format!("{file}.map"),
            ArtifactKind::SourceMap,
            map,
        ));
    }
    artifacts.push(emit::artifact(file.to_owned(), ArtifactKind::Source, code));
}

fn compute_line_starts(text: &str) -> Vec<u32> {
    let mut starts = vec![0_u32];
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n'
            && let Ok(next) = u32::try_from(idx + 1)
        {
            starts.push(next);
        }
    }
    starts
}
