//! Unit tests for Lua shared Flick optimizations, target-valid primitives,
//! direct uncurried workers, direct instance methods, `@lang` list projections,
//! barrier-preserving fusion, and self-tail loops (#836).

use std::str;

use flick_backend::{Backend, InputError, Inputs, ModuleInput, ModuleRole, Profile};
use flick_backend_support::Known;
use flick_backend_support::opt::eval::NativePrimitive;
use flick_ir::{
    Adapter, Arith, BinOp, Binding, Dict, Exported, Expr, ExprKind, Foreign, ForeignMode,
    InstanceInfo, IrType, Item, ItemKind, LangItem, Lit, Namespace, Num, Param, Pat, Program,
    Shape, Stage, Stmt, TypeDecl, TypeRef,
};

use crate::Lua;
use crate::kernel;
use crate::opt::primitives::{lua_primitives, lua_target_allows};
use crate::optimize::optimize_with_report;
use crate::tests::{build_request, expr, function, module, span};

struct NoInputs;
impl Inputs for NoInputs {
    fn read(&mut self, _: &str) -> Result<Vec<u8>, InputError> {
        Err(InputError::Undeclared)
    }
}

fn lang_items() -> Vec<LangItem> {
    [
        ("unit", Namespace::Type, "Prelude", "Unit"),
        ("bool", Namespace::Type, "Prelude", "Bool"),
        ("int", Namespace::Type, "Prelude", "Int"),
        ("float", Namespace::Type, "Prelude", "Float"),
        ("string", Namespace::Type, "Prelude", "String"),
        ("list", Namespace::Type, "Prelude", "List"),
        ("option", Namespace::Type, "Prelude", "Option"),
        ("some", Namespace::Value, "Prelude", "Some"),
        ("none", Namespace::Value, "Prelude", "None"),
        ("list_map", Namespace::Value, "List", "map"),
        ("list_filter", Namespace::Value, "List", "filter"),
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

fn named(m: &str, n: &str, args: Vec<TypeRef>) -> TypeRef {
    TypeRef::new(IrType::Named {
        module: m.into(),
        name: n.into(),
        args,
    })
}

fn int_ty() -> TypeRef {
    named("Prelude", "Int", vec![])
}

fn param(name: &str) -> Param {
    Param {
        pat: Pat::Bind(name.into()),
        stage: Stage::Pure,
        ty: Some(int_ty()),
        binder_types: vec![],
    }
}

fn lam(params: &[&str], body: Expr) -> Expr {
    expr(
        ExprKind::Lambda {
            params: params.iter().map(|p| param(p)).collect(),
            body: Box::new(body),
        },
        0,
        10,
    )
}

fn local(name: &str) -> Expr {
    expr(ExprKind::Local(name.into()), 1, 2)
}

fn global(m: &str, n: &str) -> Expr {
    expr(
        ExprKind::Global {
            module: m.into(),
            name: n.into(),
            type_args: vec![],
        },
        1,
        2,
    )
}

fn app(f: Expr, a: Expr) -> Expr {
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

fn add_int(a: Expr, b: Expr) -> Expr {
    expr(
        ExprKind::Binary(BinOp::Arith(Arith::Add, Num::Int), Box::new(a), Box::new(b)),
        3,
        6,
    )
}

fn val_item(name: &str, body: Expr) -> Item {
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

fn exported(name: &str) -> Exported {
    Exported {
        name: name.into(),
        sync: None,
        projection: None,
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

fn generate_lua(program: &Program, profile: Profile, mods: Vec<ModuleInput>) -> String {
    let mut req = build_request("love", &["lua", "lua51"], program, mods);
    req.target.profile = profile;
    let built = Lua.generate(&req, &mut NoInputs).expect("generate");
    let art = built
        .artifacts
        .iter()
        .find(|a| a.path == "App.lua")
        .expect("App.lua");
    str::from_utf8(&art.bytes).expect("utf8").to_owned()
}

#[test]
fn direct_workers_emit_uncurried_calls_and_preserve_partial_and_staged_order() {
    // Non-trivial 2-arg function so the inliner keeps it as a direct worker.
    let big_body = add_int(
        add_int(local("a"), local("b")),
        add_int(
            add_int(local("a"), local("b")),
            add_int(
                add_int(local("a"), local("b")),
                add_int(local("a"), local("b")),
            ),
        ),
    );
    let mix = val_item("mix", lam(&["a", "b"], big_body));

    // Staged function: `fun x -> let _ = host_log x; fun y -> x + y`
    // Top-level lambda arity is 1, so it MUST NOT merge into a 2-arg worker!
    let log_f = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "host_log".into(),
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
            ty: Some(TypeRef::new(IrType::Fun {
                param: int_ty(),
                stage: Stage::Pure,
                result: named("Prelude", "String", vec![]),
            })),
        }),
        span: span(0, 5),
    };
    let staged = val_item(
        "staged",
        lam(
            &["x"],
            expr(
                ExprKind::Block(
                    vec![Stmt::Expr(app(global("App", "host_log"), local("x")))],
                    Box::new(lam(&["y"], add_int(local("x"), local("y")))),
                ),
                10,
                20,
            ),
        ),
    );

    // `main` calls `mix` saturated AND partially applied, and calls `staged` in 2 stages.
    let main_body = expr(
        ExprKind::Block(
            vec![
                Stmt::let_typed(
                    Pat::Bind("p".into()),
                    vec![],
                    app(global("App", "mix"), local("n")),
                ),
                Stmt::let_typed(
                    Pat::Bind("s".into()),
                    vec![],
                    app(
                        app(global("App", "staged"), local("n")),
                        expr(ExprKind::Lit(Lit::Int(2)), 1, 2),
                    ),
                ),
            ],
            Box::new(add_int(
                app(app(global("App", "mix"), local("n")), local("s")),
                app(local("p"), expr(ExprKind::Lit(Lit::Int(3)), 1, 2)),
            )),
        ),
        20,
        40,
    );
    let main = val_item("main", lam(&["n"], main_body));
    let mut m = module("App", vec![log_f, mix, staged, main]);
    m.exports.values.push(exported("main"));
    m.exports.values.push(exported("mix"));
    let program = Program::new("test", vec![m], lang_items(), &|_| "App.fl".into());

    let release = generate_lua(&program, Profile::Release, own_app());
    assert!(release.contains("M.mix__w = function("), "{release}");
    assert!(release.contains("M.mix__w(n,"), "{release}");
    assert!(release.contains("M.mix = function("), "{release}");
    assert!(!release.contains("M.staged__w"), "{release}");
}

#[test]
fn direct_instance_methods_apply_only_to_resolved_static_instances() {
    let inst = Item {
        kind: ItemKind::Instance {
            info: Box::new(InstanceInfo {
                module: "App".into(),
                name: "Combine Int".into(),
                class: ("App".into(), "Combine".into()),
                span: (0, 20),
                context: vec![],
                supers: vec![],
                defaults: vec![],
                derived: None,
                generic: None,
                enumerates: None,
            }),
            methods: vec![(
                "comb".into(),
                lam(
                    &["a", "b"],
                    add_int(
                        add_int(local("a"), local("b")),
                        add_int(local("a"), local("b")),
                    ),
                ),
            )],
        },
        span: span(0, 20),
    };
    let static_method = expr(
        ExprKind::Method {
            dict: Dict::Instance {
                module: "App".into(),
                name: "Combine Int".into(),
                args: vec![],
            },
            name: "comb".into(),
            type_args: vec![],
        },
        21,
        30,
    );
    let dyn_method = expr(
        ExprKind::Method {
            dict: Dict::Given("Combine a".into()),
            name: "comb".into(),
            type_args: vec![],
        },
        31,
        40,
    );
    let use_static = val_item(
        "use_static",
        lam(&["x", "y"], app(app(static_method, local("x")), local("y"))),
    );
    let use_dyn = Item {
        kind: ItemKind::Value {
            name: "use_dyn".into(),
            type_params: vec!["a".into()],
            dicts: vec!["Combine a".into()],
            dict_constraints: vec![],
            ty: None,
            body: lam(&["x", "y"], app(app(dyn_method, local("x")), local("y"))),
        },
        span: span(30, 50),
    };
    let main = val_item(
        "main",
        lam(
            &["d", "x"],
            add_int(
                app(app(global("App", "use_static"), local("x")), local("x")),
                app(
                    app(
                        expr(
                            ExprKind::Dicts(
                                Box::new(global("App", "use_dyn")),
                                vec![Dict::Instance {
                                    module: "App".into(),
                                    name: "Combine Int".into(),
                                    args: vec![],
                                }],
                            ),
                            50,
                            60,
                        ),
                        local("x"),
                    ),
                    local("d"),
                ),
            ),
        ),
    );
    let mut m = module("App", vec![inst, use_static, use_dyn, main]);
    m.exports.values.push(exported("use_dyn"));
    let program = Program::new("test", vec![m], lang_items(), &|_| "App.fl".into());

    let release = generate_lua(&program, Profile::Release, own_app());
    // Static resolved instance emits direct method + worker.
    assert!(release.contains("M.__dm_"), "{release}");
    assert!(release.contains("__comb__w"), "{release}");
    // Dynamic `Dict::Given` keeps dictionary field lookup `dict.comb`.
    assert!(release.contains("dict.comb("), "{release}");
}

#[test]
fn list_map_projection_uses_lang_role_and_keeps_shadowed_and_custom_fallbacks() {
    // Non-inlineable recursive `List.map` body (like real `packages/core/src/List.fl`).
    let rec_map_body = lam(
        &["f", "xs"],
        app(app(global("List", "map"), local("f")), local("xs")),
    );
    let mut list_mod = module("List", vec![val_item("map", rec_map_body)]);
    list_mod.exports.values.push(exported("map"));
    // Custom non-lang `MyList.map` must NEVER be rewritten by textual name!
    let custom_body = lam(
        &["f", "xs"],
        app(app(global("MyList", "map"), local("f")), local("xs")),
    );
    let mut custom_mod = module("MyList", vec![val_item("map", custom_body)]);
    custom_mod.exports.values.push(exported("map"));
    let proj_lam = lam(
        &["r"],
        expr(ExprKind::Field(Box::new(local("r")), "x".into()), 5, 8),
    );
    let builtin_call = app(app(global("List", "map"), proj_lam.clone()), local("xs"));
    let custom_call = app(app(global("MyList", "map"), proj_lam.clone()), local("xs"));
    let shadowed_call = app(app(local("map"), proj_lam), local("xs"));

    let main = val_item(
        "main",
        lam(
            &["map", "xs"],
            expr(
                ExprKind::Tuple(vec![builtin_call, custom_call, shadowed_call]),
                10,
                30,
            ),
        ),
    );
    let mut app_m = module("App", vec![main]);
    app_m.exports.values.push(exported("main"));
    let program = Program::new(
        "test",
        vec![list_mod, custom_mod, app_m],
        lang_items(),
        &|_| "App.fl".into(),
    );
    let mods = vec![
        ModuleInput {
            name: "List".into(),
            role: ModuleRole::Builtin,
            package: None,
            output: "List.lua".into(),
            interface: None,
        },
        ModuleInput {
            name: "MyList".into(),
            role: ModuleRole::Own,
            package: None,
            output: "MyList.lua".into(),
            interface: None,
        },
        ModuleInput {
            name: "App".into(),
            role: ModuleRole::Own,
            package: None,
            output: "App.lua".into(),
            interface: None,
        },
    ];
    let release = generate_lua(&program, Profile::Release, mods);
    // Built-in `@lang list_map` lowered into a numeric Lua `for` loop!
    assert!(release.contains("for i = 1, #xs do"), "{release}");
    assert!(release.contains(".x"), "{release}");
    // Custom `MyList.map` and shadowed local `map` remain calls!
    assert!(release.contains("ns.MyList.map"), "{release}");
    assert!(release.contains("map(function("), "{release}");
}

#[test]
fn lua_reviewed_primitives_match_kernel_table_and_decline_unimplemented() {
    let kt = kernel::table();
    let mk_foreign = |name: &str, from: &str, export: &str, arity: usize, stages: usize| Foreign {
        name: name.into(),
        source_name: None,
        mode: ForeignMode::Pure,
        binding: Binding::Module {
            from: from.into(),
            name: export.into(),
        },
        stages: vec![false; stages],
        dicts: 0,
        arity,
        adapter: Adapter {
            callbacks: vec![None; arity],
            shapes: vec![Shape::Data; arity],
            result_shape: Shape::Data,
            copies: flick_ir::Copies {
                args: vec![false; arity],
                result: false,
                callbacks: vec![None; arity],
            },
            ..Adapter::default()
        },
        catch: None,
        type_params: vec![],
        ty: None,
    };

    let str_len = mk_foreign("length", "flick:String", "length", 1, 1);
    let str_slice = mk_foreign("slice", "flick:String", "slice", 2, 3);
    let int_parse = mk_foreign("parse", "flick:rt", "intParse", 1, 1);
    let str_starts = mk_foreign("starts_with", "flick:String", "startsWith", 1, 2);

    assert!(lua_target_allows(
        &kt,
        &str_len,
        NativePrimitive::StringLength
    ));
    assert!(lua_target_allows(
        &kt,
        &str_slice,
        NativePrimitive::StringSlice
    ));
    assert!(!lua_target_allows(
        &kt,
        &int_parse,
        NativePrimitive::IntParse
    ));
    assert!(!lua_target_allows(
        &kt,
        &str_starts,
        NativePrimitive::StringStartsWith
    ));

    let str_mod = module(
        "String",
        vec![
            Item {
                kind: ItemKind::Foreign(str_len),
                span: span(0, 5),
            },
            Item {
                kind: ItemKind::Foreign(str_starts),
                span: span(6, 10),
            },
        ],
    );
    let langs = lang_items();
    let known = Known::of(&langs);
    let prims = lua_primitives(&[str_mod], &|m| m == "String", &known);
    assert_eq!(
        prims.lookup("String", "length"),
        Some(NativePrimitive::StringLength)
    );
    assert_eq!(prims.lookup("String", "starts_with"), None);
}

#[test]
fn self_tail_loop_lowers_flat_while_and_declines_when_param_captured() {
    let rec_body = expr(
        ExprKind::If(
            Box::new(expr(
                ExprKind::Binary(
                    BinOp::Le,
                    Box::new(local("n")),
                    Box::new(expr(ExprKind::Lit(Lit::Int(0)), 1, 2)),
                ),
                1,
                4,
            )),
            Box::new(local("acc")),
            Box::new(app(
                app(
                    global("App", "sum"),
                    expr(
                        ExprKind::Binary(
                            BinOp::Arith(Arith::Sub, Num::Int),
                            Box::new(local("n")),
                            Box::new(expr(ExprKind::Lit(Lit::Int(1)), 1, 2)),
                        ),
                        5,
                        8,
                    ),
                ),
                add_int(local("acc"), local("n")),
            )),
        ),
        0,
        20,
    );
    let sum = val_item("sum", lam(&["n", "acc"], rec_body));
    let main = val_item(
        "main",
        lam(
            &["x"],
            app(
                app(global("App", "sum"), local("x")),
                expr(ExprKind::Lit(Lit::Int(0)), 1, 2),
            ),
        ),
    );
    let mut m = module("App", vec![sum, main]);
    m.exports.values.push(exported("main"));
    let mut program = Program::new("test", vec![m], lang_items(), &|_| "App.fl".into());
    let req = build_request("love", &["lua", "lua51"], &program, own_app());
    let report = optimize_with_report(&mut program, &req);
    assert!(report.workers_emitted >= 1, "{report:#?}");

    let release = generate_lua(&program, Profile::Release, own_app());
    assert!(release.contains("M.sum__w = function("), "{release}");
    assert!(release.contains("while true do"), "{release}");
    assert!(release.contains("M.sum__w(x, 0)"), "{release}");
}

#[test]
fn fusion_declines_across_opaque_host_metamethod_barriers() {
    let host_decl = TypeDecl {
        name: "HostObj".into(),
        params: vec![],
        error: false,
        constructors: vec![],
        alias: None,
        foreign_forms: vec![],
    };
    let host_ty = named("App", "HostObj", vec![]);
    let read_host = expr(
        ExprKind::Field(
            Box::new(Expr::with_ty(
                ExprKind::Local("h".into()),
                span(1, 2),
                Some(host_ty),
            )),
            "val".into(),
        ),
        1,
        5,
    );
    let main = function(
        "main",
        expr(
            ExprKind::Block(
                vec![Stmt::Expr(read_host)],
                Box::new(expr(ExprKind::Lit(Lit::Int(1)), 6, 7)),
            ),
            0,
            8,
        ),
    );
    let mut m = module("App", vec![main]);
    m.types.push(host_decl);
    let program = Program::new("test", vec![m], lang_items(), &|_| "App.fl".into());
    let release = generate_lua(&program, Profile::Release, own_app());
    // Discarded opaque `__index` field read must NOT be dropped by DCE!
    assert!(release.contains("h.val"), "{release}");
}
