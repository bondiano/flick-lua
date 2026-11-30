//! Multi-chunk module partitioning when a module's top-level definitions exceed
//! a dialect's compile-time limits (e.g., `LuaJIT`'s 65,536 constant cap).

use flick_ir::Span;

use super::super::artifacts::{kernel_prologue, prologue};
use super::super::ast::{Block, Expr, Name, Stmt, StmtKind};
use super::super::limits;
use super::super::names::{MODULE, NAMESPACE};
use super::GuardDecline;
use crate::profiles::Dialect;

/// Result of partitioning a module's lowered top-level items into sequential Lua chunks.
pub(crate) struct PartitionedChunks {
    pub chunks: Vec<(String, Block)>,
    pub split_count: usize,
    pub decline: Option<GuardDecline>,
}

fn continuation_prologue(module: &str, span: Span) -> Vec<Stmt> {
    let mut stmts = kernel_prologue(span);
    let existing =
        Expr::name(&Name::new(NAMESPACE.to_owned()), span).index(Expr::str(module, span));
    stmts.push(Stmt::new(
        StmtKind::Local(Name::new(MODULE.to_owned()), Some(existing)),
        span,
    ));
    stmts
}

fn part_path(base_path: &str, idx: usize) -> String {
    if idx == 0 {
        return base_path.to_owned();
    }
    let stem = base_path.strip_suffix(".lua").unwrap_or(base_path);
    format!("{stem}__part{}.lua", idx + 1)
}

/// Partitions a module into sequential chunks when the combined chunk exceeds
/// `dialect` limits (skipping modules with raw preambles).
pub(crate) fn partition_module_chunks(
    module_name: &str,
    base_path: &str,
    span: Span,
    preambles: &[Stmt],
    aliases: &[Stmt],
    item_groups: Vec<Vec<Stmt>>,
    dialect: &'static Dialect,
) -> PartitionedChunks {
    let mut combined = Block::default();
    for s in prologue(module_name, span) {
        combined.push(s);
    }
    for s in preambles.iter().chain(aliases) {
        combined.push(s.clone());
    }
    for group in &item_groups {
        for s in group {
            combined.push(s.clone());
        }
    }

    if limits::check(&combined, span, dialect).is_empty() {
        return PartitionedChunks {
            chunks: vec![(base_path.to_owned(), combined)],
            split_count: 0,
            decline: None,
        };
    }
    if !preambles.is_empty() || item_groups.len() <= 1 {
        return PartitionedChunks {
            chunks: vec![(base_path.to_owned(), combined)],
            split_count: 0,
            decline: (!preambles.is_empty()).then_some(GuardDecline::PreambleGuard),
        };
    }

    let mut parts = Vec::new();
    let mut current = Block::default();
    for s in prologue(module_name, span)
        .into_iter()
        .chain(aliases.iter().cloned())
    {
        current.push(s);
    }
    let mut count = 0usize;

    for group in item_groups {
        let mark = current.stmts.len();
        for s in &group {
            current.push(s.clone());
        }
        if count > 0 && !limits::check(&current, span, dialect).is_empty() {
            current.stmts.truncate(mark);
            parts.push((part_path(base_path, parts.len()), current));
            current = Block::default();
            for s in continuation_prologue(module_name, span)
                .into_iter()
                .chain(aliases.iter().cloned())
                .chain(group)
            {
                current.push(s);
            }
            count = 1;
        } else {
            count += 1;
        }
    }
    if count > 0 {
        parts.push((part_path(base_path, parts.len()), current));
    }
    let split_count = parts.len().saturating_sub(1);
    PartitionedChunks {
        chunks: parts,
        split_count,
        decline: None,
    }
}
