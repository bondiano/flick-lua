//! Lexical liveness, closure-capture analysis, and safe local-slot reuse for
//! structured Lua AST blocks.
//!
//! Safety invariants:
//! - Any local read/written inside an inner function is marked captured and
//!   never reused as a donor slot or renamed consumer, preserving closure
//!   binding identity and captured mutation semantics.
//! - Functions containing `Raw` Lua are skipped conservatively.
//! - Reuse only occurs within a single lexical `Block` strictly after a donor's
//!   last-use index (`dead_at < idx`), automatically preserving loop back-edges.

mod flatten;
mod reuse;

use std::collections::BTreeSet;

use super::ast::{BinOp, Block, Expr, ExprKind, Field, Function, LastKind, Name, Stmt, StmtKind};
pub(crate) use flatten::flatten_deep_exprs;
pub(crate) use reuse::reuse_local_slots;

/// Conservative expression nesting depth excluding short-circuit `and`/`or`
/// chains and inner function bodies.
pub(crate) fn expr_depth(e: &Expr) -> usize {
    match &e.kind {
        ExprKind::Call(c, args, _) => {
            1 + args.iter().map(expr_depth).fold(expr_depth(c), usize::max)
        }
        ExprKind::Method(r, _, args, _) => {
            1 + args.iter().map(expr_depth).fold(expr_depth(r), usize::max)
        }
        ExprKind::Table(fields) => {
            1 + fields
                .iter()
                .map(|f| match f {
                    Field::Item(v) => expr_depth(v),
                    Field::Pair(k, v) => expr_depth(k).max(expr_depth(v)),
                })
                .max()
                .unwrap_or(0)
        }
        ExprKind::Index(o, k) => 1 + expr_depth(o).max(expr_depth(k)),
        ExprKind::Binary(BinOp::And | BinOp::Or, l, r) => expr_depth(l).max(expr_depth(r)),
        ExprKind::Binary(_, l, r) => 1 + expr_depth(l).max(expr_depth(r)),
        ExprKind::Spread(i) | ExprKind::Unary(_, i) => 1 + expr_depth(i),
        _ => 0,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LivenessInfo {
    pub captured: BTreeSet<String>,
    pub mutated: BTreeSet<String>,
    pub declared_locals: usize,
    pub peak_lexical_locals: usize,
    pub has_raw: bool,
}

enum Walk<'a> {
    Analyze(&'a mut LivenessInfo),
    Free {
        reads: &'a mut BTreeSet<String>,
        writes: &'a mut BTreeSet<String>,
        has_raw: &'a mut bool,
    },
}

/// Analyzes `body` (with parameter names `params`) for captures, mutations,
/// raw-Lua presence, and lexical local pressure.
pub(crate) fn analyze_function(params: &[Name], body: &Block) -> LivenessInfo {
    let mut info = LivenessInfo {
        declared_locals: params.len(),
        peak_lexical_locals: params.len(),
        ..LivenessInfo::default()
    };
    let mut scope: Vec<String> = params.iter().map(|p| p.as_str().to_owned()).collect();
    walk_block(body, &mut scope, &mut Walk::Analyze(&mut info));
    info
}

/// Collects free reads, free writes, and raw-Lua presence in `stmt` relative to `bound`.
pub(crate) fn collect_free_in_stmt(
    stmt: &Stmt,
    bound: &mut Vec<String>,
    reads: &mut BTreeSet<String>,
    writes: &mut BTreeSet<String>,
    has_raw: &mut bool,
) {
    walk_stmt(
        stmt,
        bound,
        &mut Walk::Free {
            reads,
            writes,
            has_raw,
        },
    );
}

pub(crate) fn collect_free_in_expr(
    expr: &Expr,
    bound: &mut Vec<String>,
    reads: &mut BTreeSet<String>,
    writes: &mut BTreeSet<String>,
    has_raw: &mut bool,
) {
    walk_expr(
        expr,
        bound,
        &mut Walk::Free {
            reads,
            writes,
            has_raw,
        },
    );
}

fn push_scope(name: &Name, scope: &mut Vec<String>, mode: &mut Walk<'_>) {
    scope.push(name.as_str().to_owned());
    if let Walk::Analyze(info) = mode {
        info.declared_locals += 1;
        info.peak_lexical_locals = info.peak_lexical_locals.max(scope.len());
    }
}

fn walk_block(block: &Block, scope: &mut Vec<String>, mode: &mut Walk<'_>) {
    let mark = scope.len();
    for stmt in &block.stmts {
        walk_stmt(stmt, scope, mode);
    }
    if let Some(LastKind::Return(expr)) = block.last.as_ref().map(|l| &l.kind) {
        walk_expr(expr, scope, mode);
    }
    scope.truncate(mark);
}

fn walk_stmt(stmt: &Stmt, scope: &mut Vec<String>, mode: &mut Walk<'_>) {
    match &stmt.kind {
        StmtKind::Args(names) => {
            for name in names {
                push_scope(name, scope, mode);
            }
        }
        StmtKind::Local(name, init) => {
            if let Some(expr) = init {
                walk_expr(expr, scope, mode);
            }
            push_scope(name, scope, mode);
        }
        StmtKind::LocalFunction(name, func) => {
            push_scope(name, scope, mode);
            walk_nested_fn(func, scope, mode);
        }
        StmtKind::Assign(target, value) => {
            if let ExprKind::Name(name) = &target.kind {
                let in_scope = scope.iter().any(|s| s == name.as_str());
                match mode {
                    Walk::Analyze(info) if in_scope => {
                        info.mutated.insert(name.as_str().to_owned());
                    }
                    Walk::Free { writes, .. } if !in_scope => {
                        writes.insert(name.as_str().to_owned());
                    }
                    _ => {}
                }
            } else {
                walk_expr(target, scope, mode);
            }
            walk_expr(value, scope, mode);
        }
        StmtKind::Call(expr) => walk_expr(expr, scope, mode),
        StmtKind::Do(block) => walk_block(block, scope, mode),
        StmtKind::While(cond, block) => {
            walk_expr(cond, scope, mode);
            walk_block(block, scope, mode);
        }
        StmtKind::Repeat(block, cond) => {
            let mark = scope.len();
            for s in &block.stmts {
                walk_stmt(s, scope, mode);
            }
            if let Some(LastKind::Return(expr)) = block.last.as_ref().map(|l| &l.kind) {
                walk_expr(expr, scope, mode);
            }
            walk_expr(cond, scope, mode);
            scope.truncate(mark);
        }
        StmtKind::If(arms, other) => {
            for (cond, block) in arms {
                walk_expr(cond, scope, mode);
                walk_block(block, scope, mode);
            }
            if let Some(block) = other {
                walk_block(block, scope, mode);
            }
        }
        StmtKind::For(name, start, stop, block) => {
            walk_expr(start, scope, mode);
            walk_expr(stop, scope, mode);
            let mark = scope.len();
            push_scope(name, scope, mode);
            walk_block(block, scope, mode);
            scope.truncate(mark);
        }
        StmtKind::Pairs(key, val, table, block) => {
            walk_expr(table, scope, mode);
            let mark = scope.len();
            push_scope(key, scope, mode);
            push_scope(val, scope, mode);
            walk_block(block, scope, mode);
            scope.truncate(mark);
        }
        StmtKind::Raw(_) => mark_raw(mode),
    }
}

fn mark_raw(mode: &mut Walk<'_>) {
    match mode {
        Walk::Analyze(info) => info.has_raw = true,
        Walk::Free { has_raw, .. } => **has_raw = true,
    }
}

fn walk_expr(expr: &Expr, scope: &mut Vec<String>, mode: &mut Walk<'_>) {
    match &expr.kind {
        ExprKind::Raw(_) => mark_raw(mode),
        ExprKind::Name(name) => {
            if let Walk::Free { reads, .. } = mode
                && !scope.iter().any(|b| b == name.as_str())
            {
                reads.insert(name.as_str().to_owned());
            }
        }
        ExprKind::Function(func) => walk_nested_fn(func, scope, mode),
        _ => for_each_child_expr(expr, &mut |child| walk_expr(child, scope, mode)),
    }
}

fn walk_nested_fn(func: &Function, scope: &mut Vec<String>, mode: &mut Walk<'_>) {
    match mode {
        Walk::Analyze(info) => {
            let (mut reads, mut writes, mut has_raw) = (BTreeSet::new(), BTreeSet::new(), false);
            let mut bound: Vec<String> =
                func.params.iter().map(|p| p.as_str().to_owned()).collect();
            let mut sub = Walk::Free {
                reads: &mut reads,
                writes: &mut writes,
                has_raw: &mut has_raw,
            };
            walk_block(&func.body, &mut bound, &mut sub);
            if has_raw {
                info.captured.extend(scope.iter().cloned());
                info.has_raw = true;
            }
            for name in reads.iter().chain(writes.iter()) {
                if scope.iter().any(|s| s == name) {
                    info.captured.insert(name.clone());
                }
            }
            for name in writes {
                if scope.contains(&name) {
                    info.mutated.insert(name);
                }
            }
        }
        Walk::Free { .. } => {
            let mark = scope.len();
            for p in &func.params {
                scope.push(p.as_str().to_owned());
            }
            walk_block(&func.body, scope, mode);
            scope.truncate(mark);
        }
    }
}

pub(crate) fn for_each_child_expr<'a>(expr: &'a Expr, visit: &mut impl FnMut(&'a Expr)) {
    match &expr.kind {
        ExprKind::Index(lhs, rhs) | ExprKind::Binary(_, lhs, rhs) => {
            visit(lhs);
            visit(rhs);
        }
        ExprKind::Call(callee, args, _) => {
            visit(callee);
            for arg in args {
                visit(arg);
            }
        }
        ExprKind::Method(recv, _, args, _) => {
            visit(recv);
            for arg in args {
                visit(arg);
            }
        }
        ExprKind::Spread(inner) | ExprKind::Unary(_, inner) => visit(inner),
        ExprKind::Table(fields) => {
            for field in fields {
                match field {
                    Field::Item(val) => visit(val),
                    Field::Pair(key, val) => {
                        visit(key);
                        visit(val);
                    }
                }
            }
        }
        _ => {}
    }
}

pub(super) fn for_each_child_expr_mut(expr: &mut Expr, visit: &mut impl FnMut(&mut Expr)) {
    match &mut expr.kind {
        ExprKind::Index(lhs, rhs) | ExprKind::Binary(_, lhs, rhs) => {
            visit(lhs);
            visit(rhs);
        }
        ExprKind::Call(callee, args, _) => {
            visit(callee);
            for arg in args {
                visit(arg);
            }
        }
        ExprKind::Method(recv, _, args, _) => {
            visit(recv);
            for arg in args {
                visit(arg);
            }
        }
        ExprKind::Spread(inner) | ExprKind::Unary(_, inner) => visit(inner),
        ExprKind::Table(fields) => {
            for field in fields {
                match field {
                    Field::Item(val) => visit(val),
                    Field::Pair(key, val) => {
                        visit(key);
                        visit(val);
                    }
                }
            }
        }
        _ => {}
    }
}
