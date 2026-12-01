//! Unit tests for reviewed LÖVE definitions, pinned `WoW` snapshots,
//! `lua:ffi check` verification, and static non-execution / missing-metadata
//! rejections.

use std::fs;
use std::path::Path;

use super::surface::BindingStatus;
use super::tests::{arg, invoke, mem_file, parse_lock, plan_map};

const LOVE_JSON_FIXTURE: &str = r#"{
  "schema_version": 1,
  "package": "love",
  "flavor": "love-11.5",
  "version": "11.5",
  "build": "11.5",
  "input_revision": "love-api-11.5-r1",
  "types": [
    { "name": "Image", "doc": "Drawable LÖVE texture." },
    { "name": "World", "doc": "Box2D physics world." },
    { "name": "Contact", "region_scoped": true, "doc": "Ephemeral Box2D contact." }
  ],
  "enums": {
    "DrawMode": ["fill", "line"]
  },
  "bindings": [
    {
      "symbol": "love.filesystem.read",
      "params": [{ "name": "name", "type": "string" }],
      "returns": ["string?", "string?"],
      "return_convention": "nil_err"
    },
    {
      "symbol": "Image:getDimensions",
      "kind": "method",
      "returns": ["integer", "integer"],
      "return_convention": "multi",
      "pure_call": true
    },
    {
      "symbol": "World:setCallbacks",
      "kind": "method",
      "params": [{ "name": "begin_contact", "type": "(Contact) -> ()" }],
      "retention": "owner"
    }
  ]
}"#;

const LOVE_TOML_FIXTURE: &str = r#"
schema_version = 1
package = "love"
flavor = "love-11.5"
version = "11.5"
build = "11.5"
input_revision = "love-toml-r1"

[[bindings]]
symbol = "love.timer.getDelta"
returns = ["number"]
pure_call = true
"#;

#[test]
fn reviewed_love_json_and_toml_preserve_provenance_region_callbacks_and_returns() {
    let plan = invoke(
        "ffi import",
        vec![arg("source", &["defs/love.json"]), arg("out", &["src"])],
        vec![mem_file("defs/love.json", LOVE_JSON_FIXTURE)],
    )
    .expect("love json import");
    let files = plan_map(&plan);
    let fl = &files["src/Love/Generated.fl"];
    assert!(fl.contains("@when \"lua && love\""), "{fl}");
    assert!(fl.contains("type Contact (s : Region)"), "{fl}");
    assert!(
        fl.contains(
            "filesystem_read : String ->{} Result String String\n\
             foreign filesystem_read from global \"love.filesystem.read\"\n  \
             arity 1\n  returns nil_err\n  provenance \"love-11.5@11.5 sha256:"
        ),
        "{fl}"
    );
    assert!(
        fl.contains(
            "image_get_dimensions : Image -> (Int, Int)\n\
             foreign pure image_get_dimensions from global \"getDimensions\"\n  \
             arity 1\n  method\n  returns multi"
        ),
        "{fl}"
    );
    assert!(
        fl.contains(
            "world_set_callbacks : World -> (forall s. Contact s ->{} Unit) ->{} Unit\n\
             foreign world_set_callbacks from global \"setCallbacks\"\n  \
             arity 2\n  method\n  retention owner"
        ),
        "{fl}"
    );
    let lock = parse_lock(&files, "src/Love/ffi-lock.json");
    assert!(
        lock.entries
            .iter()
            .all(|e| e.status == BindingStatus::Verified)
    );

    let toml_plan = invoke(
        "ffi import",
        vec![arg("source", &["defs/love.toml"]), arg("out", &["src"])],
        vec![mem_file("defs/love.toml", LOVE_TOML_FIXTURE)],
    )
    .expect("love toml import");
    let toml_files = plan_map(&toml_plan);
    assert!(toml_files["src/Love/Generated.fl"].contains("timer_get_delta : Unit -> Float"));
}

#[test]
fn pinned_wow_snapshot_preserves_flavor_combat_secrets_and_blocks_snippets() {
    let snap_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/wow/api-snapshot.json");
    let snap_text = fs::read_to_string(snap_path).expect("packages/wow/api-snapshot.json");

    let retail_plan = invoke(
        "ffi import",
        vec![
            arg("source", &["api-snapshot.json"]),
            arg("out", &["src"]),
            arg("flavor", &["wow-retail"]),
        ],
        vec![mem_file("api-snapshot.json", &snap_text)],
    )
    .expect("wow-retail import");
    let retail_files = plan_map(&retail_plan);
    let retail_fl = &retail_files["src/Wow/Generated.fl"];
    assert!(
        retail_fl.contains("@when \"lua && wow-retail\""),
        "{retail_fl}"
    );
    assert!(
        retail_fl.contains("@lua \"secret\"\ntype SecretValue"),
        "{retail_fl}"
    );
    assert!(retail_fl.contains("combat runtime_check"), "{retail_fl}");
    assert!(retail_fl.contains("caller sensitive"), "{retail_fl}");
    assert!(retail_fl.contains("secret_result"), "{retail_fl}");
    assert!(retail_fl.contains("secret_sink"), "{retail_fl}");
    assert!(
        retail_fl.contains("provenance \"wow-retail@12.1.5.70961 sha256:"),
        "{retail_fl}"
    );
    assert!(
        retail_fl.contains("foreign blocked secure_handler_execute"),
        "{retail_fl}"
    );
    assert!(
        retail_fl.contains("c_paper_doll_info_can_cursor_can_go_in_slot"),
        "{retail_fl}"
    );

    let forever_plan = invoke(
        "ffi import",
        vec![
            arg("source", &["api-snapshot.json"]),
            arg("out", &["src"]),
            arg("flavor", &["wow-forever"]),
        ],
        vec![mem_file("api-snapshot.json", &snap_text)],
    )
    .expect("wow-forever import");
    let forever_fl = &plan_map(&forever_plan)["src/Wow/Generated.fl"];
    assert!(
        forever_fl.contains("@when \"lua && wow-forever\""),
        "{forever_fl}"
    );
    assert!(
        forever_fl.contains("provenance \"wow-forever@1.60.1.71037 sha256:"),
        "{forever_fl}"
    );
    assert!(
        !forever_fl.contains("c_paper_doll_info_can_cursor_can_go_in_slot"),
        "{forever_fl}"
    );
    assert!(
        forever_fl.contains("c_action_bar_should_show_keyring"),
        "{forever_fl}"
    );
}

#[test]
fn ffi_check_verifies_generated_lockfile_and_reviewed_bindings_without_writes() {
    let import_plan = invoke(
        "ffi import",
        vec![arg("source", &["defs/love.json"]), arg("out", &["src"])],
        vec![mem_file("defs/love.json", LOVE_JSON_FIXTURE)],
    )
    .expect("import");
    let imported = plan_map(&import_plan);
    let gen_fl = &imported["src/Love/Generated.fl"];
    let lock_json = &imported["src/Love/ffi-lock.json"];

    let clean = invoke(
        "ffi check",
        vec![],
        vec![
            mem_file("defs/love.json", LOVE_JSON_FIXTURE),
            mem_file("src/Love/Generated.fl", gen_fl),
            mem_file("src/Love/ffi-lock.json", lock_json),
        ],
    )
    .expect("clean check");
    assert!(clean.files.is_empty(), "check must never write files");
    assert!(clean.diagnostics.is_empty(), "{:?}", clean.diagnostics);

    let stale_fl = invoke(
        "ffi check",
        vec![],
        vec![
            mem_file("defs/love.json", LOVE_JSON_FIXTURE),
            mem_file(
                "src/Love/Generated.fl",
                &format!("{gen_fl}\n// hand edit\n"),
            ),
            mem_file("src/Love/ffi-lock.json", lock_json),
        ],
    )
    .expect("stale check returns plan with diagnostics");
    assert!(stale_fl.diagnostics.iter().any(|d| d.code == "F006"));

    let lock_parsed = parse_lock(&imported, "src/Love/ffi-lock.json");
    let cb_fp = &lock_parsed
        .entries
        .iter()
        .find(|e| e.symbol == "World:setCallbacks")
        .expect("entry")
        .fingerprint;
    let bad_reviewed = format!(
        "module App exposing (set_cb)\ntype World\ntype Contact (s : Region)\n\
         set_cb : World -> (forall s. Contact s ->{{}} Unit) ->{{}} Unit\n\
         foreign set_cb from global \"setCallbacks\"\n  arity 2\n  method\n  \
         reviewed \"love-11.5@11.5 {cb_fp}\"\n"
    );
    let missing_ret = invoke(
        "ffi check",
        vec![],
        vec![
            mem_file("defs/love.json", LOVE_JSON_FIXTURE),
            mem_file("src/App.fl", &bad_reviewed),
        ],
    )
    .expect("reviewed check");
    assert!(
        missing_ret
            .diagnostics
            .iter()
            .any(|d| d.code == "F007" && d.message.contains("retention")),
        "{:?}",
        missing_ret.diagnostics
    );
}

#[test]
fn static_guard_and_missing_metadata_reject_unsafe_or_incomplete_inputs() {
    let exec_cases = [
        (
            "defs/bad.d.luau",
            "function run_now() return os.execute('id') end\n",
        ),
        ("defs/req.d.luau", "local net = require('socket')\n"),
        (
            "defs/bad.d.lua",
            "---@meta bad\nfunction M.f()\n  return 42\nend\n",
        ),
        ("defs/loop.d.lua", "---@meta bad\nwhile true do end\n"),
        ("defs/script.json", "print('hello from lua')\n"),
        (
            "defs/eval.json",
            "{\"flavor\":\"love-11.5\",\"version\":\"11.5\",\"build\":\"11.5\",\"input_revision\":\"r1\",\"script\":\"os.exit()\"}",
        ),
    ];
    for (path, body) in exec_cases {
        let errs = invoke(
            "ffi import",
            vec![arg("source", &[path]), arg("out", &["src"])],
            vec![mem_file(path, body)],
        )
        .expect_err(path);
        assert!(
            errs.iter()
                .any(|m| m.contains("F008") && m.contains("code execution")),
            "{path}: {errs:?}"
        );
    }

    let missing_meta_cases = [
        (
            "defs/no_rev.json",
            r#"{"flavor":"love-11.5","version":"11.5","build":"11.5","bindings":[]}"#,
            "input_revision",
        ),
        (
            "defs/no_retention.json",
            r#"{"flavor":"love-11.5","version":"11.5","build":"11.5","input_revision":"r1","bindings":[{"symbol":"love.on_tick","params":[{"name":"cb","type":"() -> ()"}]}]}"#,
            "retention",
        ),
        (
            "api-snapshot.json",
            r#"{"package":"wow","input_revision":"r1","profiles":{"wow-retail":{"version":"12.0.1","build":"66562"}},"bindings":[{"symbol":"GetTime","flavors":["wow-retail"],"security":"public","protected_in_combat":false}]}"#,
            "may_return_secret",
        ),
    ];
    for (path, body, needle) in missing_meta_cases {
        let errs = invoke(
            "ffi import",
            vec![arg("source", &[path]), arg("out", &["src"])],
            vec![mem_file(path, body)],
        )
        .expect_err(path);
        assert!(
            errs.iter().any(|m| m.contains(needle)),
            "{path}: expected `{needle}` in {errs:?}"
        );
    }
}
