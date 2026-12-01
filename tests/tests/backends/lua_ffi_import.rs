//! End-to-end CLI and Lua runtime execution tests for `flick lua:ffi import`
//! and `flick lua:ffi check` (`bondiano/flick-lua#1`).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::common::{flick_in, project};

fn component_bytes_and_sha() -> (Vec<u8>, String) {
    let bytes = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../backends/lua/package/component.wasm"),
    )
    .expect("distributed Lua component");
    let sha = flick_backend::sha256(&bytes);
    (bytes, sha)
}

fn app_manifest(environment: &str, sha: &str, dialect: Option<&str>, deps: &str) -> String {
    let target_sec = dialect.map_or_else(String::new, |d| {
        format!("\n[target.lua]\ndialect = \"{d}\"\n")
    });
    format!(
        "schema-version = 1\n[project]\nkind = \"app\"\nentry = \"App\"\n{deps}\n\
         [build]\nenvironment = \"{environment}\"\n\n\
         [build.backend]\nid = \"flick/lua\"\nversion = \"0.1.0\"\n\
         sha256 = \"{sha}\"\ncomponent = \"backend.wasm\"\n{target_sec}"
    )
}

fn setup_workspace(
    name: &str,
    environment: &str,
    dialect: Option<&str>,
    deps: &str,
    files: &[(&str, &str)],
) -> PathBuf {
    let (wasm, sha) = component_bytes_and_sha();
    let manifest = app_manifest(environment, &sha, dialect, deps);
    let mut all = vec![("flick.toml", manifest.as_str())];
    all.extend_from_slice(files);
    let root = project(name, &all);
    fs::write(root.join("backend.wasm"), wasm).expect("write backend.wasm");
    root
}

fn run_lua_harness(
    interpreter: &str,
    dist_dir: &Path,
    preamble_lua: &str,
    post_assert_lua: &str,
) -> String {
    let chunks_txt = fs::read_to_string(dist_dir.join("chunks.txt")).expect("dist/chunks.txt");
    let mut loader = String::from("local ns = {}\n");
    loader.push_str(preamble_lua);
    loader.push('\n');
    for rel in chunks_txt.lines().filter(|l| !l.trim().is_empty()) {
        let escaped = dist_dir
            .join(rel)
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let _ = writeln!(loader, "assert(loadfile(\"{escaped}\"))(nil, ns)");
    }
    loader.push_str(post_assert_lua);
    let script_path = dist_dir.join("_harness.lua");
    fs::write(&script_path, loader).expect("write _harness.lua");
    let out = Command::new(interpreter)
        .arg(&script_path)
        .output()
        .unwrap_or_else(|e| panic!("failed to run `{interpreter}`: {e}"));
    assert!(
        out.status.success(),
        "`{interpreter}` failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const ROBLOX_DEF: &str = r"-- @package roblox
-- @version 0.650.0
-- @revision rbx-e2e-1

declare class Instance
    function FindFirstChild(self, name: string, recursive?: boolean): Instance?
    function Destroy(self): ()
    ChildAdded: RBXScriptSignal<(child: Instance)>
end

declare workspace: {
    Root: () -> Instance,
}

declare task: {
    -- @yields
    wait: (seconds?: number) -> number,
}
";

const OPENRESTY_DEF: &str = r"---@meta ngx
---@version JIT
---@package-version 1.25.3
---@revision ngx-e2e-1

---@async
---@param seconds number
function ngx.sleep(seconds) end

---@returns nil_err
---@param subj string
---@param regex string
---@return integer? from_idx, integer? to_idx, string? err
function ngx.re_find(subj, regex) end

---@param text string
function ngx.say(text) end
";

const ROBLOX_APP: &str = r#"module App exposing (main, run_rbx)

import Host.Roblox.Generated as Rbx
import Scope

@export "run_rbx"
run_rbx : Unit ->{} Int
let run_rbx () =
  let root = Rbx.workspace_root ()
  let _ =
    Scope.run (fun _owner ->
      let _conn = Rbx.instance_on_child_added root (fun child -> Rbx.instance_destroy child)
      ()
    )
  match Rbx.instance_find_first_child root "Spawn" (Some true) with
  | Some found ->
    Rbx.instance_destroy found
    1
  | None -> 0

main : Unit ->{Async} Unit
let main () =
  let _ = Rbx.task_wait (Some 0.05)
  ()
"#;

const OPENRESTY_APP: &str = r#"module App exposing (main, handle_req)

import Host.Openresty.Generated as Ngx

@export "handle_req"
handle_req : String ->{} String
let handle_req input =
  match Ngx.re_find input "^ok:" with
  | Ok (from_i, to_i) ->
    Ngx.say "matched"
    if from_i == 1 && to_i == 3 then "hit" else "miss"
  | Err msg -> msg

main : Unit ->{Async} Unit
let main () =
  Ngx.sleep 0.01
"#;

#[test]
#[ignore = "requires FLICK_BIN (just test-e2e)"]
fn generated_host_roblox_and_host_openresty_build_for_their_host_and_refuse_the_other() {
    let deps_both = "[dependencies]\n\
                     host-roblox = { path = \"hosts/roblox\" }\n\
                     host-openresty = { path = \"hosts/openresty\" }\n";
    let root = setup_workspace(
        "lua_ffi_host_matrix",
        "lua/roblox",
        Some("lua51"),
        deps_both,
        &[
            ("defs/roblox.d.luau", ROBLOX_DEF),
            ("defs/openresty.d.lua", OPENRESTY_DEF),
            ("src/App.fl", ROBLOX_APP),
        ],
    );

    let imp_rbx = flick_in(
        &root,
        &[
            "lua:ffi",
            "import",
            "defs/roblox.d.luau",
            "--out",
            "hosts/roblox",
            "--host-package",
            "roblox",
        ],
    );
    assert!(imp_rbx.status.success(), "{imp_rbx:?}");

    let imp_ngx = flick_in(
        &root,
        &[
            "lua:ffi",
            "import",
            "defs/openresty.d.lua",
            "--out",
            "hosts/openresty",
            "--host-package",
            "openresty",
        ],
    );
    assert!(imp_ngx.status.success(), "{imp_ngx:?}");

    let chk = flick_in(
        &root,
        &["lua:ffi", "check", "hosts/roblox", "hosts/openresty"],
    );
    assert!(chk.status.success(), "{chk:?}");

    let build_rbx = flick_in(&root, &["build", "--offline"]);
    assert!(build_rbx.status.success(), "{build_rbx:?}");
    verify_roblox_execution(&root.join("dist"));

    // Roblox program must be refused when targeting `lua/openresty`.
    let (_, sha) = component_bytes_and_sha();
    fs::write(
        root.join("flick.toml"),
        app_manifest("lua/openresty", &sha, Some("luajit"), deps_both),
    )
    .expect("switch to lua/openresty");
    let refuse_rbx_on_ngx = flick_in(&root, &["build", "--diagnostics", "json", "--offline"]);
    assert!(!refuse_rbx_on_ngx.status.success(), "{refuse_rbx_on_ngx:?}");

    // OpenResty program builds and runs on `lua/openresty` (`luajit`), and is refused on `lua/roblox`.
    fs::write(root.join("src/App.fl"), OPENRESTY_APP).expect("write OpenResty App.fl");
    let build_ngx = flick_in(&root, &["build", "--offline"]);
    assert!(build_ngx.status.success(), "{build_ngx:?}");
    verify_openresty_execution(&root.join("dist"));

    fs::write(
        root.join("flick.toml"),
        app_manifest("lua/roblox", &sha, Some("lua51"), deps_both),
    )
    .expect("switch back to lua/roblox");
    let refuse_ngx_on_rbx = flick_in(&root, &["build", "--diagnostics", "json", "--offline"]);
    assert!(!refuse_ngx_on_rbx.status.success(), "{refuse_ngx_on_rbx:?}");
}

fn verify_roblox_execution(dist: &Path) {
    run_lua_harness(
        "lua",
        dist,
        r#"
        _G.events = { connected = 0, disconnected = 0, destroyed = 0 }
        local function make_inst(tag)
          local t = { tag = tag }
          t.ChildAdded = {
            Connect = function(_, cb)
              _G.events.connected = _G.events.connected + 1
              cb({ Destroy = function() _G.events.destroyed = _G.events.destroyed + 1 end })
              return { Disconnect = function() _G.events.disconnected = _G.events.disconnected + 1 end }
            end
          }
          function t:FindFirstChild(name, rec)
            if self.tag == "root" and name == "Spawn" and rec == true then
              return make_inst("spawn")
            end
            return nil
          end
          function t:Destroy()
            _G.events.destroyed = _G.events.destroyed + 1
          end
          return t
        end
        _G.workspace = { Root = function() return make_inst("root") end }
        _G.task = { wait = function(s) return s or 0 end }
        "#,
        r#"
        assert(ns.exports.run_rbx() == 1)
        assert(_G.events.connected == 1)
        assert(_G.events.disconnected == 1, "Scope.run must disconnect RBXScriptSignal")
        assert(_G.events.destroyed == 2)
        "#,
    );
}

fn verify_openresty_execution(dist: &Path) {
    run_lua_harness(
        "luajit",
        dist,
        r#"
        _G.said = {}
        _G.ngx = {
          sleep = function(_) end,
          say = function(s) _G.said[#_G.said + 1] = s end,
          re_find = function(subj, _)
            if subj == "ok:123" then return 1, 3, nil end
            return nil, nil, "no_match"
          end,
        }
        "#,
        r#"
        assert(ns.exports.handle_req("ok:123") == "hit")
        assert(ns.exports.handle_req("bad") == "no_match")
        assert(_G.said[1] == "matched" and #_G.said == 1)
        "#,
    );
}

const LOVE_REVIEWED_JSON: &str = r#"{
  "schema_version": 1,
  "package": "love",
  "flavor": "love-11.5",
  "version": "11.5",
  "build": "11.5",
  "input_revision": "love-11.5-e2e",
  "types": [
    { "name": "World" },
    { "name": "Contact", "region_scoped": true }
  ],
  "bindings": [
    {
      "symbol": "love.filesystem.read",
      "params": [{ "name": "path", "type": "string" }],
      "returns": ["string?", "string?"],
      "return_convention": "nil_err"
    },
    {
      "symbol": "love.data.decompress",
      "params": [{ "name": "raw", "type": "string" }],
      "returns": ["boolean", "string"],
      "return_convention": "ok_err"
    },
    {
      "symbol": "love.window.getSafeArea",
      "returns": ["integer?", "integer?", "integer?"],
      "return_convention": "multi"
    },
    {
      "symbol": "World:setCallbacks",
      "kind": "method",
      "params": [{ "name": "on_begin", "type": "(Contact) -> ()" }],
      "retention": "owner"
    }
  ]
}"#;

const LOVE_APP: &str = r#"module App exposing (main, verify_love)

import Love.Generated as L

@export "verify_love"
verify_love : L.World ->{} Int
let verify_love w =
  L.world_set_callbacks w (fun _c -> ())
  let r1 =
    match L.filesystem_read "ok.txt" with
    | Ok s -> if s == "payload" then 10 else 0
    | Err _ -> 0
  let r2 =
    match L.filesystem_read "missing.txt" with
    | Ok _ -> 0
    | Err e -> if e == "enoent" then 20 else 0
  let r3 =
    match L.data_decompress "good" with
    | Ok s -> if s == "unzipped" then 30 else 0
    | Err _ -> 0
  let r4 =
    match L.data_decompress "corrupt" with
    | Ok _ -> 0
    | Err e -> if e == "bad_zlib" then 40 else 0
  let (a, b, c) = L.window_get_safe_area ()
  let r5 =
    match (a, b, c) with
    | (Some 8, None, None) -> 50
    | _ -> 0
  r1 + r2 + r3 + r4 + r5

main : Unit ->{} Unit
let main () = ()
"#;

#[test]
#[ignore = "requires FLICK_BIN (just test-e2e)"]
fn reviewed_love_and_pinned_wow_import_execute_correlated_returns_and_check_provenance() {
    let love_root = setup_workspace(
        "lua_ffi_love_e2e",
        "lua/love",
        Some("luajit"),
        "",
        &[
            ("defs/love.json", LOVE_REVIEWED_JSON),
            ("src/App.fl", LOVE_APP),
        ],
    );
    let imp_love = flick_in(
        &love_root,
        &["lua:ffi", "import", "defs/love.json", "--out", "src"],
    );
    assert!(imp_love.status.success(), "{imp_love:?}");
    let chk_love = flick_in(&love_root, &["lua:ffi", "check"]);
    assert!(chk_love.status.success(), "{chk_love:?}");

    let build_love = flick_in(&love_root, &["build", "--offline"]);
    assert!(build_love.status.success(), "{build_love:?}");
    run_lua_harness(
        "luajit",
        &love_root.join("dist"),
        r#"
        _G.cb_registered = 0
        _G.love = {
          filesystem = {
            read = function(p)
              if p == "ok.txt" then return "payload" end
              return nil, "enoent"
            end,
          },
          data = {
            decompress = function(s)
              if s == "good" then return true, "unzipped" end
              return false, "bad_zlib"
            end,
          },
          window = {
            -- Returns `(8, nil, nil)` with trailing nil holes preserved!
            getSafeArea = function() return 8, nil, nil end,
          },
        }
        "#,
        r#"
        local world = {
          setCallbacks = function(self, cb)
            _G.cb_registered = _G.cb_registered + 1
            cb({ kind = "contact" })
          end
        }
        assert(ns.exports.verify_love(world) == 150)
        assert(_G.cb_registered == 1)
        "#,
    );

    let wow_snap = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../packages/wow/api-snapshot.json"),
    )
    .expect("packages/wow/api-snapshot.json");
    let wow_app = r#"module App exposing (main)

import Wow.Generated as W

main : Unit ->{} Bool
let main () =
  let _f = W.create_frame "Frame" (Some "MyFrame") None None
  W.c_timer_after 0.5 (fun () -> ())
  let sec = W.unit_affecting_combat "player"
  W.issecretvalue sec
"#;
    let wow_root = setup_workspace(
        "lua_ffi_wow_e2e",
        "lua/wow-retail",
        None,
        "",
        &[("api-snapshot.json", &wow_snap), ("src/App.fl", wow_app)],
    );
    let imp_wow = flick_in(
        &wow_root,
        &[
            "lua:ffi",
            "import",
            "api-snapshot.json",
            "--out",
            "src",
            "--flavor",
            "wow-retail",
        ],
    );
    assert!(imp_wow.status.success(), "{imp_wow:?}");
    let chk_wow = flick_in(&wow_root, &["lua:ffi", "check"]);
    assert!(chk_wow.status.success(), "{chk_wow:?}");
    let build_wow = flick_in(&wow_root, &["build", "--offline"]);
    assert!(build_wow.status.success(), "{build_wow:?}");
}

#[test]
#[ignore = "requires FLICK_BIN (just test-e2e)"]
fn incompatible_profile_missing_metadata_stale_check_and_code_execution_are_rejected() {
    let wow_snap = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../packages/wow/api-snapshot.json"),
    )
    .expect("packages/wow/api-snapshot.json");
    let wow_app = "module App exposing (main)\nimport Wow.Generated as W\n\
                   main : Unit ->{} Bool\nlet main () = W.c_paper_doll_info_can_cursor_can_go_in_slot 1\n";
    let root = setup_workspace(
        "lua_ffi_rejections_e2e",
        "lua/wow-forever",
        None,
        "",
        &[
            ("api-snapshot.json", &wow_snap),
            ("src/App.fl", wow_app),
            (
                "defs/exec.d.luau",
                "function pwn() return os.execute('id') end\n",
            ),
            (
                "defs/missing_ret.json",
                r#"{"flavor":"love-11.5","version":"11.5","build":"11.5","input_revision":"r1","bindings":[{"symbol":"love.on_event","params":[{"name":"cb","type":"() -> ()"}]}]}"#,
            ),
        ],
    );
    let imp = flick_in(
        &root,
        &[
            "lua:ffi",
            "import",
            "api-snapshot.json",
            "--out",
            "src",
            "--flavor",
            "wow-retail",
        ],
    );
    assert!(imp.status.success(), "{imp:?}");

    // (a) Incompatible profile: `wow-retail` `@when` / provenance rejected on `lua/wow-forever`.
    let bad_prof = flick_in(&root, &["build", "--diagnostics", "json", "--offline"]);
    assert!(!bad_prof.status.success(), "{bad_prof:?}");

    // Stale `Generated.fl` caught by `lua:ffi check` with `FLICK-F006` without rewriting files.
    let gen_path = root.join("src/Wow/Generated.fl");
    let tampered = format!(
        "{}\n// manual drift\n",
        fs::read_to_string(&gen_path).expect("read")
    );
    fs::write(&gen_path, &tampered).expect("tamper");
    let stale = flick_in(&root, &["lua:ffi", "check"]);
    assert!(!stale.status.success(), "{stale:?}");
    assert!(
        String::from_utf8_lossy(&stale.stderr).contains("FLICK-F006"),
        "{}",
        String::from_utf8_lossy(&stale.stderr)
    );
    assert_eq!(
        fs::read_to_string(&gen_path).expect("unchanged"),
        tampered,
        "`lua:ffi check` must never rewrite files"
    );

    // (b) Missing required callback retention metadata rejected with `FLICK-F008`.
    let miss_meta = flick_in(
        &root,
        &["lua:ffi", "import", "defs/missing_ret.json", "--out", "src"],
    );
    assert!(!miss_meta.status.success(), "{miss_meta:?}");
    assert!(
        String::from_utf8_lossy(&miss_meta.stderr).contains("retention"),
        "{}",
        String::from_utf8_lossy(&miss_meta.stderr)
    );

    // (c) Input requiring code execution rejected with `FLICK-F008`.
    let exec_out = flick_in(
        &root,
        &["lua:ffi", "import", "defs/exec.d.luau", "--out", "src"],
    );
    assert!(!exec_out.status.success(), "{exec_out:?}");
    assert!(
        String::from_utf8_lossy(&exec_out.stderr).contains("code execution"),
        "{}",
        String::from_utf8_lossy(&exec_out.stderr)
    );
}
