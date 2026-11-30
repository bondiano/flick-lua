//! Unit tests for World of Warcraft addon packaging (`.toc`, `SavedVariables`,
//! assets, embedded no-debug `_flick/sourcemap.lua`, restricted-snippet
//! refusal, and synchronous `@export`).

use std::fs;
use std::path::Path;
use std::str;

use flick_backend::{
    Backend, HostExport as WireExport, ModuleInput, ModuleRole, OptionValue, Source,
    Span as WireSpan, Symbol,
};
use flick_ir::{
    Adapter, Binding, ExprKind, Foreign, ForeignMode, IrType, Item, ItemKind, LangItem, Lit,
    Namespace, Param, Pat, Program, Stage, TypeRef,
};

use crate::Lua;
use crate::tests::{NoInputs, build_request, expr, function, module, request, span};

fn opt(key: &str, value: &str) -> OptionValue {
    OptionValue {
        key: format!("option.{key}"),
        value: value.into(),
    }
}

fn lang_items() -> Vec<LangItem> {
    [("unit", "Unit"), ("string", "String"), ("int", "Int")]
        .into_iter()
        .map(|(lang, name)| LangItem {
            lang: lang.into(),
            module: "Prelude".into(),
            namespace: Namespace::Type,
            name: name.into(),
        })
        .collect()
}

fn named(name: &str) -> TypeRef {
    TypeRef::new(IrType::Named {
        module: "Prelude".into(),
        name: name.into(),
        args: vec![],
    })
}

#[test]
fn wow_toc_emits_interface_saved_variables_assets_and_exports_for_both_flavors() {
    for (platform, iface, build_id) in [
        ("wow-retail", "120105", "12.1.5.70961"),
        ("wow-forever", "16001", "1.60.1.71037"),
    ] {
        let mut req = request(
            platform,
            &["lua", "lua51"],
            vec![function("main", expr(ExprKind::Lit(Lit::Unit), 0, 2))],
        );
        req.target.options.extend([
            opt("addon-name", "FlickStatus"),
            opt("addon-title", "Flick Status Panel"),
            opt("addon-notes", "Settings and event status"),
            opt("addon-author", "Flick"),
            opt("addon-version", "0.2.0"),
            opt("saved-variables", "FlickStatusDB"),
            opt("saved-variables-per-character", "FlickStatusCharDB"),
            opt("dependencies", "Blizzard_Settings"),
            opt("optional-deps", "BugSack"),
            opt("addon-assets", "ui/StatusFrame.xml"),
            opt("addon-assets", "media/icon.tga"),
        ]);
        let built = Lua.generate(&req, &mut NoInputs).expect("wow build");
        let toc = built
            .artifacts
            .iter()
            .find(|a| a.path == "FlickStatus.toc")
            .expect("FlickStatus.toc");
        let text = str::from_utf8(&toc.bytes).expect("utf8");
        assert!(text.contains(&format!("## Interface: {iface}\n")), "{text}");
        assert!(text.contains("## Title: Flick Status Panel\n"), "{text}");
        assert!(
            text.contains("## Notes: Settings and event status\n"),
            "{text}"
        );
        assert!(text.contains("## Author: Flick\n"), "{text}");
        assert!(text.contains("## Version: 0.2.0\n"), "{text}");
        assert!(
            text.contains("## SavedVariables: FlickStatusDB\n"),
            "{text}"
        );
        assert!(
            text.contains("## SavedVariablesPerCharacter: FlickStatusCharDB\n"),
            "{text}"
        );
        assert!(
            text.contains("## Dependencies: Blizzard_Settings\n"),
            "{text}"
        );
        assert!(text.contains("## OptionalDeps: BugSack\n"), "{text}");
        assert!(
            text.contains(&format!("## X-Flick-Profile: {platform}\n")),
            "{text}"
        );
        assert!(
            text.contains(&format!("## X-Flick-Build: {build_id}\n")),
            "{text}"
        );
        assert!(
            text.contains("## X-Flick-Assets: media/icon.tga\n"),
            "{text}"
        );
        assert!(
            text.contains("_flick/sourcemap.lua\nApp.lua\nui/StatusFrame.xml\n"),
            "{text}"
        );
        assert!(
            !text.lines().any(|l| l == "media/icon.tga"),
            "non-XML asset must not be listed as a .toc script chunk: {text}"
        );
    }
}

#[test]
fn invalid_wow_options_are_refused_in_check_target() {
    let base = || {
        request(
            "wow-retail",
            &["lua", "lua51"],
            vec![function("main", expr(ExprKind::Lit(Lit::Unit), 0, 2))],
        )
    };
    let cases = [
        (vec![opt("addon-name", "../Bad")], "invalid `addon-name`"),
        (
            vec![opt("saved-variables", "function")],
            "invalid `saved-variables` global `function`",
        ),
        (
            vec![
                opt("saved-variables", "MyDB"),
                opt("saved-variables-per-character", "MyDB"),
            ],
            "duplicate `saved-variables-per-character` global `MyDB`",
        ),
        (
            vec![opt("addon-assets", "../escape.xml")],
            "invalid `addon-assets` path",
        ),
        (
            vec![opt("addon-title", "Line1\n## SavedVariables: Evil")],
            "`addon-title` must be a single line",
        ),
    ];
    for (opts, needle) in cases {
        let mut req = base();
        req.target.options.extend(opts);
        let errs = Lua.check_target(&req, &mut NoInputs).expect_err("refused");
        assert!(
            errs.iter()
                .any(|d| d.code == "P012" && d.message.contains(needle)),
            "expected `{needle}`, got {errs:?}"
        );
    }
}

#[test]
fn restricted_snippet_apis_are_refused_on_wow_profiles() {
    let call_secure = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "run_snippet".into(),
            source_name: None,
            mode: ForeignMode::Sync,
            binding: Binding::Global {
                name: "SecureHandlerExecute".into(),
            },
            stages: vec![true],
            dicts: 0,
            arity: 1,
            adapter: Adapter::default(),
            catch: None,
            type_params: vec![],
            ty: None,
        }),
        span: span(0, 10),
    };
    let req = request(
        "wow-retail",
        &["lua", "lua51"],
        vec![
            function(
                "main",
                expr(
                    ExprKind::Global {
                        module: "App".into(),
                        name: "run_snippet".into(),
                        type_args: vec![],
                    },
                    20,
                    31,
                ),
            ),
            call_secure,
        ],
    );
    let errs = Lua.check_target(&req, &mut NoInputs).expect_err("refused");
    assert!(
        errs.iter().any(|d| {
            d.code == "P012"
                && d.message
                    .contains("not accepted as a Blizzard secure restricted snippet")
        }),
        "{errs:?}"
    );
}

struct StaticInput;
impl flick_backend::Inputs for StaticInput {
    fn read(&mut self, id: &str) -> Result<Vec<u8>, flick_backend::InputError> {
        match id {
            "source/0" => Ok(b"let on_slash msg = msg\nlet main () = ()\n".to_vec()),
            _ => Err(flick_backend::InputError::Undeclared),
        }
    }
}

#[test]
fn sync_host_export_is_accepted_and_included_in_wow_toc() {
    let sync_fn = Item {
        kind: ItemKind::Value {
            name: "on_slash".into(),
            type_params: vec![],
            dicts: vec![],
            dict_constraints: vec![],
            ty: Some(TypeRef::new(IrType::Fun {
                param: named("String"),
                stage: Stage::Sync,
                result: named("String"),
            })),
            body: expr(
                ExprKind::Lambda {
                    params: vec![Param {
                        pat: Pat::Bind("msg".into()),
                        stage: Stage::Sync,
                        ty: Some(named("String")),
                        binder_types: vec![],
                    }],
                    body: Box::new(expr(ExprKind::Local("msg".into()), 10, 13)),
                },
                0,
                15,
            ),
        },
        span: span(0, 15),
    };
    let main = function("main", expr(ExprKind::Lit(Lit::Unit), 20, 22));
    let program = Program::new(
        "test",
        vec![module("App", vec![sync_fn, main])],
        lang_items(),
        &|_| "src/App.fl".into(),
    );
    let mut req = build_request(
        "wow-retail",
        &["lua", "lua51"],
        &program,
        vec![ModuleInput {
            name: "App".into(),
            role: ModuleRole::Own,
            package: None,
            output: "App.lua".into(),
            interface: None,
        }],
    );
    req.sources.push(Source {
        name: "src/App.fl".into(),
        input: "source/0".into(),
        line_starts: vec![0, 16, 25],
    });
    req.exports.push(WireExport {
        name: "on_slash".into(),
        symbol: Symbol {
            module: "App".into(),
            name: "on_slash".into(),
        },
        span: WireSpan {
            file: 0,
            start: 0,
            end: 15,
        },
    });
    let built = Lua
        .generate(&req, &mut StaticInput)
        .expect("sync export builds");
    let toc = str::from_utf8(
        &built
            .artifacts
            .iter()
            .find(|a| a.path == "App.toc")
            .expect("App.toc")
            .bytes,
    )
    .expect("utf8");
    assert!(toc.contains("_flick/exports.lua\n"), "{toc}");
    let exports_lua = str::from_utf8(
        &built
            .artifacts
            .iter()
            .find(|a| a.path == "_flick/exports.lua")
            .expect("_flick/exports.lua")
            .bytes,
    )
    .expect("utf8");
    assert!(
        exports_lua.contains("E.on_slash = function("),
        "{exports_lua}"
    );
}

#[test]
fn cross_module_inline_foreign_calls_go_through_module_namespace() {
    let helper = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "read_slot".into(),
            source_name: None,
            mode: ForeignMode::Sync,
            binding: Binding::Inline(flick_ir::InlineCode {
                code: "local_helper_fn".into(),
                span: span(0, 15),
            }),
            stages: vec![true],
            dicts: 0,
            arity: 1,
            adapter: Adapter::default(),
            catch: None,
            type_params: vec![],
            ty: Some(TypeRef::new(IrType::Fun {
                param: named("String"),
                stage: Stage::Sync,
                result: named("String"),
            })),
        }),
        span: span(0, 15),
    };
    let call_helper = expr(
        ExprKind::App {
            func: Box::new(expr(
                ExprKind::Global {
                    module: "Helper".into(),
                    name: "read_slot".into(),
                    type_args: vec![],
                },
                0,
                10,
            )),
            arg: Box::new(expr(ExprKind::Lit(Lit::String("k".into())), 11, 14)),
            stage: Stage::Sync,
            arg_first: false,
        },
        0,
        15,
    );
    let main = function("main", call_helper);
    let program = Program::new(
        "test",
        vec![module("Helper", vec![helper]), module("App", vec![main])],
        lang_items(),
        &|_| "src/App.fl".into(),
    );
    let req = build_request(
        "wow-retail",
        &["lua", "lua51"],
        &program,
        vec![
            ModuleInput {
                name: "Helper".into(),
                role: ModuleRole::Own,
                package: None,
                output: "Helper.lua".into(),
                interface: None,
            },
            ModuleInput {
                name: "App".into(),
                role: ModuleRole::Own,
                package: None,
                output: "App.lua".into(),
                interface: None,
            },
        ],
    );
    let built = Lua
        .generate(&req, &mut NoInputs)
        .expect("cross-module inline");
    let app = str::from_utf8(
        &built
            .artifacts
            .iter()
            .find(|a| a.path == "App.lua")
            .expect("App.lua")
            .bytes,
    )
    .expect("utf8");
    assert!(
        app.contains("ns.Helper.read_slot(\"k\")"),
        "cross-module inline call must go through ns.Helper: {app}"
    );
    assert!(
        !app.contains("local_helper_fn"),
        "caller must not inline another module's local helper: {app}"
    );
}

#[test]
fn wow_perf_package_sources_exist_stay_under_budget_and_never_tune_global_gc() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let wow_dir = manifest_dir.join("../../packages/wow/src");
    let modules_txt = fs::read_to_string(wow_dir.join("modules.txt")).expect("modules.txt");
    for required in [
        "Wow.Pool",
        "Wow.Batch",
        "Wow.Perf",
        "Wow.Events",
        "Wow.Timer",
    ] {
        assert!(
            modules_txt.lines().any(|l| l.trim() == required),
            "modules.txt missing {required}"
        );
    }
    for file in [
        "Frame.fl",
        "Events.fl",
        "Timer.fl",
        "Pool.fl",
        "Batch.fl",
        "Perf.fl",
    ] {
        let path = wow_dir.join("Wow").join(file);
        let text = fs::read_to_string(&path).expect(file);
        assert!(
            text.len() <= 20_000,
            "{file} exceeded 20 KB budget: {} bytes",
            text.len()
        );
        assert!(
            !text.contains("collectgarbage("),
            "{file} must not silently tune global Lua GC"
        );
    }
}
