#![allow(
    clippy::too_many_lines,
    reason = "end-to-end IR construction in escape & hoisting unit tests"
)]

//! Unit tests for Lua escape-boundary classifications (exact `EscapeReason`
//! & source `Span`s), pure loop-invariant closure hoisting, and `CostBudget`
//! local-pressure gating (#837).

use std::collections::BTreeSet;

use flick_ir::{
    Adapter, BinOp, Binding, Constructor, Expr, ExprKind, Foreign, ForeignMode, ForeignTypeForm,
    IrType, Item, ItemKind, Lit, Pat, Program, Rep, Stmt, TypeDecl, TypeRef,
};

use crate::opt::{AllocationKind, CostBudget, EscapeReason, EscapeStatus, analyze_program};
use crate::tests::{expr, module, span};
use crate::tests_alloc::{
    add_int, app, exported, generate_release_lua, int_ty, lam, lang_items, local, named, param,
    prelude_module, val_item,
};

#[test]
fn escape_analysis_reports_exact_reasons_and_spans_for_every_boundary() {
    let secret_decl = TypeDecl {
        name: "SecretHp".into(),
        params: vec![],
        error: false,
        constructors: vec![],
        alias: None,
        foreign_forms: vec![ForeignTypeForm {
            attr: "lua".into(),
            form: "secret".into(),
            from: None,
        }],
    };
    let opaque_decl = TypeDecl {
        name: "HostTable".into(),
        params: vec![],
        error: false,
        constructors: vec![],
        alias: None,
        foreign_forms: vec![],
    };
    let host_sink = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "sink".into(),
            source_name: None,
            mode: ForeignMode::Pure,
            binding: Binding::Global {
                name: "tostring".into(),
            },
            stages: vec![false],
            dicts: 0,
            arity: 1,
            adapter: Adapter::default(),
            catch: None,
            type_params: vec![],
            ty: None,
        }),
        span: span(0, 5),
    };
    let gadt_ctor = Constructor {
        module: "App".into(),
        ty: "Boxed".into(),
        name: "Pack".into(),
        arity: 1,
        dicts: 1,
        rep: Rep::Tagged,
        fields: vec![],
        type_args: vec![],
    };

    let rec_at = |s, e, ty: Option<TypeRef>| {
        Expr::with_ty(
            ExprKind::Record(vec![("x".into(), expr(ExprKind::Lit(Lit::Int(1)), s, e))]),
            span(s, e),
            ty,
        )
    };
    let secret_ty = named("App", "SecretHp", vec![]);
    let opaque_ty = named("App", "HostTable", vec![]);
    let generic_ty = TypeRef::new(IrType::Var("a".into()));

    let stmts = vec![
        // 1. SecretPayload (10..15)
        Stmt::let_typed(
            Pat::Bind("r_sec".into()),
            vec![],
            rec_at(10, 15, Some(secret_ty)),
        ),
        // 2. HostTableOrMetatable (20..25)
        Stmt::let_typed(
            Pat::Bind("r_host".into()),
            vec![],
            rec_at(20, 25, Some(opaque_ty)),
        ),
        // 3. GenericBoundary (30..35)
        Stmt::let_typed(
            Pat::Bind("r_gen".into()),
            vec![],
            rec_at(30, 35, Some(generic_ty)),
        ),
        // 4. ForeignBoundary (40..45)
        Stmt::let_typed(Pat::Bind("r_ffi".into()), vec![], rec_at(40, 45, None)),
        Stmt::Expr(app(
            expr(
                ExprKind::Global {
                    module: "App".into(),
                    name: "sink".into(),
                    type_args: vec![],
                },
                46,
                49,
            ),
            local("r_ffi"),
        )),
        // 5. RetainedCallback (50..55)
        Stmt::let_typed(Pat::Bind("r_cb".into()), vec![], rec_at(50, 55, None)),
        Stmt::Expr(lam(&["_"], local("r_cb"))),
        // 6. UnknownCallee (60..65)
        Stmt::let_typed(Pat::Bind("r_unk".into()), vec![], rec_at(60, 65, None)),
        Stmt::Expr(app(local("f"), local("r_unk"))),
        // 7. AliasedOrHistory (70..75)
        Stmt::let_typed(Pat::Bind("r_alias".into()), vec![], rec_at(70, 75, None)),
        Stmt::Expr(expr(ExprKind::List(vec![local("r_alias")]), 76, 79)),
        // 8. GadtEvidence (80..85)
        Stmt::let_typed(
            Pat::Bind("r_gadt".into()),
            vec![],
            Expr::with_ty(
                ExprKind::Record(vec![("x".into(), expr(ExprKind::Lit(Lit::Int(1)), 80, 85))]),
                span(80, 85),
                None,
            ),
        ),
        Stmt::Expr(app(expr(ExprKind::Con(gadt_ctor), 86, 89), local("r_gadt"))),
        // 9. Persistence (90..95) - returned from block
        Stmt::let_typed(Pat::Bind("r_ret".into()), vec![], rec_at(90, 95, None)),
    ];
    let body = expr(ExprKind::Block(stmts, Box::new(local("r_ret"))), 0, 100);
    let mut app_m = module(
        "App",
        vec![host_sink, val_item("check_all", lam(&["f"], body))],
    );
    app_m.types.extend([secret_decl, opaque_decl]);
    let program = Program::new("test", vec![prelude_module(), app_m], lang_items(), &|_| {
        "App.fl".into()
    });
    let builtin = BTreeSet::from(["Prelude"]);
    let plan = analyze_program(&program, &builtin, CostBudget::default());

    for (binding, expected_reason, expected_span) in [
        ("r_sec", EscapeReason::SecretPayload, span(10, 15)),
        ("r_host", EscapeReason::HostTableOrMetatable, span(20, 25)),
        ("r_gen", EscapeReason::GenericBoundary, span(30, 35)),
        ("r_ffi", EscapeReason::ForeignBoundary, span(40, 45)),
        ("r_cb", EscapeReason::RetainedCallback, span(50, 55)),
        ("r_unk", EscapeReason::UnknownCallee, span(60, 65)),
        ("r_alias", EscapeReason::AliasedOrHistory, span(70, 75)),
        ("r_gadt", EscapeReason::GadtEvidence, span(80, 85)),
        ("r_ret", EscapeReason::Persistence, span(90, 95)),
    ] {
        let found = plan
            .report
            .escaping_with(expected_reason)
            .find(|d| d.binding == binding && d.span == expected_span);
        assert!(
            found.is_some(),
            "missing {binding} -> {} at {expected_span:?} in {:#?}",
            expected_reason.label(),
            plan.report.decisions
        );
    }
}

#[test]
fn closure_hoisting_hoists_pure_loop_lambda_and_declines_mutable_env_and_budget_cap() {
    // Pure invariant lambda inside `while` loop (span 10..20) + mutable-capturing
    // lambda inside same loop (span 30..40).
    let pure_lam = expr(
        ExprKind::Lambda {
            params: vec![param("z", int_ty())],
            body: Box::new(add_int(local("z"), local("k"))),
        },
        10,
        20,
    );
    let mut_lam = expr(
        ExprKind::Lambda {
            params: vec![param("z", int_ty())],
            body: Box::new(add_int(local("z"), expr(ExprKind::Var("i".into()), 32, 33))),
        },
        30,
        40,
    );
    let loop_body = expr(
        ExprKind::Block(
            vec![
                // Pass lambdas to dynamic higher-order param `apply` so beta reduction
                // keeps them as closures and tests loop-invariant closure hoisting.
                Stmt::Expr(app(local("apply"), pure_lam)),
                Stmt::Expr(app(local("apply"), mut_lam)),
                Stmt::Assign(
                    "i".into(),
                    add_int(
                        expr(ExprKind::Var("i".into()), 45, 46),
                        expr(ExprKind::Lit(Lit::Int(1)), 47, 48),
                    ),
                ),
            ],
            Box::new(expr(ExprKind::Lit(Lit::Unit), 49, 50)),
        ),
        5,
        55,
    );
    let while_e = expr(
        ExprKind::Loop {
            condition: Box::new(expr(
                ExprKind::Binary(
                    BinOp::Lt,
                    Box::new(Expr::with_ty(
                        ExprKind::Var("i".into()),
                        span(2, 3),
                        Some(int_ty()),
                    )),
                    Box::new(local("n")),
                ),
                1,
                4,
            )),
            body: Box::new(loop_body),
        },
        0,
        60,
    );
    let fn_body = expr(
        ExprKind::Block(
            vec![Stmt::var(
                "i".into(),
                Some(int_ty()),
                expr(ExprKind::Lit(Lit::Int(0)), 0, 1),
            )],
            Box::new(while_e),
        ),
        0,
        65,
    );
    let mut app_m = module(
        "App",
        vec![val_item("main", lam(&["apply", "n", "k"], fn_body))],
    );
    app_m.exports.values.push(exported("main"));
    let program = Program::new("test", vec![prelude_module(), app_m], lang_items(), &|_| {
        "App.fl".into()
    });
    let builtin = BTreeSet::from(["Prelude"]);

    // With default budget: pure lambda hoisted, mutable-var lambda declined (`CapturedMutableEnv`).
    let plan = analyze_program(&program, &builtin, CostBudget::default());
    assert_eq!(
        plan.report.closures_hoisted, 1,
        "{:#?}",
        plan.report.decisions
    );
    assert!(
        plan.report
            .scalarized_decisions()
            .any(|d| d.kind == AllocationKind::Closure && d.span == span(10, 20))
    );
    assert!(
        plan.report
            .escaping_with(EscapeReason::CapturedMutableEnv)
            .any(|d| d.kind == AllocationKind::Closure && d.span == span(30, 40))
    );

    // Emitted Lua hoists `fn_h` BEFORE `while` and keeps inner mutable lambda inside `while`.
    let lua = generate_release_lua(&program);
    let hoist_pos = lua.find("local fn_h = function(").expect("hoisted closure");
    let while_pos = lua.find("while i < n do").expect("while loop");
    assert!(hoist_pos < while_pos, "{lua}");
    assert!(lua[while_pos..].contains("apply(fn_h)"), "{lua}");

    // With zero local-pressure budget: pure closure is declined with `LocalPressureCap`!
    let capped = analyze_program(
        &program,
        &builtin,
        CostBudget {
            max_live_local_delta_per_fn: 0,
            ..CostBudget::default()
        },
    );
    assert_eq!(capped.report.closures_hoisted, 0);
    assert!(
        capped
            .report
            .escaping_with(EscapeReason::LocalPressureCap)
            .any(|d| d.span == span(10, 20)
                && d.status == EscapeStatus::Escaping(EscapeReason::LocalPressureCap))
    );
}

#[test]
fn overlay_operands_keep_materialized_records_for_new_shapes() {
    let initializer = expr(ExprKind::Record(vec![("x".into(), local("n"))]), 10, 15);
    let overlay = expr(
        ExprKind::RecordOverlay(Box::new(local("base")), Box::new(local("right"))),
        20,
        30,
    );
    let body = expr(
        ExprKind::Block(
            vec![Stmt::let_typed(
                Pat::Bind("base".into()),
                vec![],
                initializer,
            )],
            Box::new(overlay),
        ),
        0,
        35,
    );
    let app = module("App", vec![val_item("merge", lam(&["n", "right"], body))]);
    let program = Program::new("test", vec![prelude_module(), app], lang_items(), &|_| {
        "App.fl".into()
    });
    let plan = analyze_program(
        &program,
        &BTreeSet::from(["Prelude"]),
        CostBudget::default(),
    );
    assert!(
        plan.report
            .escaping_with(EscapeReason::AliasedOrHistory)
            .any(|decision| decision.binding == "base" && decision.span == span(10, 15)),
        "{:#?}",
        plan.report.decisions
    );
}
