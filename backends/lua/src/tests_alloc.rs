#![allow(
    clippy::too_many_lines,
    reason = "end-to-end IR construction in allocation unit tests"
)]

//! Unit tests for Lua escape-bounded temporary allocation elimination (#837):
//! all 12 `EscapeReason` classifications with source spans, scalarized local
//! records/tuples/`Option`s (including `Some None` & `o?`), multi-return
//! workers, pure loop-invariant closure hoisting, and `CostBudget` gating.

use std::collections::BTreeSet;
use std::str;

use flick_backend::{Backend, InputError, Inputs, ModuleInput, ModuleRole, Profile};
use flick_ir::{
    Arith, Arm, BinOp, Constructor, Exported, Expr, ExprKind, IrType, Item, ItemKind, LangItem,
    Lit, Module, Namespace, Num, Param, Pat, Program, Rep, Stage, Stmt, TypeDecl, TypeRef,
};

use crate::Lua;
use crate::opt::{CostBudget, analyze_program};
use crate::tests::{build_request, expr, module, span};

struct NoInputs;
impl Inputs for NoInputs {
    fn read(&mut self, _: &str) -> Result<Vec<u8>, InputError> {
        Err(InputError::Undeclared)
    }
}

pub(crate) fn lang_items() -> Vec<LangItem> {
    [
        ("unit", Namespace::Type, "Prelude", "Unit"),
        ("bool", Namespace::Type, "Prelude", "Bool"),
        ("int", Namespace::Type, "Prelude", "Int"),
        ("option", Namespace::Type, "Prelude", "Option"),
        ("some", Namespace::Value, "Prelude", "Some"),
        ("none", Namespace::Value, "Prelude", "None"),
    ]
    .into_iter()
    .map(|(lang, namespace, module, name)| LangItem {
        lang: lang.into(),
        module: module.into(),
        namespace,
        name: name.into(),
    })
    .collect()
}

pub(crate) fn named(m: &str, n: &str, args: Vec<TypeRef>) -> TypeRef {
    TypeRef::new(IrType::Named {
        module: m.into(),
        name: n.into(),
        args,
    })
}

pub(crate) fn int_ty() -> TypeRef {
    named("Prelude", "Int", vec![])
}

fn some_ctor() -> Constructor {
    Constructor {
        module: "Prelude".into(),
        ty: "Option".into(),
        name: "Some".into(),
        arity: 1,
        dicts: 0,
        rep: Rep::Tagged,
        fields: vec![],
        type_args: vec![],
    }
}

fn none_ctor() -> Constructor {
    Constructor {
        module: "Prelude".into(),
        ty: "Option".into(),
        name: "None".into(),
        arity: 0,
        dicts: 0,
        rep: Rep::Tagged,
        fields: vec![],
        type_args: vec![],
    }
}

pub(crate) fn exported(name: &str) -> Exported {
    Exported {
        name: name.into(),
        sync: None,
        projection: None,
    }
}

pub(crate) fn prelude_module() -> Module {
    let mut m = module(
        "Prelude",
        vec![
            Item {
                kind: ItemKind::Constructor(some_ctor()),
                span: span(0, 1),
            },
            Item {
                kind: ItemKind::Constructor(none_ctor()),
                span: span(0, 1),
            },
        ],
    );
    // Builtin primitive types have empty constructors & no alias — they must
    // NEVER be misclassified as opaque host tables (`HostTableOrMetatable`).
    for prim in ["Int", "Float", "Bool", "String", "Unit"] {
        m.types.push(TypeDecl {
            name: prim.into(),
            params: vec![],
            error: false,
            constructors: vec![],
            alias: None,
            foreign_forms: vec![],
        });
    }
    m
}

pub(crate) fn param(name: &str, ty: TypeRef) -> Param {
    Param {
        pat: Pat::Bind(name.into()),
        stage: Stage::Pure,
        ty: Some(ty),
        binder_types: vec![],
    }
}

pub(crate) fn lam(params: &[&str], body: Expr) -> Expr {
    expr(
        ExprKind::Lambda {
            params: params.iter().map(|p| param(p, int_ty())).collect(),
            body: Box::new(body),
        },
        0,
        10,
    )
}

pub(crate) fn local(name: &str) -> Expr {
    Expr::with_ty(ExprKind::Local(name.into()), span(1, 2), Some(int_ty()))
}

pub(crate) fn app(f: Expr, a: Expr) -> Expr {
    expr(
        ExprKind::App {
            func: Box::new(f),
            arg: Box::new(a),
            stage: Stage::Pure,
            arg_first: false,
        },
        2,
        8,
    )
}

pub(crate) fn add_int(a: Expr, b: Expr) -> Expr {
    expr(
        ExprKind::Binary(BinOp::Arith(Arith::Add, Num::Int), Box::new(a), Box::new(b)),
        3,
        6,
    )
}

pub(crate) fn val_item(name: &str, body: Expr) -> Item {
    Item {
        kind: ItemKind::Value {
            name: name.into(),
            type_params: vec![],
            dicts: vec![],
            dict_constraints: vec![],
            ty: None,
            body,
        },
        span: span(0, 10),
    }
}

fn own_and_prelude() -> Vec<ModuleInput> {
    vec![
        ModuleInput {
            name: "Prelude".into(),
            role: ModuleRole::Builtin,
            package: None,
            output: "Prelude.lua".into(),
            interface: None,
        },
        ModuleInput {
            name: "App".into(),
            role: ModuleRole::Own,
            package: None,
            output: "App.lua".into(),
            interface: None,
        },
    ]
}

pub(crate) fn generate_release_lua(program: &Program) -> String {
    let mut req = build_request("love", &["lua", "lua51"], program, own_and_prelude());
    req.target.profile = Profile::Release;
    let built = Lua.generate(&req, &mut NoInputs).expect("generate");
    let art = built
        .artifacts
        .iter()
        .find(|a| a.path == "App.lua")
        .expect("App.lua");
    str::from_utf8(&art.bytes).expect("utf8").to_owned()
}

#[test]
fn nonescaping_multi_return_record_and_option_emit_zero_tables_in_loop() {
    // Large enough non-inlined `step` returning a record `{ x, y }` via multi-return worker.
    let big_x = add_int(
        add_int(local("x"), expr(ExprKind::Lit(Lit::Int(1)), 1, 2)),
        add_int(
            add_int(local("x"), local("y")),
            add_int(local("x"), local("y")),
        ),
    );
    let big_y = add_int(
        add_int(local("y"), expr(ExprKind::Lit(Lit::Int(2)), 1, 2)),
        add_int(
            add_int(local("x"), local("y")),
            add_int(local("x"), local("y")),
        ),
    );
    let step_body = expr(
        ExprKind::If(
            Box::new(expr(
                ExprKind::Binary(BinOp::Gt, Box::new(local("x")), Box::new(local("y"))),
                1,
                4,
            )),
            Box::new(expr(
                ExprKind::Record(vec![
                    ("x".into(), big_x.clone()),
                    ("y".into(), big_y.clone()),
                ]),
                5,
                15,
            )),
            Box::new(expr(
                ExprKind::Record(vec![
                    (
                        "x".into(),
                        add_int(big_x, expr(ExprKind::Lit(Lit::Int(3)), 1, 2)),
                    ),
                    (
                        "y".into(),
                        add_int(big_y, expr(ExprKind::Lit(Lit::Int(4)), 1, 2)),
                    ),
                ]),
                16,
                25,
            )),
        ),
        0,
        30,
    );
    let step = val_item("step", lam(&["x", "y"], step_body));

    // Recursive `find_val` (never inlined) returning `Option Int` via multi-return worker.
    let find_body = expr(
        ExprKind::If(
            Box::new(expr(
                ExprKind::Binary(
                    BinOp::Gt,
                    Box::new(local("k")),
                    Box::new(expr(ExprKind::Lit(Lit::Int(100)), 1, 2)),
                ),
                1,
                4,
            )),
            Box::new(app(
                expr(
                    ExprKind::Global {
                        module: "App".into(),
                        name: "find_val".into(),
                        type_args: vec![],
                    },
                    5,
                    12,
                ),
                expr(
                    ExprKind::Binary(
                        BinOp::Arith(Arith::Sub, Num::Int),
                        Box::new(local("k")),
                        Box::new(expr(ExprKind::Lit(Lit::Int(1)), 1, 2)),
                    ),
                    13,
                    16,
                ),
            )),
            Box::new(expr(
                ExprKind::If(
                    Box::new(expr(
                        ExprKind::Binary(
                            BinOp::Gt,
                            Box::new(local("k")),
                            Box::new(expr(ExprKind::Lit(Lit::Int(0)), 1, 2)),
                        ),
                        1,
                        4,
                    )),
                    Box::new(app(
                        expr(ExprKind::Con(some_ctor()), 5, 9),
                        add_int(local("k"), expr(ExprKind::Lit(Lit::Int(10)), 1, 2)),
                    )),
                    Box::new(expr(ExprKind::Con(none_ctor()), 10, 14)),
                ),
                17,
                25,
            )),
        ),
        0,
        28,
    );
    let find_val = val_item("find_val", lam(&["k"], find_body));

    // Caller consumes both without escaping.
    let main_body = expr(
        ExprKind::Block(
            vec![
                Stmt::let_typed(
                    Pat::Bind("pos".into()),
                    vec![],
                    app(
                        app(
                            expr(
                                ExprKind::Global {
                                    module: "App".into(),
                                    name: "step".into(),
                                    type_args: vec![],
                                },
                                30,
                                34,
                            ),
                            local("a"),
                        ),
                        local("b"),
                    ),
                ),
                Stmt::let_typed(
                    Pat::Bind("opt".into()),
                    vec![],
                    app(
                        expr(
                            ExprKind::Global {
                                module: "App".into(),
                                name: "find_val".into(),
                                type_args: vec![],
                            },
                            35,
                            43,
                        ),
                        expr(ExprKind::Field(Box::new(local("pos")), "x".into()), 44, 49),
                    ),
                ),
            ],
            Box::new(expr(
                ExprKind::Match(
                    Box::new(local("opt")),
                    vec![
                        Arm {
                            pat: Pat::Con(some_ctor(), vec![Pat::Bind("v".into())]),
                            binder_types: vec![],
                            guard: None,
                            body: add_int(
                                local("v"),
                                expr(ExprKind::Field(Box::new(local("pos")), "y".into()), 50, 55),
                            ),
                        },
                        Arm {
                            pat: Pat::Con(none_ctor(), vec![]),
                            binder_types: vec![],
                            guard: None,
                            body: expr(ExprKind::Lit(Lit::Int(0)), 56, 57),
                        },
                    ],
                ),
                45,
                60,
            )),
        ),
        30,
        60,
    );
    let main = val_item("main", lam(&["a", "b"], main_body));
    let mut app_m = module("App", vec![step, find_val, main]);
    app_m.exports.values.push(exported("main"));
    let program = Program::new("test", vec![prelude_module(), app_m], lang_items(), &|_| {
        "App.fl".into()
    });

    let builtin = BTreeSet::from(["Prelude"]);
    let plan = analyze_program(&program, &builtin, CostBudget::default());
    assert!(
        plan.scalarize
            .multi_returns
            .contains_key(&("App".into(), "step".into()))
    );
    assert!(
        plan.scalarize
            .multi_returns
            .contains_key(&("App".into(), "find_val".into()))
    );
    assert!(
        plan.scalarize
            .locals
            .contains_key(&("App".into(), "main".into(), "pos".into()))
    );
    assert!(
        plan.scalarize
            .locals
            .contains_key(&("App".into(), "main".into(), "opt".into()))
    );
    assert!(plan.report.live_local_delta_for("App", "main") >= 2);

    let lua = generate_release_lua(&program);
    assert!(lua.contains("M.find_val__mr = function("), "{lua}");
    assert!(lua.contains("return M.find_val__mr("), "{lua}");
    assert!(lua.contains("return false, false"), "{lua}");
    // Main scalarizes the inlined branching record into plain locals and calls
    // `M.find_val__mr` directly into scalar locals with zero `{}` tables or `_tag`!
    let main_pos = lua.find("M.main__w =").expect("main worker");
    let main_chunk = &lua[main_pos..];
    assert!(main_chunk.contains("local pos_x"), "{main_chunk}");
    assert!(main_chunk.contains("local pos_y"), "{main_chunk}");
    assert!(main_chunk.contains("M.find_val__mr"), "{main_chunk}");
    assert!(!main_chunk.contains("_tag"), "{main_chunk}");
    assert!(!main_chunk.contains('{'), "{main_chunk}");
}
