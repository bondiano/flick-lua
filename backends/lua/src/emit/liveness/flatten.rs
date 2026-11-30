//! Left-to-right order-preserving flattening of deeply nested Lua expressions
//! (such as deep `K.add32(K.add32(...))` chains produced by IR propagation) so
//! Lua 5.1.5 `LUAI_MAXCCALLS` (200) and `LuaJIT` `LJ_MAX_XLEVEL` / register
//! frame caps are never hit.

use std::mem;

use super::super::ast::{BinOp, Block, Expr, ExprKind, Field, LastKind, Name, Stmt, StmtKind};
use super::super::names::KERNEL;
use super::{expr_depth, for_each_child_expr_mut};

const FLATTEN_TRIGGER_DEPTH: usize = 24;
const FLATTEN_TARGET_DEPTH: usize = 12;

/// Flattens deeply nested expressions in `chunk` into sequential `local __fl_N`
/// bindings in strict left-to-right order, returning how many temps were lifted.
pub(crate) fn flatten_deep_exprs(chunk: &mut Block) -> usize {
    let mut counter = 0usize;
    flatten_block(chunk, &mut counter);
    counter
}

fn is_immutable_pure(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Nil | ExprKind::Bool(_) | ExprKind::Number(_) | ExprKind::Str(_) => true,
        ExprKind::Index(obj, key) => {
            matches!(&obj.kind, ExprKind::Name(n) if n.as_str() == KERNEL)
                && matches!(key.kind, ExprKind::Str(_))
        }
        _ => false,
    }
}

fn lift_expr(e: &mut Expr, prelude: &mut Vec<Stmt>, counter: &mut usize) {
    if is_immutable_pure(e) || matches!(e.kind, ExprKind::Spread(_)) {
        return;
    }
    *counter += 1;
    let span = e.span;
    let tmp = Name::new(format!("__fl_{counter}"));
    let taken = mem::replace(e, Expr::name(&tmp, span));
    prelude.push(Stmt::new(StmtKind::Local(tmp, Some(taken)), span));
}

fn flatten_args(head: &mut Expr, args: &mut [Expr], prelude: &mut Vec<Stmt>, counter: &mut usize) {
    flatten_expr(head, prelude, counter);
    if args.iter().any(|a| expr_depth(a) > FLATTEN_TARGET_DEPTH) {
        lift_expr(head, prelude, counter);
    }
    for i in 0..args.len() {
        if expr_depth(&args[i]) > FLATTEN_TARGET_DEPTH {
            for prev in &mut args[..i] {
                lift_expr(prev, prelude, counter);
            }
            flatten_expr(&mut args[i], prelude, counter);
            lift_expr(&mut args[i], prelude, counter);
        }
    }
}

fn flatten_table(fields: &mut [Field], prelude: &mut Vec<Stmt>, counter: &mut usize) {
    for i in 0..fields.len() {
        let is_deep = match &fields[i] {
            Field::Item(v) => expr_depth(v) > FLATTEN_TARGET_DEPTH,
            Field::Pair(k, v) => {
                expr_depth(k) > FLATTEN_TARGET_DEPTH || expr_depth(v) > FLATTEN_TARGET_DEPTH
            }
        };
        if !is_deep {
            continue;
        }
        for prev in &mut fields[..i] {
            match prev {
                Field::Item(v) => lift_expr(v, prelude, counter),
                Field::Pair(k, v) => {
                    lift_expr(k, prelude, counter);
                    lift_expr(v, prelude, counter);
                }
            }
        }
        match &mut fields[i] {
            Field::Item(v) => {
                flatten_expr(v, prelude, counter);
                lift_expr(v, prelude, counter);
            }
            Field::Pair(k, v) => {
                flatten_expr(k, prelude, counter);
                lift_expr(k, prelude, counter);
                flatten_expr(v, prelude, counter);
                lift_expr(v, prelude, counter);
            }
        }
    }
}

fn flatten_expr(e: &mut Expr, prelude: &mut Vec<Stmt>, counter: &mut usize) {
    if expr_depth(e) <= FLATTEN_TARGET_DEPTH {
        return;
    }
    match &mut e.kind {
        ExprKind::Call(callee, args, _) => flatten_args(callee, args, prelude, counter),
        ExprKind::Method(recv, _, args, _) => flatten_args(recv, args, prelude, counter),
        ExprKind::Table(fields) => flatten_table(fields, prelude, counter),
        ExprKind::Binary(BinOp::And | BinOp::Or, lhs, _) => {
            flatten_expr(lhs, prelude, counter);
            if expr_depth(lhs) > FLATTEN_TARGET_DEPTH {
                lift_expr(lhs, prelude, counter);
            }
        }
        ExprKind::Binary(_, lhs, rhs) | ExprKind::Index(lhs, rhs) => {
            flatten_expr(lhs, prelude, counter);
            if expr_depth(rhs) > FLATTEN_TARGET_DEPTH {
                lift_expr(lhs, prelude, counter);
                flatten_expr(rhs, prelude, counter);
                lift_expr(rhs, prelude, counter);
            } else if expr_depth(lhs) > FLATTEN_TARGET_DEPTH {
                lift_expr(lhs, prelude, counter);
            }
        }
        ExprKind::Unary(_, inner) | ExprKind::Spread(inner) => {
            flatten_expr(inner, prelude, counter);
            if expr_depth(inner) > FLATTEN_TARGET_DEPTH {
                lift_expr(inner, prelude, counter);
            }
        }
        _ => {}
    }
}

fn flatten_nested_fns(expr: &mut Expr, counter: &mut usize) {
    match &mut expr.kind {
        ExprKind::Function(func) => flatten_block(&mut func.body, counter),
        _ => for_each_child_expr_mut(expr, &mut |child| flatten_nested_fns(child, counter)),
    }
}

fn flatten_block(block: &mut Block, counter: &mut usize) {
    let mut out = Vec::with_capacity(block.stmts.len());
    for mut stmt in mem::take(&mut block.stmts) {
        let mut prelude = Vec::new();
        match &mut stmt.kind {
            StmtKind::Local(_, Some(e)) | StmtKind::Call(e) => {
                if expr_depth(e) > FLATTEN_TRIGGER_DEPTH {
                    flatten_expr(e, &mut prelude, counter);
                }
                flatten_nested_fns(e, counter);
            }
            StmtKind::Assign(t, v) => {
                if expr_depth(v) > FLATTEN_TRIGGER_DEPTH {
                    flatten_expr(v, &mut prelude, counter);
                }
                flatten_nested_fns(t, counter);
                flatten_nested_fns(v, counter);
            }
            StmtKind::LocalFunction(_, f) => flatten_block(&mut f.body, counter),
            StmtKind::Do(b)
            | StmtKind::While(_, b)
            | StmtKind::Repeat(b, _)
            | StmtKind::For(_, _, _, b)
            | StmtKind::Pairs(_, _, _, b) => flatten_block(b, counter),
            StmtKind::If(arms, other) => {
                for (_, b) in arms {
                    flatten_block(b, counter);
                }
                if let Some(b) = other {
                    flatten_block(b, counter);
                }
            }
            _ => {}
        }
        out.extend(prelude);
        out.push(stmt);
    }
    if let Some(LastKind::Return(e)) = block.last.as_mut().map(|l| &mut l.kind) {
        if expr_depth(e) > FLATTEN_TRIGGER_DEPTH {
            let mut prelude = Vec::new();
            flatten_expr(e, &mut prelude, counter);
            out.extend(prelude);
        }
        flatten_nested_fns(e, counter);
    }
    block.stmts = out;
}
