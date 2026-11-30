//! Safe local-slot reuse for dead non-captured Lua locals within lexical blocks.

use std::collections::{BTreeMap, BTreeSet};

use super::super::ast::{Block, Expr, ExprKind, Function, LastKind, Name, Stmt, StmtKind};
use super::super::names::{KERNEL, MODULE, NAMESPACE};
use super::{
    analyze_function, collect_free_in_expr, collect_free_in_stmt, for_each_child_expr_mut,
};

/// Statistics produced by [`reuse_local_slots`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ReuseStats {
    pub slots_reused: usize,
    pub functions_rewritten: usize,
    pub skipped_raw: usize,
    pub preserved_captures: usize,
}

/// Rewrites functions in `chunk` whose lexical local pressure exceeds `threshold`.
pub(crate) fn reuse_local_slots(chunk: &mut Block, threshold: usize) -> ReuseStats {
    let mut stats = ReuseStats::default();
    reuse_in_fn(&[], chunk, threshold, &mut stats);
    stats
}

fn reuse_in_fn(params: &[Name], body: &mut Block, threshold: usize, stats: &mut ReuseStats) {
    let info = analyze_function(params, body);
    stats.preserved_captures += info.captured.len();
    if info.has_raw {
        stats.skipped_raw += 1;
    } else if info.peak_lexical_locals > threshold {
        let before = stats.slots_reused;
        reuse_in_block(body, None, &info.captured, stats);
        if stats.slots_reused > before {
            stats.functions_rewritten += 1;
        }
    }
    visit_nested_fns(body, &mut |func| {
        reuse_in_fn(&func.params, &mut func.body, threshold, stats);
    });
}

fn compute_last_uses(
    block: &Block,
    repeat_cond: Option<&Expr>,
) -> (BTreeMap<String, usize>, BTreeMap<String, usize>) {
    let n = block.stmts.len();
    let mut last_use = BTreeMap::new();
    let mut decls = BTreeMap::new();
    for (idx, stmt) in block.stmts.iter().enumerate() {
        if let StmtKind::Local(name, _) = &stmt.kind {
            *decls.entry(name.as_str().to_owned()).or_insert(0usize) += 1;
            last_use.insert(name.as_str().to_owned(), idx);
        }
        let (mut bound, mut reads, mut writes, mut raw) =
            (Vec::new(), BTreeSet::new(), BTreeSet::new(), false);
        collect_free_in_stmt(stmt, &mut bound, &mut reads, &mut writes, &mut raw);
        for name in reads.into_iter().chain(writes) {
            if let Some(slot) = last_use.get_mut(&name) {
                *slot = idx;
            }
        }
    }
    let ret = block.last.as_ref().and_then(|l| match &l.kind {
        LastKind::Return(e) => Some(e),
        _ => None,
    });
    for tail in ret.into_iter().chain(repeat_cond) {
        let (mut bound, mut reads, mut writes, mut raw) =
            (Vec::new(), BTreeSet::new(), BTreeSet::new(), false);
        collect_free_in_expr(tail, &mut bound, &mut reads, &mut writes, &mut raw);
        for name in reads.into_iter().chain(writes) {
            if let Some(slot) = last_use.get_mut(&name) {
                *slot = n;
            }
        }
    }
    (last_use, decls)
}

fn reuse_in_block(
    block: &mut Block,
    mut repeat_cond: Option<&mut Expr>,
    captured: &BTreeSet<String>,
    stats: &mut ReuseStats,
) {
    let (last_use, decls) = compute_last_uses(block, repeat_cond.as_deref());
    let mut pool: Vec<(Name, usize)> = Vec::new();
    let mut rewrites: Vec<(usize, String, Name)> = Vec::new();

    for idx in 0..block.stmts.len() {
        let StmtKind::Local(name, _) = &block.stmts[idx].kind else {
            continue;
        };
        let key = name.as_str().to_owned();
        if matches!(key.as_str(), "_" | MODULE | NAMESPACE | KERNEL)
            || captured.contains(&key)
            || decls.get(&key).copied().unwrap_or(0) != 1
        {
            continue;
        }
        let until = last_use.get(&key).copied().unwrap_or(idx);
        if let Some(pos) = pool.iter().position(|(slot, dead_at)| {
            *dead_at < idx && !is_declared_in_slice(&block.stmts[idx + 1..], slot.as_str())
        }) {
            let donor = pool[pos].0.clone();
            pool[pos].1 = until;
            rewrites.push((idx, key, donor));
        } else {
            pool.push((name.clone(), until));
        }
    }

    for (idx, old, donor) in rewrites {
        let span = block.stmts[idx].span;
        let rhs = match &mut block.stmts[idx].kind {
            StmtKind::Local(_, init) => init
                .take()
                .unwrap_or_else(|| Expr::new(ExprKind::Nil, span)),
            _ => unreachable!(),
        };
        block.stmts[idx] = Stmt::new(StmtKind::Assign(Expr::name(&donor, span), rhs), span);
        for later in &mut block.stmts[idx + 1..] {
            rename_stmt(later, &old, &donor);
        }
        if let Some(LastKind::Return(expr)) = block.last.as_mut().map(|l| &mut l.kind) {
            rename_expr(expr, &old, &donor);
        }
        if let Some(cond) = repeat_cond.as_deref_mut() {
            rename_expr(cond, &old, &donor);
        }
        stats.slots_reused += 1;
    }

    for stmt in &mut block.stmts {
        match &mut stmt.kind {
            StmtKind::Do(inner)
            | StmtKind::While(_, inner)
            | StmtKind::For(_, _, _, inner)
            | StmtKind::Pairs(_, _, _, inner) => reuse_in_block(inner, None, captured, stats),
            StmtKind::Repeat(inner, cond) => reuse_in_block(inner, Some(cond), captured, stats),
            StmtKind::If(arms, other) => {
                for (_, inner) in arms {
                    reuse_in_block(inner, None, captured, stats);
                }
                if let Some(inner) = other {
                    reuse_in_block(inner, None, captured, stats);
                }
            }
            _ => {}
        }
    }
}

fn is_declared_in_slice(stmts: &[Stmt], name: &str) -> bool {
    stmts.iter().any(|s| match &s.kind {
        StmtKind::Args(names) => names.iter().any(|n| n.as_str() == name),
        StmtKind::Local(n, _) | StmtKind::LocalFunction(n, _) => n.as_str() == name,
        StmtKind::Do(b) | StmtKind::While(_, b) | StmtKind::Repeat(b, _) => {
            is_declared_in_slice(&b.stmts, name)
        }
        StmtKind::If(arms, other) => {
            arms.iter()
                .any(|(_, b)| is_declared_in_slice(&b.stmts, name))
                || other
                    .as_ref()
                    .is_some_and(|b| is_declared_in_slice(&b.stmts, name))
        }
        StmtKind::For(n, _, _, b) => n.as_str() == name || is_declared_in_slice(&b.stmts, name),
        StmtKind::Pairs(k, v, _, b) => {
            k.as_str() == name || v.as_str() == name || is_declared_in_slice(&b.stmts, name)
        }
        _ => false,
    })
}

fn rename_block(block: &mut Block, old: &str, new: &Name) {
    for stmt in &mut block.stmts {
        if rename_stmt(stmt, old, new) {
            return;
        }
    }
    if let Some(LastKind::Return(expr)) = block.last.as_mut().map(|l| &mut l.kind) {
        rename_expr(expr, old, new);
    }
}

fn rename_stmt(stmt: &mut Stmt, old: &str, new: &Name) -> bool {
    match &mut stmt.kind {
        StmtKind::Args(names) => return names.iter().any(|n| n.as_str() == old),
        StmtKind::Local(name, init) => {
            if let Some(expr) = init {
                rename_expr(expr, old, new);
            }
            return name.as_str() == old;
        }
        StmtKind::LocalFunction(name, _) => return name.as_str() == old,
        StmtKind::Assign(target, val) => {
            rename_expr(target, old, new);
            rename_expr(val, old, new);
        }
        StmtKind::Call(expr) => rename_expr(expr, old, new),
        StmtKind::Do(block) => rename_block(block, old, new),
        StmtKind::While(cond, block) => {
            rename_expr(cond, old, new);
            rename_block(block, old, new);
        }
        StmtKind::Repeat(block, cond) => {
            let mut shadowed = false;
            for inner in &mut block.stmts {
                if rename_stmt(inner, old, new) {
                    shadowed = true;
                    break;
                }
            }
            if !shadowed {
                if let Some(LastKind::Return(expr)) = block.last.as_mut().map(|l| &mut l.kind) {
                    rename_expr(expr, old, new);
                }
                rename_expr(cond, old, new);
            }
        }
        StmtKind::If(arms, other) => {
            for (cond, block) in arms {
                rename_expr(cond, old, new);
                rename_block(block, old, new);
            }
            if let Some(block) = other {
                rename_block(block, old, new);
            }
        }
        StmtKind::For(name, start, stop, block) => {
            rename_expr(start, old, new);
            rename_expr(stop, old, new);
            if name.as_str() != old {
                rename_block(block, old, new);
            }
        }
        StmtKind::Pairs(key, val, table, block) => {
            rename_expr(table, old, new);
            if key.as_str() != old && val.as_str() != old {
                rename_block(block, old, new);
            }
        }
        StmtKind::Raw(_) => {}
    }
    false
}

fn rename_expr(expr: &mut Expr, old: &str, new: &Name) {
    match &mut expr.kind {
        ExprKind::Name(name) if name.as_str() == old => *name = new.clone(),
        ExprKind::Function(_) => {}
        _ => for_each_child_expr_mut(expr, &mut |child| rename_expr(child, old, new)),
    }
}

fn visit_nested_fns(block: &mut Block, visit: &mut impl FnMut(&mut Function)) {
    for stmt in &mut block.stmts {
        match &mut stmt.kind {
            StmtKind::Local(_, Some(expr)) | StmtKind::Call(expr) => {
                visit_nested_fns_expr(expr, visit);
            }
            StmtKind::LocalFunction(_, func) => visit(func),
            StmtKind::Assign(target, val) => {
                visit_nested_fns_expr(target, visit);
                visit_nested_fns_expr(val, visit);
            }
            StmtKind::Do(inner) => visit_nested_fns(inner, visit),
            StmtKind::While(cond, inner) | StmtKind::Repeat(inner, cond) => {
                visit_nested_fns_expr(cond, visit);
                visit_nested_fns(inner, visit);
            }
            StmtKind::If(arms, other) => {
                for (cond, inner) in arms {
                    visit_nested_fns_expr(cond, visit);
                    visit_nested_fns(inner, visit);
                }
                if let Some(inner) = other {
                    visit_nested_fns(inner, visit);
                }
            }
            StmtKind::For(_, start, stop, inner) => {
                visit_nested_fns_expr(start, visit);
                visit_nested_fns_expr(stop, visit);
                visit_nested_fns(inner, visit);
            }
            StmtKind::Pairs(_, _, table, inner) => {
                visit_nested_fns_expr(table, visit);
                visit_nested_fns(inner, visit);
            }
            _ => {}
        }
    }
    if let Some(LastKind::Return(expr)) = block.last.as_mut().map(|l| &mut l.kind) {
        visit_nested_fns_expr(expr, visit);
    }
}

fn visit_nested_fns_expr(expr: &mut Expr, visit: &mut impl FnMut(&mut Function)) {
    match &mut expr.kind {
        ExprKind::Function(func) => visit(func),
        _ => for_each_child_expr_mut(expr, &mut |child| visit_nested_fns_expr(child, visit)),
    }
}
