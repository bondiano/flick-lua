//! Artifact packaging, kernel chunk inventory, LÖVE/test entry chunks, and
//! version-3 source maps for generated Lua chunks.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use flick_backend::{Artifact, ArtifactKind, BuildRequest, Diagnostic, Inputs};
use flick_backend_support::sourcemap;
use flick_ir::{FileId, Span};

use super::ast::{Block, Expr, ExprKind, LastKind, Name, Stmt, StmtKind};
use super::names::{KERNEL, MODULE, NAMESPACE, Namer};
use super::print::{self, Printed};
use crate::refusal;

/// The directory of the chunks of built-in modules; a module's name starts
/// with a capital, so no own chunk is in it.
pub(super) const BUILTINS: &str = "_flick";

/// The chunks' paths in the order they load, one per line.
pub(super) const CHUNKS: &str = "chunks.txt";

/// The chunk registering host-named `@export "name"` wrappers on `ns.exports`.
pub(super) const EXPORTS_CHUNK: &str = "_flick/exports.lua";

/// The Lua kernel's own chunks, in the order they load, under
/// `_flick/lua-kernel/`: no module's chunk is there, or at the test entry,
/// as no module's name has a `-`.
pub(crate) const KERNEL_CHUNKS: &[(&str, &str)] = &[
    ("core", include_str!("../../kernel/core.lua")),
    ("strings", include_str!("../../kernel/strings.lua")),
    ("lists", include_str!("../../kernel/lists.lua")),
    ("bytes", include_str!("../../kernel/bytes.lua")),
    ("numbers", include_str!("../../kernel/numbers.lua")),
    ("bigint", include_str!("../../kernel/bigint.lua")),
    ("widths", include_str!("../../kernel/widths.lua")),
    ("testing", include_str!("../../kernel/testing.lua")),
    ("ffi", include_str!("../../kernel/ffi.lua")),
    ("cause", include_str!("../../kernel/cause.lua")),
    ("runtime", include_str!("../../kernel/runtime.lua")),
    ("stdlib_rt", include_str!("../../kernel/stdlib_rt.lua")),
    ("sched", include_str!("../../kernel/sched.lua")),
    ("json", include_str!("../../kernel/json.lua")),
    ("json_patch", include_str!("../../kernel/json_patch.lua")),
    ("schema_core", include_str!("../../kernel/schema_core.lua")),
    ("schema", include_str!("../../kernel/schema.lua")),
    ("schema_fln", include_str!("../../kernel/schema_fln.lua")),
    ("codec", include_str!("../../kernel/codec.lua")),
    (
        "schema_export",
        include_str!("../../kernel/schema_export.lua"),
    ),
    (
        "codec_strings",
        include_str!("../../kernel/codec_strings.lua"),
    ),
    ("codec_more", include_str!("../../kernel/codec_more.lua")),
];

/// The runner a test build loads after every chunk.
pub(super) const RUNNER: (&str, &str) = ("runner", include_str!("../../kernel/runner.lua"));

/// The entry of a test build, which the interpreter runs.
pub(crate) const TEST_ENTRY: &str = "_flick/run-tests.lua";

/// The path of the kernel chunk `name`.
pub(crate) fn kernel_path(name: &str) -> String {
    format!("{BUILTINS}/lua-kernel/{name}.lua")
}

/// The paths of the kernel's chunks, `lang.lua` last, as every build
/// writes them first.
#[cfg(test)]
pub(crate) fn kernel_paths() -> Vec<String> {
    (KERNEL_CHUNKS.iter().map(|&(name, _)| name))
        .chain(["lang"])
        .map(kernel_path)
        .collect()
}

/// The sources of the kernel's own chunks.
#[cfg(test)]
pub(crate) fn kernel_sources() -> impl Iterator<Item = &'static str> {
    KERNEL_CHUNKS.iter().map(|&(_, text)| text)
}

/// The path of the chunk of `module`.
pub(super) fn module_path(module: &str, builtin: bool) -> String {
    let file = format!("{}.lua", module.replace('.', "/"));
    if builtin {
        format!("{BUILTINS}/{file}")
    } else {
        file
    }
}

/// The id of the artifact at `path`.
pub(crate) fn artifact_id(path: &str) -> String {
    format!("lua:{path}")
}

pub(crate) fn artifact(path: String, kind: ArtifactKind, text: String) -> Artifact {
    Artifact {
        id: artifact_id(&path),
        path,
        kind,
        bytes: text.into_bytes(),
    }
}

/// `local _, ns = ...` and `local K = ns.k`.
pub(crate) fn kernel_prologue(span: Span) -> Vec<Stmt> {
    let (ns, k) = (
        Name::new(NAMESPACE.to_owned()),
        Name::new(KERNEL.to_owned()),
    );
    let table = Expr::name(&ns, span).field("k");
    vec![
        Stmt::new(StmtKind::Args(vec![Namer::unused(), ns]), span),
        Stmt::new(StmtKind::Local(k, Some(table)), span),
    ]
}

/// The kernel's prologue, `local M = {}` and `ns["App"] = M`.
pub(crate) fn prologue(module: &str, span: Span) -> Vec<Stmt> {
    let (ns, m) = (
        Name::new(NAMESPACE.to_owned()),
        Name::new(MODULE.to_owned()),
    );
    let slot = Expr::name(&ns, span).index(Expr::str(module, span));
    let mut stmts = kernel_prologue(span);
    stmts.push(Stmt::new(
        StmtKind::Local(m.clone(), Some(Expr::new(ExprKind::Table(vec![]), span))),
        span,
    ));
    stmts.push(Stmt::new(
        StmtKind::Assign(slot, Expr::name(&m, span)),
        span,
    ));
    stmts
}

/// `_flick/run-tests.lua`: the chunks of `chunks.txt` loaded in order from the
/// directory of the entry's parent, then the runner, which runs the tests
/// of each of `suites` by the interpreter's arguments and gives the exit
/// code. A suite is a module name, which needs no quoting in Lua.
pub(super) fn test_entry(suites: &[&str]) -> String {
    let runs: Vec<String> = (suites.iter())
        .map(|m| format!("{{ \"{m}\", ns[\"{m}\"].tests }}"))
        .collect();
    format!(
        "-- `flick test` on a Lua interpreter: the chunks in order, then the runner\n\
         local root = string.match(arg[0], \"^(.*)[/\\\\]_flick[/\\\\]run%-tests%.lua$\") or \".\"\n\
         local ns = {{}}\n\
         for path in io.lines(root .. \"/{CHUNKS}\") do\n\
         \x20 assert(loadfile(root .. \"/\" .. path))(nil, ns)\n\
         end\n\
         assert(loadfile(root .. \"/{runner}\"))(nil, ns)\n\
         os.exit(ns.k.run({{ {} }}, {{ ... }}))\n",
        runs.join(", "),
        runner = kernel_path(RUNNER.0),
    )
}

/// LÖVE's `main.lua`: each chunk loaded in order, given the namespace; a
/// chunk that does not load stops it with the reason. Returns `ns`.
pub(super) fn love_main(paths: &[String]) -> String {
    let span = Span::new(FileId::new(0), 0, 0);
    let ns = Name::new(NAMESPACE.to_owned());
    let mut block = Block::default();
    let table = Expr::new(ExprKind::Table(vec![]), span);
    block.push(Stmt::new(StmtKind::Local(ns.clone(), Some(table)), span));
    for path in paths {
        let love = Expr::name(&Name::new("love".to_owned()), span);
        let load = love.field("filesystem").field("load");
        let loaded = load.call(vec![Expr::str(path, span)]);
        // the last argument keeps both results: `assert` shows the error
        let assert = Expr::name(&Name::new("assert".to_owned()), span);
        let chunk = assert.call(vec![loaded]);
        let call = chunk.call(vec![Expr::new(ExprKind::Nil, span), Expr::name(&ns, span)]);
        block.push(Stmt::new(StmtKind::Call(call), span));
    }
    block.end(LastKind::Return(Expr::name(&ns, span)), span);
    print::chunk(&block).code
}

/// LÖVE game `main.lua` (`kind = "love"`): loads every chunk in order, then
/// invokes the primary entry module's `main(true)` when it is a function so
/// `love.load` / `love.update` / `love.draw` / `love.quit` are installed
/// before LÖVE's `love.run` starts the main loop.
pub(super) fn love_game_main(paths: &[String], entry: Option<(&str, &str)>) -> String {
    let mut code = String::from("local ns = {}\n");
    for path in paths {
        code.push_str("assert(love.filesystem.load(\"");
        code.push_str(path);
        code.push_str("\"))(nil, ns)\n");
    }
    if let Some((module, symbol)) = entry {
        let _ = writeln!(code, "local entry = ns[{module:?}]");
        let _ = writeln!(
            code,
            "if entry and type(entry[{symbol:?}]) == \"function\" then"
        );
        let _ = writeln!(code, "  entry[{symbol:?}](true)");
        code.push_str("end\n");
    }
    code.push_str("return ns\n");
    code
}

/// The source map of `printed`, written to `file`.
pub(super) fn source_map(
    file: &str,
    printed: &Printed,
    request: &BuildRequest,
    texts: &BTreeMap<u32, String>,
) -> String {
    let mappings: Vec<sourcemap::Mapping> = (printed.lines.iter())
        .map(|&(line, span)| (line, 0, span, None))
        .collect();
    let base = file.rsplit('/').next().unwrap_or(file);
    let source_path = |id: FileId| {
        (request.sources.get(id.index() as usize)).map_or_else(String::new, |s| s.name.clone())
    };
    let position = |span: Span| {
        let Some(source) = request.sources.get(span.file.index() as usize) else {
            return (0, 0);
        };
        let line = (source.line_starts)
            .partition_point(|&start| start <= span.start)
            .saturating_sub(1);
        let start = source.line_starts.get(line).copied().unwrap_or(0) as usize;
        let column = (texts.get(&span.file.index()))
            .and_then(|text| text.get(start..span.start as usize))
            .map_or(0, |prefix| prefix.encode_utf16().count());
        (u32::try_from(line).unwrap_or(u32::MAX), column)
    };
    sourcemap::source_map(base, &mappings, &source_path, &position)
}

/// The texts of the sources the lines of `chunks` map to, by file.
pub(super) fn read_texts(
    chunks: &[(String, Printed)],
    request: &BuildRequest,
    inputs: &mut dyn Inputs,
) -> Result<BTreeMap<u32, String>, Vec<Diagnostic>> {
    let mut texts = BTreeMap::new();
    for (_, printed) in chunks {
        for &(_, span) in &printed.lines {
            let file = span.file.index();
            let Some(source) = request.sources.get(file as usize) else {
                continue;
            };
            if texts.contains_key(&file) {
                continue;
            }
            let bytes = inputs.read(&source.input).map_err(|e| {
                let message = format!("the source `{}` cannot be read: {e:?}", source.name);
                vec![refusal(message, None, vec![])]
            })?;
            texts.insert(file, String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    Ok(texts)
}
