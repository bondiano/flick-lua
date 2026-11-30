//! Unit tests for deterministic `.love` ZIP export, `conf.lua` generation,
//! case-sensitive asset packaging, and non-LÖVE option refusals.

use std::collections::BTreeMap;
use std::str;

use flick_backend::{
    Backend, Input, InputError, InputKind, Inputs, ModuleInput, ModuleRole, OptionValue,
};
use flick_ir::{
    Adapter, Binding, ExprKind, Foreign, ForeignMode, InlineCode, IrType, Item, ItemKind, LangItem,
    Lit, Namespace, Program, Stage, TypeRef,
};

use crate::Lua;
use crate::emit::love_zip::{build_archive, crc32};
use crate::tests::{build_request, expr, function, module, request, span};

struct MapInputs(BTreeMap<String, Vec<u8>>);

impl Inputs for MapInputs {
    fn read(&mut self, id: &str) -> Result<Vec<u8>, InputError> {
        self.0.get(id).cloned().ok_or(InputError::Undeclared)
    }
}

fn opt(key: &str, value: &str) -> OptionValue {
    OptionValue {
        key: format!("option.{key}"),
        value: value.into(),
    }
}

/// Parses central-directory entry names in archive order from raw PKZIP bytes.
fn zip_entries(bytes: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let sig = u32::from_le_bytes(bytes[i..i + 4].try_into().expect("4 bytes"));
        if sig == 0x0201_4b50 {
            let name_len = usize::from(u16::from_le_bytes(
                bytes[i + 28..i + 30].try_into().expect("2"),
            ));
            let extra_len = usize::from(u16::from_le_bytes(
                bytes[i + 30..i + 32].try_into().expect("2"),
            ));
            let comment_len = usize::from(u16::from_le_bytes(
                bytes[i + 32..i + 34].try_into().expect("2"),
            ));
            let name_start = i + 46;
            let name_end = name_start + name_len;
            names.push(
                String::from_utf8(bytes[name_start..name_end].to_vec()).expect("utf8 entry name"),
            );
            i = name_end + extra_len + comment_len;
        } else {
            i += 1;
        }
    }
    names
}

#[test]
fn crc32_matches_ieee_standard_vector() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b""), 0x0000_0000);
}

#[test]
fn love_zip_sorts_entries_checks_root_main_and_rejects_case_collisions() {
    let a = build_archive([
        ("assets/Level.txt", b"coin=1".as_slice()),
        ("main.lua", b"print('hi')".as_slice()),
        ("conf.lua", b"function love.conf(t) end".as_slice()),
    ])
    .expect("valid archive");
    let b = build_archive([
        ("conf.lua", b"function love.conf(t) end".as_slice()),
        ("main.lua", b"print('hi')".as_slice()),
        ("assets/Level.txt", b"coin=1".as_slice()),
    ])
    .expect("reordered input produces identical bytes");
    assert_eq!(a, b, "archive bytes must be independent of input order");
    assert_eq!(
        zip_entries(&a),
        vec!["assets/Level.txt", "conf.lua", "main.lua"]
    );

    let no_main = build_archive([("conf.lua", b"x".as_slice())]).expect_err("requires main.lua");
    assert!(no_main.contains("main.lua"), "{no_main}");

    let collide = build_archive([
        ("main.lua", b"".as_slice()),
        ("assets/Icon.png", b"A".as_slice()),
        ("assets/icon.png", b"B".as_slice()),
    ])
    .expect_err("case collision must fail");
    assert!(collide.contains("case-colliding"), "{collide}");
}

#[test]
fn love_bundle_emits_conf_assets_entry_main_and_deterministic_archive() {
    let mut req = request(
        "love",
        &["lua", "lua51"],
        vec![function("main", expr(ExprKind::Lit(Lit::Unit), 0, 2))],
    );
    req.target.options = vec![
        opt("format", "love"),
        opt("archive", "arcade.love"),
        opt("identity", "flick_arcade"),
        opt("title", "Flick Arcade"),
        opt("width", "640"),
        opt("height", "480"),
        opt("assets", "assets"),
    ];
    let asset_bytes = b"stage:1\n".to_vec();
    let asset_id = "resource/assets/assets/Levels/StageOne.txt".to_owned();
    req.inputs.push(Input {
        id: asset_id.clone(),
        kind: InputKind::Resource,
        sha256: flick_backend::sha256(&asset_bytes),
        size: asset_bytes.len() as u64,
    });
    let mut inputs = MapInputs(BTreeMap::from([(asset_id, asset_bytes.clone())]));

    let first = Lua.generate(&req, &mut inputs).expect("first build");
    let second = Lua.generate(&req, &mut inputs).expect("second build");
    assert_eq!(first.artifacts, second.artifacts, "must be byte-identical");

    let find = |p: &str| {
        first
            .artifacts
            .iter()
            .find(|a| a.path == p)
            .unwrap_or_else(|| panic!("missing artifact `{p}`"))
    };

    let main = str::from_utf8(&find("main.lua").bytes).expect("utf8 main");
    assert!(main.contains("entry[\"main\"](true)"), "{main}");

    let conf = str::from_utf8(&find("conf.lua").bytes).expect("utf8 conf");
    assert!(conf.contains("function love.conf(t)"), "{conf}");
    assert!(conf.contains("t.version = \"11.5\""), "{conf}");
    assert!(conf.contains("t.identity = \"flick_arcade\""), "{conf}");
    assert!(conf.contains("t.window.title = \"Flick Arcade\""), "{conf}");
    assert!(conf.contains("t.window.width = 640"), "{conf}");

    assert_eq!(find("assets/Levels/StageOne.txt").bytes, asset_bytes);

    let archive = find("arcade.love");
    let entries = zip_entries(&archive.bytes);
    assert!(entries.contains(&"main.lua".to_owned()), "{entries:?}");
    assert!(entries.contains(&"conf.lua".to_owned()), "{entries:?}");
    assert!(
        entries.contains(&"assets/Levels/StageOne.txt".to_owned()),
        "{entries:?}"
    );
    assert!(entries.contains(&"App.lua".to_owned()), "{entries:?}");
    assert!(entries.contains(&"App.lua.map".to_owned()), "{entries:?}");
    let mut sorted = entries.clone();
    sorted.sort();
    assert_eq!(entries, sorted, "ZIP entries must be sorted");
}

#[test]
fn love_bundle_options_are_refused_on_wow_profiles() {
    let mut req = request(
        "wow-retail",
        &["lua", "lua51"],
        vec![function("main", expr(ExprKind::Lit(Lit::Unit), 0, 2))],
    );
    req.target.options = vec![opt("format", "love"), opt("archive", "bad.love")];
    let mut inputs = MapInputs(BTreeMap::new());
    let errs = Lua
        .check_target(&req, &mut inputs)
        .expect_err("love kind on wow must fail");
    assert!(
        errs.iter()
            .any(|d| d.code == "P012" && d.message.contains("only available on the `lua/love`")),
        "{errs:#?}"
    );
}

#[test]
fn cross_module_inline_foreign_is_not_inlined_into_caller_chunk() {
    let unit_ty = TypeRef::new(IrType::Named {
        module: "Prelude".into(),
        name: "Unit".into(),
        args: vec![],
    });
    let fn_ty = TypeRef::new(IrType::Fun {
        param: unit_ty.clone(),
        stage: Stage::Sync,
        result: unit_ty,
    });
    let helper = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "ping".into(),
            source_name: None,
            mode: ForeignMode::Sync,
            binding: Binding::Inline(InlineCode {
                code: "_local_helper".into(),
                span: span(0, 13),
            }),
            stages: vec![true],
            dicts: 0,
            arity: 0,
            adapter: Adapter::default(),
            catch: None,
            type_params: vec![],
            ty: Some(fn_ty),
        }),
        span: span(0, 15),
    };
    let lib = module("Lib", vec![helper]);
    let call_lib = expr(
        ExprKind::App {
            func: Box::new(expr(
                ExprKind::Global {
                    module: "Lib".into(),
                    name: "ping".into(),
                    type_args: vec![],
                },
                20,
                28,
            )),
            arg: Box::new(expr(ExprKind::Lit(Lit::Unit), 29, 31)),
            stage: Stage::Sync,
            arg_first: false,
        },
        20,
        31,
    );
    let app = module("App", vec![function("main", call_lib)]);
    let program = Program::new(
        "test",
        vec![lib, app],
        vec![LangItem {
            lang: "unit".into(),
            module: "Prelude".into(),
            namespace: Namespace::Type,
            name: "Unit".into(),
        }],
        &|_| "App.fl".into(),
    );
    let mods = vec![
        ModuleInput {
            name: "Lib".into(),
            role: ModuleRole::Own,
            package: None,
            output: "Lib.lua".into(),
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
    let req = build_request("love", &["lua", "lua51"], &program, mods);
    let mut inputs = MapInputs(BTreeMap::new());
    let built = Lua.generate(&req, &mut inputs).expect("generated");
    let app_art = built
        .artifacts
        .iter()
        .find(|a| a.path == "App.lua")
        .expect("App.lua");
    let app_code = str::from_utf8(&app_art.bytes).expect("utf8");
    assert!(
        !app_code.contains("_local_helper"),
        "caller chunk must not inline another module's `from inline` helper:\n{app_code}"
    );
    assert!(
        app_code.contains("ns.Lib.ping"),
        "caller chunk must call `ns.Lib.ping`:\n{app_code}"
    );
}
