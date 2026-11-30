//! Unit tests for Lua host-observable FFI contracts (#839):
//! dynamic lookup vs. stable/snapshot aliases, caller-sensitive & intrinsic
//! lowering, release optimizer boundaries, Blizzard Midnight secret values,
//! profile/version provenance, and fail-closed diagnostics.

use std::str;

use flick_backend::{
    Backend, InputError, Inputs, ModuleInput, ModuleRole, Profile, Span as WireSpan,
};
use flick_ir::{
    Adapter, AdapterArg, BackendAdapter, BinOp, Binding, Expr, ExprKind, Foreign, ForeignMode,
    ForeignTypeForm, InstanceInfo, IrType, Item, ItemKind, LangItem, Lit, Namespace, Param, Pat,
    Program, Stage, Stmt, TypeDecl, TypeRef,
};

use crate::Lua;
use crate::tests::{build_request, expr, function, module, span};

struct NoInputs;
impl Inputs for NoInputs {
    fn read(&mut self, _: &str) -> Result<Vec<u8>, InputError> {
        Err(InputError::Undeclared)
    }
}

fn lang_items() -> Vec<LangItem> {
    [
        ("unit", "Unit"),
        ("bool", "Bool"),
        ("int", "Int"),
        ("string", "String"),
        ("option", "Option"),
        ("list", "List"),
    ]
    .into_iter()
    .map(|(lang, name)| LangItem {
        lang: lang.into(),
        module: "Prelude".into(),
        namespace: Namespace::Type,
        name: name.into(),
    })
    .collect()
}

fn named(module: &str, name: &str, args: Vec<TypeRef>) -> TypeRef {
    TypeRef::new(IrType::Named {
        module: module.into(),
        name: name.into(),
        args,
    })
}

fn arrow(param: TypeRef, stage: Stage, result: TypeRef) -> TypeRef {
    TypeRef::new(IrType::Fun {
        param,
        stage,
        result,
    })
}

fn word(name: &str, args: Vec<AdapterArg>, start: u32, end: u32) -> BackendAdapter {
    BackendAdapter {
        name: name.into(),
        args,
        span: span(start, end),
    }
}

fn own_app() -> Vec<ModuleInput> {
    vec![ModuleInput {
        name: "App".into(),
        role: ModuleRole::Own,
        package: None,
        output: "App.lua".into(),
        interface: None,
    }]
}

fn wire_span(start: u32, end: u32) -> WireSpan {
    WireSpan {
        file: 0,
        start,
        end,
    }
}

fn app_call(callee: &str, arg: Expr, start: u32, end: u32) -> Expr {
    expr(
        ExprKind::App {
            func: Box::new(expr(
                ExprKind::Global {
                    module: "App".into(),
                    name: callee.into(),
                    type_args: vec![],
                },
                start,
                end,
            )),
            arg: Box::new(arg),
            stage: Stage::Pure,
            arg_first: false,
        },
        start,
        end,
    )
}

fn foreign_item(
    name: &str,
    global: &str,
    mode: ForeignMode,
    ty: TypeRef,
    arity: usize,
    words: Vec<BackendAdapter>,
) -> Item {
    Item {
        kind: ItemKind::Foreign(Foreign {
            name: name.into(),
            source_name: None,
            mode,
            binding: Binding::Global {
                name: global.into(),
            },
            stages: vec![mode != ForeignMode::Pure; arity.max(1)],
            dicts: 0,
            arity,
            adapter: Adapter {
                words,
                ..Adapter::default()
            },
            catch: None,
            type_params: vec![],
            ty: Some(ty),
        }),
        span: span(0, 10),
    }
}

fn generate_app_lua(program: &Program, platform: &str, profile: Profile) -> String {
    let mut req = build_request(platform, &["lua", "lua51"], program, own_app());
    req.target.profile = profile;
    let built = Lua
        .generate(&req, &mut NoInputs)
        .expect("generate succeeds");
    let art = built
        .artifacts
        .iter()
        .find(|a| a.path == "App.lua")
        .expect("App.lua");
    str::from_utf8(&art.bytes).expect("utf8").to_owned()
}

#[test]
fn dynamic_lookup_never_aliases_while_stable_permits_release_alias_and_snapshot_always_aliases() {
    let int = || named("Prelude", "Int", vec![]);
    let fn_ty = || arrow(int(), Stage::Pure, int());
    let dyn_f = foreign_item("dyn_f", "math.abs", ForeignMode::Pure, fn_ty(), 1, vec![]);
    let stable_f = foreign_item(
        "stable_f",
        "math.floor",
        ForeignMode::Pure,
        fn_ty(),
        1,
        vec![word(
            "lookup",
            vec![AdapterArg::Word("stable".into())],
            1,
            2,
        )],
    );
    let snap_f = foreign_item(
        "snap_f",
        "math.ceil",
        ForeignMode::Pure,
        fn_ty(),
        1,
        vec![word(
            "lookup",
            vec![AdapterArg::Word("snapshot".into())],
            3,
            4,
        )],
    );
    let body = expr(
        ExprKind::Block(
            vec![
                Stmt::Expr(app_call(
                    "dyn_f",
                    expr(ExprKind::Lit(Lit::Int(1)), 10, 11),
                    10,
                    15,
                )),
                Stmt::Expr(app_call(
                    "stable_f",
                    expr(ExprKind::Lit(Lit::Int(2)), 16, 17),
                    16,
                    21,
                )),
            ],
            Box::new(app_call(
                "snap_f",
                expr(ExprKind::Lit(Lit::Int(3)), 22, 23),
                22,
                27,
            )),
        ),
        10,
        28,
    );
    let m = module("App", vec![dyn_f, stable_f, snap_f, function("main", body)]);
    let program = Program::new("test", vec![m], lang_items(), &|_| "App.fl".into());

    let debug_lua = generate_app_lua(&program, "love", Profile::Debug);
    assert!(!debug_lua.contains("alias_dyn_f"), "{debug_lua}");
    assert!(!debug_lua.contains("alias_stable_f"), "{debug_lua}");
    assert!(
        debug_lua.contains("local alias_snap_f = math.ceil"),
        "{debug_lua}"
    );
    assert!(debug_lua.contains("math.abs(1)"), "{debug_lua}");
    assert!(debug_lua.contains("math.floor(2)"), "{debug_lua}");

    let release_lua = generate_app_lua(&program, "love", Profile::Release);
    assert!(!release_lua.contains("alias_dyn_f"), "{release_lua}");
    assert!(
        release_lua.contains("local alias_stable_f = math.floor"),
        "{release_lua}"
    );
    assert!(
        release_lua.contains("local alias_snap_f = math.ceil"),
        "{release_lua}"
    );
    assert!(release_lua.contains("math.abs(1)"), "{release_lua}");
    assert!(release_lua.contains("alias_stable_f(2)"), "{release_lua}");
    assert!(release_lua.contains("alias_snap_f(3)"), "{release_lua}");
}

fn pure_fn(name: &str, param: &str, ty: TypeRef, body: Expr, start: u32, end: u32) -> Item {
    Item {
        kind: ItemKind::Value {
            name: name.into(),
            type_params: vec![],
            dicts: vec![],
            dict_constraints: vec![],
            ty: None,
            body: expr(
                ExprKind::Lambda {
                    params: vec![Param {
                        pat: Pat::Bind(param.into()),
                        stage: Stage::Pure,
                        ty: Some(ty),
                        binder_types: vec![],
                    }],
                    body: Box::new(body),
                },
                start,
                end,
            ),
        },
        span: span(start, end),
    }
}

#[test]
fn caller_sensitive_uses_direct_pcall_and_declines_inlining_while_pure_helper_inlines() {
    let int = || named("Prelude", "Int", vec![]);
    let str_ = || named("Prelude", "String", vec![]);
    let mut sensitive = foreign_item(
        "probe",
        "tostring",
        ForeignMode::Sync,
        arrow(int(), Stage::Runtime, str_()),
        1,
        vec![word(
            "caller",
            vec![AdapterArg::Word("sensitive".into())],
            2,
            18,
        )],
    );
    if let ItemKind::Foreign(f) = &mut sensitive.kind {
        f.catch = Some(expr(
            ExprKind::Lambda {
                params: vec![Param {
                    pat: Pat::Bind("e".into()),
                    stage: Stage::Pure,
                    ty: Some(str_()),
                    binder_types: vec![],
                }],
                body: Box::new(expr(ExprKind::Local("e".into()), 20, 21)),
            },
            19,
            22,
        ));
    }
    let pure_helper = pure_fn(
        "bump",
        "n",
        int(),
        expr(
            ExprKind::Binary(
                BinOp::Arith(flick_ir::Arith::Add, flick_ir::Num::Int),
                Box::new(expr(ExprKind::Local("n".into()), 30, 31)),
                Box::new(expr(ExprKind::Lit(Lit::Int(1)), 32, 33)),
            ),
            30,
            33,
        ),
        29,
        34,
    );
    let wrapper = pure_fn(
        "sec_wrap",
        "x",
        int(),
        app_call(
            "probe",
            app_call("bump", expr(ExprKind::Local("x".into()), 40, 41), 40, 45),
            40,
            46,
        ),
        38,
        47,
    );
    let main = function(
        "main",
        app_call("sec_wrap", expr(ExprKind::Lit(Lit::Int(7)), 50, 51), 50, 60),
    );
    let m = module("App", vec![sensitive, pure_helper, wrapper, main]);
    let program = Program::new("test", vec![m], lang_items(), &|_| "App.fl".into());

    let release_lua = generate_app_lua(&program, "wow-retail", Profile::Release);
    assert!(
        release_lua.contains("K.pack(pcall(tostring,"),
        "{release_lua}"
    );
    assert!(release_lua.contains("K.rt_fail_host("), "{release_lua}");
    assert!(!release_lua.contains("K.rt_pcall_catch"), "{release_lua}");
    assert!(!release_lua.contains("M.bump ="), "{release_lua}");
    assert!(release_lua.contains("M.sec_wrap ="), "{release_lua}");
    assert!(release_lua.contains("M.sec_wrap(7)"), "{release_lua}");
}

#[test]
fn caller_intrinsic_emits_direct_and_refuses_first_class_use_or_wrappers() {
    let unit = || named("Prelude", "Unit", vec![]);
    let bool_ = || named("Prelude", "Bool", vec![]);
    let intrinsic = foreign_item(
        "is_sec",
        "canaccesssecrets",
        ForeignMode::Sync,
        arrow(unit(), Stage::Runtime, bool_()),
        0,
        vec![word(
            "caller",
            vec![AdapterArg::Word("intrinsic".into())],
            5,
            21,
        )],
    );
    // Valid saturated call emits directly with NO `M.is_sec` wrapper.
    let ok_main = function(
        "main",
        app_call("is_sec", expr(ExprKind::Lit(Lit::Unit), 30, 32), 30, 40),
    );
    let ok_prog = Program::new(
        "test",
        vec![module("App", vec![intrinsic.clone(), ok_main])],
        lang_items(),
        &|_| "App.fl".into(),
    );
    let lua = generate_app_lua(&ok_prog, "wow-retail", Profile::Release);
    assert!(!lua.contains("M.is_sec ="), "{lua}");
    assert!(lua.contains("canaccesssecrets()"), "{lua}");

    // First-class unapplied use must be refused at its exact span.
    let bad_main = function(
        "main",
        expr(
            ExprKind::Global {
                module: "App".into(),
                name: "is_sec".into(),
                type_args: vec![],
            },
            50,
            56,
        ),
    );
    let bad_prog = Program::new(
        "test",
        vec![module("App", vec![intrinsic, bad_main])],
        lang_items(),
        &|_| "App.fl".into(),
    );
    let bad_req = build_request("wow-retail", &["lua", "lua51"], &bad_prog, own_app());
    let errs = Lua
        .check_target(&bad_req, &mut NoInputs)
        .expect_err("first-class intrinsic must fail");
    assert!(
        errs.iter().any(|d| d.message.contains("caller intrinsic")
            && d.message.contains("first-class")
            && d.span == Some(wire_span(50, 56))),
        "{errs:#?}"
    );
}

#[test]
fn fail_closed_on_restricted_snippet_stale_combat_unknown_required_and_stale_provenance() {
    let unit = || named("Prelude", "Unit", vec![]);
    let ty = arrow(unit(), Stage::Runtime, unit());
    let bad_foreign = foreign_item(
        "bad_wow",
        "C_RestrictedActions.InCombatLockdown",
        ForeignMode::Sync,
        ty,
        0,
        vec![
            word(
                "caller",
                vec![AdapterArg::Word("restricted_snippet".into())],
                10,
                35,
            ),
            word(
                "combat",
                vec![AdapterArg::Word("static_capability".into())],
                40,
                64,
            ),
            word(
                "requires",
                vec![AdapterArg::String("future_unknown_guard".into())],
                70,
                100,
            ),
            word(
                "provenance",
                vec![AdapterArg::String("wow-retail@11.0.0".into())],
                110,
                140,
            ),
        ],
    );
    let main = function(
        "main",
        app_call(
            "bad_wow",
            expr(ExprKind::Lit(Lit::Unit), 150, 152),
            150,
            160,
        ),
    );
    let prog = Program::new(
        "test",
        vec![module("App", vec![bad_foreign, main])],
        lang_items(),
        &|_| "App.fl".into(),
    );
    let req = build_request("wow-retail", &["lua", "lua51"], &prog, own_app());
    let errs = Lua
        .check_target(&req, &mut NoInputs)
        .expect_err("all 4 negative metadata cases must fail");
    for (needle, at) in [
        ("restricted secure snippet", (10, 35)),
        ("static combat capability", (40, 64)),
        (
            "unknown required foreign metadata `future_unknown_guard`",
            (70, 100),
        ),
        ("stale or mismatched profile/version provenance", (110, 140)),
    ] {
        assert!(
            errs.iter()
                .any(|d| d.message.contains(needle) && d.span == Some(wire_span(at.0, at.1))),
            "missing `{needle}` at {at:?} in {errs:#?}"
        );
    }
}

fn secret_hp_decl() -> TypeDecl {
    TypeDecl {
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
    }
}

#[test]
fn secret_values_flow_untouched_to_approved_sinks() {
    let secret_ty = || named("App", "SecretHp", vec![]);
    let unit = || named("Prelude", "Unit", vec![]);

    let read_sec = foreign_item(
        "read_hp",
        "tostring",
        ForeignMode::Sync,
        arrow(unit(), Stage::Runtime, secret_ty()),
        0,
        vec![word("secret_result", vec![], 1, 14)],
    );
    let approved_sink = foreign_item(
        "set_bar",
        "print",
        ForeignMode::Sync,
        arrow(secret_ty(), Stage::Runtime, unit()),
        1,
        vec![word("secret_sink", vec![], 15, 26)],
    );

    let ok_main = function(
        "main",
        app_call(
            "set_bar",
            app_call("read_hp", expr(ExprKind::Lit(Lit::Unit), 30, 32), 30, 38),
            30,
            45,
        ),
    );
    let mut ok_m = module("App", vec![read_sec, approved_sink, ok_main]);
    ok_m.types.push(secret_hp_decl());
    let ok_prog = Program::new("test", vec![ok_m], lang_items(), &|_| "App.fl".into());
    let ok_lua = generate_app_lua(&ok_prog, "wow-retail", Profile::Release);
    assert!(ok_lua.contains("print((tostring()))"), "{ok_lua}");
    assert!(!ok_lua.contains("K.equals"), "{ok_lua}");
    assert!(!ok_lua.contains("K.hash"), "{ok_lua}");
}

#[test]
fn secret_values_reject_illegal_observations_at_exact_spans() {
    let secret_ty = || named("App", "SecretHp", vec![]);
    let unit = || named("Prelude", "Unit", vec![]);
    let bool_ = || named("Prelude", "Bool", vec![]);

    let read_sec = foreign_item(
        "read_hp",
        "tostring",
        ForeignMode::Sync,
        arrow(unit(), Stage::Runtime, secret_ty()),
        0,
        vec![word("secret_result", vec![], 1, 14)],
    );
    let unapproved_sink = foreign_item(
        "save_var",
        "print",
        ForeignMode::Sync,
        arrow(secret_ty(), Stage::Runtime, unit()),
        1,
        vec![],
    );

    let mut s1 = app_call("read_hp", expr(ExprKind::Lit(Lit::Unit), 60, 62), 60, 68);
    s1.ty = Some(secret_ty());
    let mut s2 = app_call("read_hp", expr(ExprKind::Lit(Lit::Unit), 70, 72), 70, 78);
    s2.ty = Some(secret_ty());
    let eq_expr = Expr::with_ty(
        ExprKind::Binary(BinOp::Eq, Box::new(s1.clone()), Box::new(s2)),
        span(80, 92),
        Some(bool_()),
    );
    let bad_sink_call = app_call("save_var", s1, 100, 115);
    let bad_inst = Item {
        kind: ItemKind::Instance {
            info: Box::new(InstanceInfo {
                module: "App".into(),
                name: "Show_SecretHp".into(),
                class: ("Prelude".into(), "Show".into()),
                span: (120, 145),
                context: vec![],
                supers: vec![],
                defaults: vec![],
                derived: None,
                generic: None,
                enumerates: None,
            }),
            methods: vec![],
        },
        span: span(120, 145),
    };
    let show_call = expr(
        ExprKind::Method {
            dict: flick_ir::Dict::Instance {
                module: "App".into(),
                name: "Show_SecretHp".into(),
                args: vec![],
            },
            name: "show".into(),
            type_args: vec![],
        },
        130,
        142,
    );
    let bad_main = function(
        "main",
        expr(
            ExprKind::Block(
                vec![
                    Stmt::Expr(eq_expr),
                    Stmt::Expr(bad_sink_call),
                    Stmt::Expr(show_call),
                ],
                Box::new(expr(ExprKind::Lit(Lit::Unit), 146, 148)),
            ),
            60,
            148,
        ),
    );
    let mut bad_m = module("App", vec![read_sec, unapproved_sink, bad_inst, bad_main]);
    bad_m.types.push(secret_hp_decl());
    let bad_prog = Program::new("test", vec![bad_m], lang_items(), &|_| "App.fl".into());
    let bad_req = build_request("wow-retail", &["lua", "lua51"], &bad_prog, own_app());
    let errs = Lua
        .check_target(&bad_req, &mut NoInputs)
        .expect_err("illegal secret observations must fail");
    assert!(
        errs.iter().any(|d| d
            .message
            .contains("illegal comparison (`==`) on secret value")
            && d.span == Some(wire_span(80, 92))),
        "{errs:#?}"
    );
    assert!(
        errs.iter()
            .any(|d| d.message.contains("unapproved foreign binding `save_var`")),
        "{errs:#?}"
    );
    assert!(
        errs.iter()
            .any(|d| d.message.contains("cannot implement or derive `Show`")
                && d.span == Some(wire_span(120, 145))),
        "{errs:#?}"
    );
}
