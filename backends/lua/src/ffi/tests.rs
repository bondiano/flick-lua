//! Unit tests for `lua:ffi` command descriptors and static Luau, `LuaLS`, and
//! Roblox API dump importers.

use std::collections::BTreeMap;
use std::str;

use flick_backend::Backend;
use flick_backend::command::{Argument, File, Invocation, Plan, Style};
use flick_backend::sha256;

use super::surface::{BindingStatus, BlockKind, FfiLockfile};
use crate::Lua;

pub(super) fn arg(name: &str, values: &[&str]) -> Argument {
    Argument {
        name: name.into(),
        values: values.iter().map(|v| (*v).to_owned()).collect(),
    }
}

pub(super) fn mem_file(path: &str, text: &str) -> File {
    File {
        path: path.into(),
        bytes: text.as_bytes().to_vec(),
        executable: false,
    }
}

pub(super) fn invoke(
    name: &str,
    args: Vec<Argument>,
    inputs: Vec<File>,
) -> Result<Plan, Vec<String>> {
    let inv = Invocation {
        name: name.into(),
        arguments: args,
        sources: "src".into(),
        inputs,
        tools: Vec::new(),
        dependencies: Vec::new(),
    };
    Lua.run(&inv).map_err(|ds| {
        ds.into_iter()
            .map(|d| format!("{}: {}", d.code, d.message))
            .collect()
    })
}

pub(super) fn plan_map(plan: &Plan) -> BTreeMap<String, String> {
    plan.files
        .iter()
        .map(|f| {
            (
                f.path.clone(),
                str::from_utf8(&f.bytes).expect("utf8 plan file").to_owned(),
            )
        })
        .collect()
}

pub(super) fn parse_lock(files: &BTreeMap<String, String>, path: &str) -> FfiLockfile {
    serde_json::from_str(&files[path]).expect("valid ffi-lock.json")
}

const LUAU_FIXTURE: &str = r#"-- @package roblox
-- @version 0.650.0
-- @revision rbx-luau-rev1

export type PartShape = "Ball" | "Block"

declare class Instance
    function FindFirstChild(self, name: string, recursive?: boolean): Instance?
    function Destroy(self): ()
    -- @security PluginSecurity
    function OpenPluginGui(self): ()
    ChildAdded: RBXScriptSignal<(child: Instance)>
end

declare function identity<T>(value: T): T

declare task: {
    -- @yields
    wait: (seconds?: number) -> number,
}
"#;

#[test]
fn descriptors_expose_ffi_import_and_ffi_check() {
    let cmds = Lua.commands();
    let names: Vec<&str> = cmds.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["ffi import", "ffi check"]);
    assert_eq!(cmds[0].style, Style::Plan);
    assert_eq!(cmds[0].writes, ["$out"]);
    assert_eq!(cmds[1].style, Style::Plan);
    assert!(cmds[1].writes.is_empty());
}

#[test]
fn luau_fixture_maps_methods_events_yields_generics_and_host_package() {
    let plan = invoke(
        "ffi import",
        vec![
            arg("source", &["defs/roblox.d.luau"]),
            arg("out", &["hosts/roblox"]),
            arg("host-package", &["roblox"]),
        ],
        vec![mem_file("defs/roblox.d.luau", LUAU_FIXTURE)],
    )
    .expect("luau import succeeds");
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);

    let files = plan_map(&plan);
    let manifest = &files["hosts/roblox/flick.toml"];
    assert!(manifest.contains("name = \"host-roblox\""), "{manifest}");
    assert!(manifest.contains("when = \"lua && roblox\""), "{manifest}");
    assert!(manifest.contains("requires = \"lua51\""), "{manifest}");
    assert!(
        manifest.contains("tags = [\"roblox\", \"luau\", \"custom-host\"]"),
        "{manifest}"
    );

    let fl = &files["hosts/roblox/src/Host/Roblox/Generated.fl"];
    assert!(
        fl.contains("@when \"lua && roblox\"\nmodule Host.Roblox.Generated exposing (..)"),
        "{fl}"
    );
    assert!(fl.contains("import Scope"), "{fl}");
    assert!(fl.contains("type Instance\n"), "{fl}");
    assert!(fl.contains("type EventConnection\n"), "{fl}");
    assert!(
        fl.contains(
            "instance_find_first_child : Instance -> String -> Option Bool ->{} Option Instance\n\
             foreign instance_find_first_child from global \"FindFirstChild\"\n  \
             arity 3\n  method\n  optional 2\n  nullable"
        ),
        "{fl}"
    );
    assert!(
        fl.contains(
            "instance_on_child_added : Instance -> (Instance ->{} Unit) ->{Scope s} EventConnection"
        ),
        "{fl}"
    );
    assert!(fl.contains("retention owner"), "{fl}");
    assert!(
        fl.contains("Scope.defer (fun _ -> _disconnect_event conn)"),
        "{fl}"
    );
    assert!(
        fl.contains(
            "identity : forall t. t ->{} t\n\
             foreign identity from global \"identity\"\n  arity 1"
        ),
        "{fl}"
    );
    assert!(
        fl.contains(
            "task_wait : Option Float ->{Async} Float\n\
             foreign task_wait from global \"task.wait\"\n  arity 1\n  optional 0\n  yields"
        ),
        "{fl}"
    );
    assert!(
        fl.contains("foreign blocked instance_open_plugin_gui"),
        "{fl}"
    );

    let lock = parse_lock(&files, "hosts/roblox/ffi-lock.json");
    assert_eq!(lock.source_sha256, sha256(LUAU_FIXTURE.as_bytes()));
    assert_eq!(lock.input_revision.as_deref(), Some("rbx-luau-rev1"));
    let by_name: BTreeMap<&str, &super::surface::LockEntry> = lock
        .entries
        .iter()
        .map(|e| (e.flick_name.as_str(), e))
        .collect();
    assert_eq!(
        by_name["instance_find_first_child"].status,
        BindingStatus::Imported
    );
    assert_eq!(
        by_name["instance_on_child_added"].status,
        BindingStatus::Imported
    );
    assert_eq!(by_name["task_wait"].status, BindingStatus::Imported);
    assert_eq!(
        by_name["instance_open_plugin_gui"].status,
        BindingStatus::Blocked
    );
    assert!(by_name["task_wait"].fingerprint.starts_with("sha256:"));
}

const OPENRESTY_FIXTURE: &str = r#"---@meta ngx
---@version JIT
---@package-version 1.25.3
---@revision openresty-rev1

---@alias HttpMethod
---| '"GET"'
---| '"POST"'

---@async
---@param seconds number
function ngx.sleep(seconds) end

---@returns nil_err
---@param subj string
---@param regex string
---@return integer? from_idx, integer? to_idx, string? err
function ngx.re_find(subj, regex) end

---@param msg string
---@overload fun(msg: string, level: integer): nil
function ngx.log(msg) end
"#;

const REDIS_FIXTURE: &str = r"---@meta resty.redis
---@version JIT
---@revision redis-rev1

---@class RedisClient
local _M = {}

---@return RedisClient? client, string? err
function _M.new() end

---@async
---@param key string
---@return string? val, string? err
function _M:get(key) end

return _M
";

#[test]
fn luals_openresty_and_redis_map_async_correlated_returns_and_overloads() {
    let ngx_plan = invoke(
        "ffi import",
        vec![
            arg("source", &["defs/ngx.d.lua"]),
            arg("out", &["hosts/openresty"]),
            arg("host-package", &["openresty"]),
        ],
        vec![mem_file("defs/ngx.d.lua", OPENRESTY_FIXTURE)],
    )
    .expect("openresty import");
    let ngx_files = plan_map(&ngx_plan);
    let ngx_toml = &ngx_files["hosts/openresty/flick.toml"];
    assert!(ngx_toml.contains("requires = \"luajit\""), "{ngx_toml}");
    assert!(
        ngx_toml.contains("when = \"lua && luajit && openresty\""),
        "{ngx_toml}"
    );
    let ngx_fl = &ngx_files["hosts/openresty/src/Host/Openresty/Generated.fl"];
    assert!(
        ngx_fl.contains(
            "sleep : Float ->{Async} Unit\nforeign sleep from global \"ngx.sleep\"\n  arity 1\n  yields"
        ),
        "{ngx_fl}"
    );
    assert!(
        ngx_fl.contains(
            "re_find : String -> String ->{} Result String (Int, Int)\n\
             foreign re_find from global \"ngx.re_find\"\n  arity 2\n  returns nil_err"
        ),
        "{ngx_fl}"
    );
    assert!(ngx_fl.contains("log_1 : String ->{} Unit"), "{ngx_fl}");
    assert!(
        ngx_fl.contains("log_2 : String -> Int ->{} Unit"),
        "{ngx_fl}"
    );

    let redis_policy = "[exports.\"resty.redis.new\"]\nreturns = \"nil_err\"\n\n\
                        [exports.\"RedisClient:get\"]\nreturns = \"nil_err\"\n";
    let redis_plan = invoke(
        "ffi import",
        vec![
            arg("source", &["defs/redis.d.lua"]),
            arg("out", &["src"]),
            arg("name", &["Redis"]),
        ],
        vec![
            mem_file("defs/redis.d.lua", REDIS_FIXTURE),
            mem_file("src/Redis/policy.toml", redis_policy),
        ],
    )
    .expect("redis import");
    let redis_files = plan_map(&redis_plan);
    let redis_fl = &redis_files["src/Redis/Generated.fl"];
    assert!(
        redis_fl.contains(
            "new : Unit ->{} Result String RedisClient\n\
             foreign new from \"resty.redis\" \"new\"\n  arity 0\n  returns nil_err"
        ),
        "{redis_fl}"
    );
    assert!(
        redis_fl.contains(
            "get : RedisClient -> String ->{Async} Result String String\n\
             foreign get from global \"get\"\n  arity 2\n  method\n  returns nil_err\n  yields"
        ),
        "{redis_fl}"
    );
}

const ROBLOX_DUMP_JSON: &str = r#"{
  "Version": 1,
  "Build": "0.650.0.6500741",
  "Revision": "dump-rev-42",
  "Classes": [
    {
      "Name": "DataStore",
      "Superclass": "Instance",
      "Members": [
        {
          "MemberType": "Function",
          "Name": "GetAsync",
          "Parameters": [{ "Name": "key", "Type": { "Category": "Primitive", "Name": "string" } }],
          "ReturnType": { "Category": "Primitive", "Name": "string", "Optional": true },
          "Security": "None",
          "Tags": ["Yields"]
        },
        {
          "MemberType": "Function",
          "Name": "InternalSync",
          "Parameters": [],
          "ReturnType": { "Category": "Primitive", "Name": "null" },
          "Security": "RobloxScriptSecurity"
        },
        {
          "MemberType": "Event",
          "Name": "Changed",
          "Parameters": [{ "Name": "prop", "Type": { "Category": "Primitive", "Name": "string" } }],
          "Security": "None"
        }
      ]
    }
  ],
  "Enums": [
    {
      "Name": "SortDirection",
      "Items": [
        { "Name": "Ascending", "Value": 0 },
        { "Name": "Descending", "Value": 1 }
      ]
    }
  ]
}"#;

#[test]
fn roblox_api_dump_json_maps_classes_events_yields_and_blocks_security() {
    let plan = invoke(
        "ffi import",
        vec![
            arg("source", &["defs/api-dump.json"]),
            arg("out", &["src"]),
            arg("name", &["RbxDump"]),
        ],
        vec![mem_file("defs/api-dump.json", ROBLOX_DUMP_JSON)],
    )
    .expect("roblox dump import");
    let files = plan_map(&plan);
    let fl = &files["src/RbxDump/Generated.fl"];
    assert!(
        fl.contains(
            "data_store_get_async : DataStore -> String ->{Async} Option String\n\
             foreign data_store_get_async from global \"GetAsync\"\n  \
             arity 2\n  method\n  nullable\n  yields"
        ),
        "{fl}"
    );
    assert!(
        fl.contains(
            "data_store_on_changed : DataStore -> (String ->{} Unit) ->{Scope s} EventConnection"
        ),
        "{fl}"
    );
    assert!(
        fl.contains("foreign blocked data_store_internal_sync"),
        "{fl}"
    );
    let lock = parse_lock(&files, "src/RbxDump/ffi-lock.json");
    assert_eq!(lock.entries.len(), 3);
    assert_eq!(lock.entries[0].status, BindingStatus::Imported);
    assert_eq!(lock.entries[1].status, BindingStatus::Blocked);
    assert_eq!(lock.entries[1].block_kind, Some(BlockKind::Unsupported));
    assert_eq!(lock.entries[2].status, BindingStatus::Imported);
}
