//! End-to-end CLI/component tests for host-observable Lua FFI behavior,
//! `WoW` security contexts, Blizzard Midnight `@lua "secret"` values,
//! profile/version provenance, and fail-closed metadata checks (#839).

use std::fs;
use std::path::{Path, PathBuf};

use super::common::{flick_in, project};

fn lua_project(name: &str, environment: &str, app: &str) -> PathBuf {
    let bytes = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../backends/lua/package/component.wasm"),
    )
    .expect("the distributed Lua component");
    let sha = flick_backend::sha256(&bytes);
    let config = format!(
        "schema-version = 1\n[project]\nkind = \"app\"\nentry = \"App\"\n\n\
         [build]\nenvironment = \"{environment}\"\n\n\
         [build.backend]\nid = \"flick/lua\"\nversion = \"0.1.0\"\n\
         sha256 = \"{sha}\"\ncomponent = \"backend.wasm\"\n"
    );
    let root = project(
        name,
        &[("flick.toml", config.as_str()), ("src/App.fl", app)],
    );
    fs::write(root.join("backend.wasm"), &bytes).expect("component");
    root
}

fn diagnostics(stderr: &[u8], code: &str) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|d| d["code"] == code)
        .collect()
}

fn slice<'a>(diagnostic: &serde_json::Value, source: &'a str) -> &'a str {
    let at = |key: &str| {
        usize::try_from(diagnostic["range"][key].as_u64().expect("a range")).expect("fits")
    };
    &source[at("start")..at("end")]
}

#[test]
#[ignore = "requires FLICK_BIN (just test-e2e)"]
fn secret_values_allow_approved_sinks_and_reject_illegal_observations_at_exact_spans() {
    let ok_src = r#"module App exposing (main)

@lua "secret"
type SecretHp

read_hp : Unit ->{} SecretHp
foreign read_hp from global "tostring"
  arity 0
  secret_result

set_bar : SecretHp ->{} Unit
foreign set_bar from global "print"
  arity 1
  secret_sink

set_bar_with_label : String -> SecretHp ->{} Unit
foreign set_bar_with_label from global "print"
  arity 2
  secret_arg 1

main : Unit ->{} Unit
let main () =
  let hp = read_hp ()
  let _ = set_bar hp
  set_bar_with_label "hp" hp
"#;
    let ok_root = lua_project("lua_obs_secret_ok", "lua/wow-retail", ok_src);
    for args in [
        &["build", "--diagnostics", "json", "--offline"][..],
        &[
            "build",
            "--profile",
            "release",
            "--diagnostics",
            "json",
            "--offline",
        ][..],
    ] {
        let out = flick_in(&ok_root, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        let lua = fs::read_to_string(ok_root.join("dist/App.lua")).expect("App.lua");
        assert!(!lua.contains("K.equals"), "{lua}");
        assert!(!lua.contains("K.hash"), "{lua}");
    }

    // Negative: direct `==`, polymorphic `==`, and unapproved foreign sink.
    let bad_src = r#"module App exposing (main)

@lua "secret"
type SecretHp

read_hp : Unit ->{} SecretHp
foreign read_hp from global "tostring"
  arity 0
  secret_result

save_var : SecretHp ->{} Unit
foreign save_var from global "print"
  arity 1

same_poly : forall a. a -> a -> Bool
let same_poly x y = x == y

main : Unit ->{} Unit
let main () =
  let a = read_hp ()
  let b = read_hp ()
  let _ = a == b
  let _ = same_poly a b
  save_var a
"#;
    let bad_root = lua_project("lua_obs_secret_bad", "lua/wow-retail", bad_src);
    let out = flick_in(&bad_root, &["check", "--diagnostics", "json", "--offline"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let found = diagnostics(&out.stderr, "FLICK-P012");
    assert!(
        found.iter().any(|d| d["message"]
            .as_str()
            .is_some_and(|m| m.contains("illegal comparison (`==`) on secret value"))
            && slice(d, bad_src) == "a == b"),
        "expected exact `a == b` span in {found:#?}"
    );
    assert!(
        found
            .iter()
            .any(|d| d["message"].as_str().is_some_and(
                |m| m.contains("illegal generic equality observation on secret value")
            ) && slice(d, bad_src) == "same_poly"),
        "expected exact `same_poly` span in {found:#?}"
    );
    assert!(
        found.iter().any(|d| d["message"]
            .as_str()
            .is_some_and(|m| m.contains("unapproved foreign"))
            && (slice(d, bad_src).contains("save_var") || slice(d, bad_src) == "a")),
        "expected unapproved sink refusal in {found:#?}"
    );
}

#[test]
#[ignore = "requires FLICK_BIN (just test-e2e)"]
fn fail_closed_metadata_provenance_restricted_snippet_and_stale_combat_capability() {
    let bad_src = r#"module App exposing (main)

@lua "combat_capability"
type StaleCap

@lua "restricted_snippet"
type Snippet

snippet_call : Unit ->{} Unit
foreign snippet_call from global "print"
  arity 0
  caller restricted_snippet

stale_cap_call : Unit ->{} Unit
foreign stale_cap_call from global "print"
  arity 0
  combat static_capability

stale_prov_call : Unit ->{} Unit
foreign stale_prov_call from global "print"
  arity 0
  provenance "wow-retail@11.0.0"

unknown_req_call : Unit ->{} Unit
foreign unknown_req_call from global "print"
  arity 0
  requires "future_wow_guard_v2"

intrinsic_call : String ->{} Unit
foreign intrinsic_call from global "print"
  arity 1
  caller intrinsic

apply_fn : (String ->{} Unit) ->{} Unit
let apply_fn f = f "hi"

main : Unit ->{} Unit
let main () =
  let _ = snippet_call ()
  let _ = stale_cap_call ()
  let _ = stale_prov_call ()
  let _ = unknown_req_call ()
  apply_fn intrinsic_call
"#;
    let root = lua_project("lua_obs_fail_closed", "lua/wow-retail", bad_src);
    let out = flick_in(&root, &["check", "--diagnostics", "json", "--offline"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let found = diagnostics(&out.stderr, "FLICK-P012");
    for needle in [
        "restricted secure snippet",
        "stale/static combat capability",
        "stale or mismatched profile/version provenance",
        "unknown required foreign metadata `future_wow_guard_v2`",
        "cannot be used as a first-class value",
        "`@lua \"combat_capability\"`",
        "`@lua \"restricted_snippet\"`",
    ] {
        assert!(
            found
                .iter()
                .any(|d| d["message"].as_str().is_some_and(|m| m.contains(needle))),
            "missing `{needle}` in {found:#?}"
        );
    }
}

#[test]
#[ignore = "requires FLICK_BIN (just test-e2e)"]
fn release_lowering_preserves_dynamic_lookup_and_caller_sensitive_barriers() {
    let src = r#"module App exposing (main)

type error HostErr = HostErr String

from_host : String -> HostErr
let from_host s = HostErr s

dyn_print : String ->{} Unit
foreign dyn_print from global "print"
  arity 1

stable_print : String ->{} Unit
foreign stable_print from global "print"
  arity 1
  lookup stable
  metamethod raw

snap_print : String ->{} Unit
foreign snap_print from global "print"
  arity 1
  lookup snapshot
  metamethod raw

sens_call : String ->{; HostErr} Unit
foreign sens_call from global "print"
  arity 1
  caller sensitive
  catch from_host

main : Unit ->{} Unit
let main () =
  let _ = dyn_print "a"
  let _ = stable_print "b"
  let _ = snap_print "c"
  try sens_call "d" with
  | HostErr _ -> ()
"#;
    let root = lua_project("lua_obs_release_emit", "lua/wow-retail", src);

    // Debug build: only `lookup snapshot` captures a chunk-level alias.
    let dbg = flick_in(&root, &["build", "--offline"]);
    assert!(dbg.status.success(), "debug: {dbg:?}");
    let dbg_lua = fs::read_to_string(root.join("dist/App.lua")).expect("debug App.lua");
    assert!(
        dbg_lua.contains("local alias_snap_print = print"),
        "{dbg_lua}"
    );
    assert!(!dbg_lua.contains("alias_stable_print"), "{dbg_lua}");
    assert!(!dbg_lua.contains("alias_dyn_print"), "{dbg_lua}");
    assert!(dbg_lua.contains("K.pack(pcall(print,"), "{dbg_lua}");
    assert!(!dbg_lua.contains("K.rt_pcall_catch"), "{dbg_lua}");

    // Release build: `lookup stable` and `lookup snapshot` capture aliases; dynamic never does.
    let rel = flick_in(&root, &["build", "--profile", "release", "--offline"]);
    assert!(rel.status.success(), "release: {rel:?}");
    let rel_lua = fs::read_to_string(root.join("dist/App.lua")).expect("release App.lua");
    assert!(
        rel_lua.contains("local alias_snap_print = print"),
        "{rel_lua}"
    );
    assert!(
        rel_lua.contains("local alias_stable_print = print"),
        "{rel_lua}"
    );
    assert!(!rel_lua.contains("alias_dyn_print"), "{rel_lua}");
    assert!(rel_lua.contains("K.pack(pcall(print,"), "{rel_lua}");
    assert!(!rel_lua.contains("K.rt_pcall_catch"), "{rel_lua}");
}
