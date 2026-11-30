use std::collections::BTreeMap;

use flick_backend::session::{
    BackendSession, PhraseKind, PhraseRequest, PriorPhrase, SessionCapability, SessionConfig,
};
use flick_backend::{Backend, BackendPin, Environment, OptionValue, Profile};
use flick_ir::{
    Adapter, Binding, Expr, ExprKind, FileId, Foreign, ForeignMode, IrType, Item, ItemKind, Lit,
    Module, Param, Pat, Program, Span, Stage, TypeRef,
};

use crate::Lua;

fn pin() -> BackendPin {
    BackendPin {
        identity: Lua.describe().identity,
        sha256: "a".repeat(64),
    }
}

fn opt(key: &str, value: &str) -> OptionValue {
    OptionValue {
        key: key.to_owned(),
        value: value.to_owned(),
    }
}

fn span(start: u32, end: u32) -> Span {
    Span::new(FileId::new(0), start, end)
}

fn phrase_program(module: Module) -> Vec<u8> {
    Program::new("test", vec![module], vec![], &|_| "<repl:1>".to_owned()).to_cbor()
}

fn empty_module(name: &str, items: Vec<Item>) -> Module {
    Module {
        name: name.to_owned(),
        package: None,
        items,
        exports: flick_ir::Exports::default(),
        initialization: flick_ir::Initialization::default(),
        preambles: Vec::new(),
        records: BTreeMap::new(),
        labels: BTreeMap::new(),
        types: Vec::new(),
    }
}

#[test]
fn capability_is_live_and_open_selects_dialect_interpreter() {
    assert_eq!(Lua.session_capability(), SessionCapability::Live);

    let base_config = |tags: Vec<String>, options: Vec<OptionValue>| SessionConfig {
        backend: pin(),
        environment: Environment {
            backend: "lua".to_owned(),
            platform: "repl".to_owned(),
        },
        tags,
        profile: Profile::Debug,
        options,
        toolchains: Vec::new(),
        runtime_dependencies: Vec::new(),
        protocol_version: 1,
    };

    let plan_51 = Lua
        .session_open(&base_config(vec![], vec![]))
        .expect("open lua51");
    assert_eq!(plan_51.command, "lua");
    assert_eq!(plan_51.args, vec!["_flick/repl-runner.lua"]);
    assert!(
        plan_51
            .bootstrap
            .iter()
            .any(|a| a.path == "_flick/lua-kernel/core.lua")
    );
    assert!(
        plan_51
            .bootstrap
            .iter()
            .any(|a| a.path == "_flick/repl-cbor.lua")
    );
    assert!(
        plan_51
            .bootstrap
            .iter()
            .any(|a| a.path == "_flick/repl-runner.lua")
    );

    let plan_jit = Lua
        .session_open(&base_config(vec![], vec![opt("dialect", "luajit")]))
        .expect("open luajit");
    assert_eq!(plan_jit.command, "luajit");

    let plan_override = Lua
        .session_open(&base_config(
            vec![],
            vec![
                opt("session.lua", "/custom/lua5.1"),
                opt("session.runner_protocol_version", "99"),
            ],
        ))
        .expect("open override");
    assert_eq!(plan_override.command, "/custom/lua5.1");
    assert_eq!(
        plan_override.args,
        vec!["_flick/repl-runner.lua", "--protocol-version", "99"]
    );

    let bad = Lua
        .session_open(&base_config(vec![], vec![opt("dialect", "lua54")]))
        .expect_err("unknown dialect refused");
    assert_eq!(bad[0].code, "P012");
    assert!(bad[0].message.contains("lua54"));
}

#[test]
fn emit_phrase_rewrites_pure_expression_with_sourcemap_deterministically() {
    let module = empty_module(
        "Repl.P1",
        vec![Item {
            kind: ItemKind::Value {
                name: "it".to_owned(),
                type_params: Vec::new(),
                dicts: Vec::new(),
                dict_constraints: Vec::new(),
                ty: None,
                body: Expr::new(ExprKind::Lit(Lit::Int(42)), span(35, 37)),
            },
            span: span(35, 37),
        }],
    );
    let req = PhraseRequest {
        backend: pin(),
        phrase_id: 1,
        module: "Repl.P1".to_owned(),
        kind: PhraseKind::Expression,
        entry: Some("it".to_owned()),
        is_task: false,
        show_entry: None,
        exports: vec!["it".to_owned()],
        program: phrase_program(module),
        prior_phrases: Vec::new(),
        options: vec![
            opt("session.chunk_seq", "1"),
            opt("session.source_name", "<repl:1>"),
            opt(
                "session.source_text",
                "module Repl.P1 exposing (..)\nlet it =\n  42\n",
            ),
            opt("session.source_header_lines", "2"),
        ],
    };

    let first = Lua.session_emit_phrase(&req).expect("emit expr");
    let second = Lua.session_emit_phrase(&req).expect("emit expr again");
    assert_eq!(first, second, "session_emit_phrase must be deterministic");
    assert_eq!(first.entry_artifact, "Repl/P1_c1.lua");
    assert_eq!(first.entry_symbol.as_deref(), Some("__repl_eval_it"));

    let chunk = first
        .artifacts
        .iter()
        .find(|a| a.path == "Repl/P1_c1.lua")
        .expect("chunk artifact");
    let code = String::from_utf8_lossy(&chunk.bytes);
    assert!(code.contains("M.__repl_eval = function"), "{code}");
    assert!(code.contains("M.__repl_eval_it = function()"), "{code}");

    let map = first
        .artifacts
        .iter()
        .find(|a| a.path == "Repl/P1_c1.lua.map")
        .expect("sourcemap artifact");
    let map_text = String::from_utf8_lossy(&map.bytes);
    assert!(map_text.contains("\"<repl:1>\""), "{map_text}");
}

#[test]
fn emit_phrase_rewrites_let_bang_single_and_destructuring() {
    let module = empty_module(
        "Repl.P2",
        vec![
            Item {
                kind: ItemKind::Value {
                    name: "__repl_let_bang_rhs".to_owned(),
                    type_params: Vec::new(),
                    dicts: Vec::new(),
                    dict_constraints: Vec::new(),
                    ty: None,
                    body: Expr::new(
                        ExprKind::Tuple(vec![
                            Expr::new(ExprKind::Lit(Lit::Int(1)), span(0, 1)),
                            Expr::new(ExprKind::Lit(Lit::Int(2)), span(3, 4)),
                        ]),
                        span(0, 5),
                    ),
                },
                span: span(0, 5),
            },
            Item {
                kind: ItemKind::Value {
                    name: "__repl_let_bang_val".to_owned(),
                    type_params: Vec::new(),
                    dicts: Vec::new(),
                    dict_constraints: Vec::new(),
                    ty: None,
                    body: Expr::new(
                        ExprKind::Global {
                            module: "Repl.P2".to_owned(),
                            name: "__repl_let_bang_rhs".to_owned(),
                            type_args: Vec::new(),
                        },
                        span(0, 5),
                    ),
                },
                span: span(0, 5),
            },
            Item {
                kind: ItemKind::Destructure {
                    pattern: Pat::Tuple(vec![Pat::Bind("a".to_owned()), Pat::Bind("b".to_owned())]),
                    binder_types: Vec::new(),
                    body: Expr::new(
                        ExprKind::Global {
                            module: "Repl.P2".to_owned(),
                            name: "__repl_let_bang_val".to_owned(),
                            type_args: Vec::new(),
                        },
                        span(0, 5),
                    ),
                },
                span: span(0, 5),
            },
        ],
    );
    let req = PhraseRequest {
        backend: pin(),
        phrase_id: 2,
        module: "Repl.P2".to_owned(),
        kind: PhraseKind::LetBang,
        entry: Some("__repl_let_bang_rhs".to_owned()),
        is_task: false,
        show_entry: None,
        exports: vec!["a".to_owned(), "b".to_owned()],
        program: phrase_program(module),
        prior_phrases: vec![PriorPhrase {
            id: 1,
            module: "Repl.P1".to_owned(),
            exports: vec![],
            artifact_path: Some("Repl/P1_c1.lua".to_owned()),
            interface: Vec::new(),
        }],
        options: vec![
            opt("session.chunk_seq", "2"),
            opt("session.let_bang_binders", "a,b"),
        ],
    };

    let out = Lua.session_emit_phrase(&req).expect("emit let!");
    assert_eq!(out.entry_symbol.as_deref(), Some("__repl_eval_let_bang"));
    let chunk = out
        .artifacts
        .iter()
        .find(|a| a.path == "Repl/P2_c2.lua")
        .expect("chunk");
    let code = String::from_utf8_lossy(&chunk.bytes);
    assert!(code.contains("M.__repl_eval_let_bang = function"), "{code}");
    assert!(
        code.contains("M.__repl_let_bang_commit = function(__v)"),
        "{code}"
    );
    assert!(code.contains("M.a = __r[1]"), "{code}");
    assert!(code.contains("M.b = __r[2]"), "{code}");
}

#[test]
fn emit_phrase_rejects_wow_and_love_host_globals_naming_missing_environment() {
    let string_ty = TypeRef::new(IrType::Named {
        module: "Prelude".to_owned(),
        name: "String".to_owned(),
        args: Vec::new(),
    });
    let fn_ty = TypeRef::new(IrType::Fun {
        param: string_ty.clone(),
        stage: Stage::Pure,
        result: string_ty,
    });
    for (global_name, expected_env) in [
        ("C_Spell.GetSpellDescription", "lua/wow-retail"),
        ("love.timer.getFPS", "lua/love"),
    ] {
        let module = empty_module(
            "Repl.P1",
            vec![
                Item {
                    kind: ItemKind::Foreign(Foreign {
                        name: "host_call".to_owned(),
                        source_name: Some("host_call".to_owned()),
                        mode: ForeignMode::Pure,
                        binding: Binding::Global {
                            name: global_name.to_owned(),
                        },
                        stages: vec![false],
                        dicts: 0,
                        arity: 1,
                        adapter: Adapter::default(),
                        catch: None,
                        type_params: Vec::new(),
                        ty: Some(fn_ty.clone()),
                    }),
                    span: span(0, 10),
                },
                Item {
                    kind: ItemKind::Value {
                        name: "f".to_owned(),
                        type_params: Vec::new(),
                        dicts: Vec::new(),
                        dict_constraints: Vec::new(),
                        ty: None,
                        body: Expr::new(
                            ExprKind::Lambda {
                                params: vec![Param {
                                    pat: Pat::Bind("x".to_owned()),
                                    ty: None,
                                    stage: Stage::Pure,
                                    binder_types: Vec::new(),
                                }],
                                body: Box::new(Expr::new(
                                    ExprKind::Global {
                                        module: "Repl.P1".to_owned(),
                                        name: "host_call".to_owned(),
                                        type_args: Vec::new(),
                                    },
                                    span(12, 21),
                                )),
                            },
                            span(12, 21),
                        ),
                    },
                    span: span(12, 21),
                },
            ],
        );
        let req = PhraseRequest {
            backend: pin(),
            phrase_id: 1,
            module: "Repl.P1".to_owned(),
            kind: PhraseKind::Declaration,
            entry: None,
            is_task: false,
            show_entry: None,
            exports: vec!["host_call".to_owned(), "f".to_owned()],
            program: phrase_program(module),
            prior_phrases: Vec::new(),
            options: vec![opt("session.chunk_seq", "1")],
        };

        let diags = Lua
            .session_emit_phrase(&req)
            .expect_err("host-only global must be refused");
        assert_eq!(diags[0].code, "P012");
        assert!(
            diags[0].message.contains(expected_env),
            "expected `{expected_env}` in refusal message, got: {}",
            diags[0].message
        );
    }
}
