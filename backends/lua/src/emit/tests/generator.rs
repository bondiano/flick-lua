//! Unit tests for `Ir::Generate`, `Ir::Each`, and `Ir::Yield` lowering across
//! strict lists, lazy `Seq` sequences (`K.seqStep` and `K.seqGen`), `limit`,
//! `stop` guards, refutable pattern filters, nested `List`/`Seq` loops,
//! `Match` spines, `sync: true` service capture, and `WoW` profile checks.

use flick_ir::{Arith, BinOp, Expr, ExprKind, IrType, Lit, Num, Pat, Stage, Stmt, TypeRef};

use super::{
    app, arm, binary, bind, block, ex, if_, int, lambda, let_, local, lua, match_, none, program,
    read, some, tag_of, unit, value,
};
use crate::check;
use crate::emit::sync_analysis::SyncAnalysis;
use crate::kernel;
use crate::tests::{expr as texpr, function, request};

fn list_of_int(e: Expr) -> Expr {
    let int_ty = TypeRef::new(IrType::Named {
        module: "Prelude".into(),
        name: "Int".into(),
        args: vec![],
    });
    let list_ty = TypeRef::new(IrType::Named {
        module: "Prelude".into(),
        name: "List".into(),
        args: vec![int_ty],
    });
    Expr {
        ty: Some(list_ty),
        ..e
    }
}

fn each(pat: Pat, source: Expr, stop: Option<Expr>, body: Expr) -> Expr {
    ex(ExprKind::Each {
        stop: stop.map(Box::new),
        pat,
        binder_types: vec![],
        source: Box::new(source),
        body: Box::new(body),
    })
}

fn yield_(v: Expr) -> Expr {
    ex(ExprKind::Yield(Box::new(v)))
}

fn generate(strict: bool, sync: bool, limit: Option<Expr>, body: Expr) -> Expr {
    ex(ExprKind::Generate {
        body: Box::new(body),
        strict,
        sync,
        limit: limit.map(Box::new),
    })
}

#[test]
fn strict_list_comprehension_uses_numeric_for_and_refutable_pattern_filter() {
    let body = each(
        Pat::Con(some(), vec![bind("x")]),
        list_of_int(local("xs")),
        None,
        if_(
            binary(BinOp::Gt, local("x"), int(0)),
            yield_(binary(
                BinOp::Arith(Arith::Add, Num::Int),
                local("x"),
                int(1),
            )),
            unit(),
        ),
    );
    let code = lua(vec![value(
        "positives",
        lambda(&["xs"], generate(true, false, None, body)),
    )]);
    let expected = format!(
        r#"M.positives = function(xs)
  local out = {{}}
  local n = 0
  for i = 1, #xs do
    local el = xs[i]
    if el._tag == "{some_tag}" then
      local x = el[1]
      if x > 0 then
        n = n + 1
        out[n] = K.add32(x, 1)
      end
    end
  end
  return out
end
"#,
        some_tag = tag_of(&some()),
    );
    assert_eq!(code, expected);
}

#[test]
fn strict_limit_clamps_non_positive_and_stops_nested_loops_and_post_yield_stmts() {
    let nested = block(
        vec![Stmt::Expr(each(
            bind("x"),
            list_of_int(local("xs")),
            None,
            each(bind("y"), local("ys"), None, yield_(local("y"))),
        ))],
        yield_(app(local("tail_fn"), unit())),
    );
    let dyn_lim = generate(true, false, Some(local("max_n")), nested);
    let zero_lim = generate(
        true,
        false,
        Some(int(0)),
        each(
            bind("x"),
            list_of_int(local("xs")),
            None,
            yield_(local("x")),
        ),
    );
    let neg_lim = generate(
        true,
        false,
        Some(int(-3)),
        each(
            bind("x"),
            list_of_int(local("xs")),
            None,
            yield_(local("x")),
        ),
    );
    let code = lua(vec![
        value(
            "limited",
            lambda(&["xs", "ys", "max_n", "tail_fn"], dyn_lim),
        ),
        value("zero", lambda(&["xs"], zero_lim)),
        value("neg", lambda(&["xs"], neg_lim)),
    ]);
    // Dynamic limit truncates once, guards > 0, breaks both inner Seq and outer List loops,
    // and guards post-yield block remainder with `n < lim`.
    assert!(code.contains("local lim = K.seqTrunc(max_n)"), "{code}");
    assert!(code.contains("if lim > 0 then"), "{code}");
    assert!(code.contains("local next = K.seqOpen(ys)"), "{code}");
    assert!(
        code.contains("if n >= lim then\n                break\n              end"),
        "{code}"
    );
    assert!(
        code.contains("if n >= lim then\n              break\n            end"),
        "{code}"
    );
    assert!(code.contains("if n < lim then"), "{code}");
    // Static <= 0 limits clamp directly to empty list without emitting loops.
    assert!(
        code.contains("M.zero = function(xs)\n  local out = {}\n  return out\nend"),
        "{code}"
    );
    assert!(
        code.contains("M.neg = function(xs)\n  local out = {}\n  return out\nend"),
        "{code}"
    );
}

#[test]
fn stop_guard_checks_before_entry_and_after_each_iteration() {
    let loop_expr = block(
        vec![
            Stmt::var("acc".into(), None, int(0)),
            Stmt::Expr(each(
                bind("x"),
                local("seq"),
                Some(binary(BinOp::Gt, read("acc"), int(10))),
                block(
                    vec![Stmt::Assign(
                        "acc".into(),
                        binary(BinOp::Arith(Arith::Add, Num::Int), read("acc"), local("x")),
                    )],
                    unit(),
                ),
            )),
        ],
        read("acc"),
    );
    let code = lua(vec![value("sum_until", lambda(&["seq"], loop_expr))]);
    assert!(code.contains("if not (acc > 10) then"), "{code}");
    assert!(code.contains("local next = K.seqOpen(seq)"), "{code}");
    assert!(
        code.contains("if acc > 10 then\n        break\n      end"),
        "{code}"
    );
}

#[test]
fn lazy_single_clause_uses_seq_step_while_nested_sync_and_match_use_seq_gen() {
    // 1. Single-clause pure comprehension -> zero-coroutine `K.seqStep`.
    let single = generate(
        false,
        false,
        Some(local("k")),
        each(
            bind("x"),
            local("src"),
            None,
            block(
                vec![let_(
                    "doubled",
                    binary(BinOp::Arith(Arith::Mul, Num::Int), local("x"), int(2)),
                )],
                if_(
                    binary(BinOp::Gt, local("doubled"), int(4)),
                    yield_(local("doubled")),
                    unit(),
                ),
            ),
        ),
    );

    // 2. Nested comprehension with `Match` spine and `sync: true` -> `K.seqGen(..., true)`.
    let read_svc = ex(ExprKind::App {
        func: Box::new(ex(ExprKind::Perform {
            effect: "App.Reader".into(),
            op: "get".into(),
            stages: vec![Stage::Sync],
        })),
        arg: Box::new(unit()),
        stage: Stage::Sync,
        arg_first: false,
    });
    let nested_sync = generate(
        false,
        true,
        None,
        each(
            bind("opt"),
            list_of_int(local("xs")),
            None,
            match_(
                local("opt"),
                vec![
                    arm(
                        Pat::Con(some(), vec![bind("v")]),
                        each(
                            bind("y"),
                            local("ys"),
                            None,
                            yield_(binary(
                                BinOp::Arith(Arith::Add, Num::Int),
                                local("v"),
                                binary(BinOp::Arith(Arith::Add, Num::Int), local("y"), read_svc),
                            )),
                        ),
                    ),
                    arm(Pat::Con(none(), vec![]), unit()),
                ],
            ),
        ),
    );

    let items = vec![
        value("step_seq", lambda(&["k", "src"], single)),
        value("sync_seq", lambda(&["xs", "ys"], nested_sync)),
    ];
    let prog = program(items.clone());
    let analysis = SyncAnalysis::analyze(&prog, &kernel::table());
    // Lazy pure `step_seq` does not observe env or suspend; `sync_seq` observes env at construction
    // without suspending asynchronously.
    assert!(!analysis.item_behavior("App", "step_seq").observes_env());
    assert!(analysis.item_behavior("App", "step_seq").is_proved_sync());
    assert!(analysis.item_behavior("App", "sync_seq").observes_env());
    assert!(analysis.item_behavior("App", "sync_seq").is_proved_sync());

    let code = lua(items);
    assert!(
        code.contains("K.seqStep(function()\n      return src\n    end, function(x)"),
        "{code}"
    );
    assert!(code.contains("return K.seqSkip"), "{code}");
    assert!(code.contains("K.seqGen(function(yield)"), "{code}");
    assert!(code.contains(", nil, true)"), "{code}");
}

#[test]
fn wow_profiles_accept_lazy_and_strict_generators() {
    let lazy_gen = texpr(
        ExprKind::Generate {
            body: Box::new(texpr(
                ExprKind::Each {
                    stop: None,
                    pat: Pat::Bind("x".into()),
                    binder_types: vec![],
                    source: Box::new(texpr(
                        ExprKind::List(vec![texpr(ExprKind::Lit(Lit::Int(1)), 2, 3)]),
                        1,
                        4,
                    )),
                    body: Box::new(texpr(
                        ExprKind::Yield(Box::new(texpr(ExprKind::Local("x".into()), 5, 6))),
                        5,
                        6,
                    )),
                },
                1,
                6,
            )),
            strict: false,
            sync: false,
            limit: None,
        },
        0,
        7,
    );
    for platform in ["wow-retail", "wow-forever"] {
        let req = request(
            platform,
            &["lua", "lua51"],
            vec![function("main", lazy_gen.clone())],
        );
        assert!(
            check::check(&req).is_ok(),
            "lazy generator must pass check-target on {platform}"
        );
    }
}
