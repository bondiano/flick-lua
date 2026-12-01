//! Tests for `flick.lua-ffi@0.1.0` descriptor publication, `F014` ABI mismatch
//! diagnostics, Lua adapter validation (`this`, `variadic`, `returns`), inline
//! validation (`F011`), and `@export "name"` wrapper generation.

use std::str;

use flick_backend::{
    Abi, Backend, ForeignBinding, HostExport as WireExport, InputError, Inputs, ModuleInput,
    ModuleRole, Span as WireSpan, Symbol,
};
use flick_ir::{
    Adapter, AdapterArg, BackendAdapter, Binding, ExprKind, Foreign, ForeignMode, InlineCode,
    IrType, Item, ItemKind, LangItem, Lit, Namespace, Param, Pat, Program, Stage, TypeRef,
};

use crate::Lua;
use crate::tests::{build_request, expr, function, module, request, span};
use crate::value_abi;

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
        ("float", "Float"),
        ("string", "String"),
        ("list", "List"),
        ("option", "Option"),
        ("result", "Result"),
        ("func_ref", "FuncRef"),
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

fn named(name: &str, args: Vec<TypeRef>) -> TypeRef {
    TypeRef::new(IrType::Named {
        module: "Prelude".into(),
        name: name.into(),
        args,
    })
}

fn arrow(param: TypeRef, result: TypeRef) -> TypeRef {
    TypeRef::new(IrType::Fun {
        param,
        stage: Stage::Pure,
        result,
    })
}

fn wire_span(start: u32, end: u32) -> WireSpan {
    WireSpan {
        file: 0,
        start,
        end,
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

#[test]
fn descriptor_publishes_versioned_lua_value_abi_and_adapters() {
    let desc = Lua.describe();
    let abi = desc.value_abi.expect("value ABI published");
    assert_eq!(abi.abi.name, value_abi::ABI_NAME);
    assert_eq!(abi.abi.version, value_abi::ABI_VERSION);
    assert!(!abi.admits_copied_data);
    assert!(abi.unsupported.iter().any(|u| u.key == "record"));
    assert!(abi.unsupported.iter().any(|u| u.key == "adt"));
    for required in [
        "unit", "bool", "int", "float", "string", "bytes", "option", "result", "tuple", "list",
        "func_ref", "function",
    ] {
        assert!(
            abi.entries.iter().any(|e| e.key == required),
            "missing value ABI entry `{required}`"
        );
    }
    let adapter_names: Vec<&str> = desc
        .foreign_adapters
        .iter()
        .map(|w| w.name.as_str())
        .collect();
    assert_eq!(
        adapter_names,
        [
            "this",
            "method",
            "variadic",
            "returns",
            "yields",
            "lookup",
            "metamethod",
            "reentrancy",
            "caller",
            "combat",
            "secret_result",
            "secret_sink",
            "secret_arg",
            "requires",
            "provenance",
        ]
    );
    let attr_names: Vec<&str> = desc
        .type_form_attributes
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(attr_names, ["lua"]);
}

#[test]
fn abi_mismatch_is_diagnosed_before_execution_with_f014() {
    let mut req = request(
        "love",
        &["lua", "lua51"],
        vec![function("main", expr(ExprKind::Lit(Lit::Unit), 0, 1))],
    );
    req.foreign.push(ForeignBinding {
        module: "App".into(),
        specifier: "mylib".into(),
        resolved: "mylib".into(),
        abi: Abi {
            name: "flick.lua-ffi".into(),
            version: "9.9.9".into(),
        },
        inputs: vec![],
    });
    let err = Lua
        .check_target(&req, &mut NoInputs)
        .expect_err("ABI mismatch must fail check_target");
    assert!(
        err.iter().any(|d| d.code == "F014"
            && d.message.contains("flick.lua-ffi@0.1.0")
            && d.message.contains("9.9.9")),
        "{err:#?}"
    );
    let gen_err = Lua
        .generate(&req, &mut NoInputs)
        .expect_err("ABI mismatch must fail generate");
    assert!(gen_err.iter().any(|d| d.code == "F014"), "{gen_err:#?}");
}

#[test]
fn this_method_bypasses_global_snapshot() {
    let handle = TypeRef::new(IrType::Named {
        module: "App".into(),
        name: "Handle".into(),
        args: vec![],
    });
    let good_method = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "get_width".into(),
            source_name: None,
            mode: ForeignMode::Pure,
            binding: Binding::Global {
                name: "getWidth".into(),
            },
            stages: vec![false],
            dicts: 0,
            arity: 1,
            adapter: Adapter {
                words: vec![BackendAdapter {
                    name: "this".into(),
                    args: vec![],
                    span: span(5, 9),
                }],
                ..Adapter::default()
            },
            catch: None,
            type_params: vec![],
            ty: Some(arrow(handle, named("Int", vec![]))),
        }),
        span: span(0, 10),
    };
    let use_good = function(
        "main",
        expr(
            ExprKind::Global {
                module: "App".into(),
                name: "get_width".into(),
                type_args: vec![],
            },
            15,
            24,
        ),
    );
    let m = module("App", vec![good_method, use_good]);
    let program = Program::new("test", vec![m], lang_items(), &|_| "App.fl".into());
    let own = vec![ModuleInput {
        name: "App".into(),
        role: ModuleRole::Own,
        package: None,
        output: "App.lua".into(),
        interface: None,
    }];
    let ok_req = build_request("love", &["lua", "lua51"], &program, own);
    Lua.check_target(&ok_req, &mut NoInputs)
        .expect("`this` method name must not be rejected as a missing global");
}

#[test]
fn lua_adapter_misuse_is_diagnosed_at_word_span() {
    let bad_adapters = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "bad".into(),
            source_name: None,
            mode: ForeignMode::Pure,
            binding: Binding::Global { name: "a.b".into() },
            stages: vec![false],
            dicts: 0,
            arity: 1,
            adapter: Adapter {
                result: flick_ir::ResultAdapter {
                    nullable: true,
                    unit: false,
                },
                words: vec![
                    BackendAdapter {
                        name: "this".into(),
                        args: vec![],
                        span: span(30, 34),
                    },
                    BackendAdapter {
                        name: "variadic".into(),
                        args: vec![],
                        span: span(35, 43),
                    },
                    BackendAdapter {
                        name: "returns".into(),
                        args: vec![AdapterArg::Word("nil_err".into())],
                        span: span(44, 59),
                    },
                ],
                ..Adapter::default()
            },
            catch: None,
            type_params: vec![],
            ty: Some(arrow(named("Int", vec![]), named("Int", vec![]))),
        }),
        span: span(25, 60),
    };
    let use_bad = function(
        "main",
        expr(
            ExprKind::Global {
                module: "App".into(),
                name: "bad".into(),
                type_args: vec![],
            },
            65,
            68,
        ),
    );
    let bad_m = module("App", vec![bad_adapters, use_bad]);
    let bad_prog = Program::new("test", vec![bad_m], lang_items(), &|_| "App.fl".into());
    let bad_req = build_request("love", &["lua", "lua51"], &bad_prog, own_app());
    let errs = Lua
        .check_target(&bad_req, &mut NoInputs)
        .expect_err("invalid adapter words must fail");
    for (needle, at) in [
        ("single method identifier", (30, 34)),
        ("List a", (35, 43)),
        ("cannot be combined with `nullable`", (44, 59)),
        ("Result e a", (44, 59)),
    ] {
        assert!(
            errs.iter()
                .any(|d| d.message.contains(needle) && d.span == Some(wire_span(at.0, at.1))),
            "missing `{needle}` at {at:?} in {errs:#?}"
        );
    }
}

#[test]
fn empty_inline_binding_reports_f011_at_inline_span() {
    let empty_inline = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "f".into(),
            source_name: None,
            mode: ForeignMode::Pure,
            binding: Binding::Inline(InlineCode {
                code: "   ".into(),
                span: span(12, 17),
            }),
            stages: vec![false],
            dicts: 0,
            arity: 1,
            adapter: Adapter::default(),
            catch: None,
            type_params: vec![],
            ty: Some(arrow(named("Int", vec![]), named("Int", vec![]))),
        }),
        span: span(0, 20),
    };
    let use_f = function(
        "main",
        expr(
            ExprKind::Global {
                module: "App".into(),
                name: "f".into(),
                type_args: vec![],
            },
            25,
            26,
        ),
    );
    let req = request("love", &["lua", "lua51"], vec![empty_inline, use_f]);
    let errs = Lua
        .check_target(&req, &mut NoInputs)
        .expect_err("empty inline");
    assert!(
        errs.iter().any(|d| d.code == "F011"
            && d.span
                == Some(WireSpan {
                    file: 0,
                    start: 12,
                    end: 17
                })),
        "{errs:#?}"
    );
}

#[test]
fn host_exports_emit_uncurried_lua_wrappers_and_reject_invalid_exports() {
    let add_ty = arrow(
        named("Int", vec![]),
        arrow(named("Int", vec![]), named("Int", vec![])),
    );
    let add_item = Item {
        kind: ItemKind::Value {
            name: "add".into(),
            type_params: vec![],
            dicts: vec![],
            dict_constraints: vec![],
            ty: Some(add_ty),
            body: expr(
                ExprKind::Lambda {
                    params: vec![
                        Param {
                            pat: Pat::Bind("a".into()),
                            stage: Stage::Pure,
                            ty: None,
                            binder_types: vec![],
                        },
                        Param {
                            pat: Pat::Bind("b".into()),
                            stage: Stage::Pure,
                            ty: None,
                            binder_types: vec![],
                        },
                    ],
                    body: Box::new(expr(ExprKind::Local("a".into()), 0, 1)),
                },
                0,
                1,
            ),
        },
        span: span(0, 10),
    };
    let m = module(
        "App",
        vec![
            add_item,
            function("main", expr(ExprKind::Lit(Lit::Unit), 11, 12)),
        ],
    );
    let program = Program::new("test", vec![m], lang_items(), &|_| "App.fl".into());
    let mut req = build_request("love", &["lua", "lua51"], &program, own_app());
    req.exports.push(WireExport {
        name: "add_ints".into(),
        symbol: Symbol {
            module: "App".into(),
            name: "add".into(),
        },
        span: wire_span(0, 5),
    });
    let result = Lua
        .generate(&req, &mut NoInputs)
        .expect("valid export builds");
    let exports_art = result
        .artifacts
        .iter()
        .find(|a| a.path == "_flick/exports.lua")
        .expect("_flick/exports.lua emitted");
    let text = str::from_utf8(&exports_art.bytes).expect("utf8");
    assert!(text.contains("ns.exports = E"), "{text}");
    assert!(text.contains("E.add_ints = function(a, a_2)"), "{text}");
    assert!(text.contains("fn(K.wrap32(a))(K.wrap32(a_2))"), "{text}");

    let chunks_art = result
        .artifacts
        .iter()
        .find(|a| a.path == "chunks.txt")
        .expect("chunks.txt");
    let chunks_text = str::from_utf8(&chunks_art.bytes).expect("utf8");
    assert!(
        chunks_text.ends_with("_flick/exports.lua\n"),
        "{chunks_text}"
    );

    // Reserved Lua keyword export name must be rejected.
    let mut bad_req = build_request("love", &["lua", "lua51"], &program, own_app());
    bad_req.exports.push(WireExport {
        name: "end".into(),
        symbol: Symbol {
            module: "App".into(),
            name: "add".into(),
        },
        span: wire_span(7, 10),
    });
    let errs = Lua
        .check_target(&bad_req, &mut NoInputs)
        .expect_err("keyword export");
    assert!(
        errs.iter()
            .any(|d| d.code == "P012" && d.message.contains("invalid Lua export name `end`")),
        "{errs:#?}"
    );
}

#[test]
fn method_and_yields_adapters_lower_cleanly_and_wow_refuses_yields() {
    let handle = TypeRef::new(IrType::Named {
        module: "App".into(),
        name: "Sock".into(),
        args: vec![],
    });
    let recv_item = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "sock_read".into(),
            source_name: None,
            mode: ForeignMode::Async,
            binding: Binding::Global {
                name: "receive".into(),
            },
            stages: vec![true],
            dicts: 0,
            arity: 1,
            adapter: Adapter {
                words: vec![
                    BackendAdapter {
                        name: "method".into(),
                        args: vec![],
                        span: span(2, 8),
                    },
                    BackendAdapter {
                        name: "yields".into(),
                        args: vec![],
                        span: span(9, 15),
                    },
                ],
                ..Adapter::default()
            },
            catch: None,
            type_params: vec![],
            ty: Some(TypeRef::new(IrType::Fun {
                param: handle,
                stage: Stage::Runtime,
                result: named("String", vec![]),
            })),
        }),
        span: span(0, 20),
    };
    let use_recv = function(
        "main",
        expr(
            ExprKind::Global {
                module: "App".into(),
                name: "sock_read".into(),
                type_args: vec![],
            },
            25,
            34,
        ),
    );
    let prog = Program::new(
        "test",
        vec![module("App", vec![recv_item, use_recv])],
        lang_items(),
        &|_| "App.fl".into(),
    );
    let love_req = build_request("love", &["lua", "lua51"], &prog, own_app());
    let built = Lua
        .generate(&love_req, &mut NoInputs)
        .expect("LÖVE profile admits coroutine suspension with `method` + `yields`");
    let app_lua = str::from_utf8(
        &built
            .artifacts
            .iter()
            .find(|a| a.path == "App.lua")
            .expect("App.lua")
            .bytes,
    )
    .expect("utf8");
    assert!(app_lua.contains(":receive("), "{app_lua}");

    let wow_req = build_request("wow-retail", &["lua", "lua51"], &prog, own_app());
    let wow_errs = Lua
        .check_target(&wow_req, &mut NoInputs)
        .expect_err("WoW profile refuses `yields` / `Async` suspension");
    assert!(wow_errs.iter().any(|d| d.code == "P012"), "{wow_errs:#?}");
}
