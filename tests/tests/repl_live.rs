//! Live Lua REPL conformance and code-inspection integration tests through `flick repl`
//! and `flick inspect`, exercising `backends/lua/package/component.wasm` on persistent
//! Lua 5.1 and `LuaJIT` processes as well as `:backend lua` and `:compare --backends vm,lua`.

mod common;

use std::fs;
use std::path::PathBuf;

use common::{flick_in, flick_stdin_in, project, repo_root};

fn pinned_lua_project(name: &str, dialect: &str) -> PathBuf {
    let bytes = fs::read(repo_root().join("backends/lua/package/component.wasm"))
        .expect("committed lua component");
    let sha = flick_backend::sha256(&bytes);
    let config = format!(
        "schema-version = 1\n\
         [project]\nkind = \"app\"\nentry = \"App\"\n\n\
         [tools]\n\"flick/lua\" = [\"lua\", \"luajit\"]\n\n\
         [build]\nenvironment = \"lua/love\"\n\n\
         [build.backend]\nid = \"flick/lua\"\nversion = \"0.1.0\"\nsha256 = \"{sha}\"\ncomponent = \"backend.wasm\"\n\n\
         [target.lua]\ndialect = \"{dialect}\"\n"
    );
    let root = project(
        name,
        &[
            ("flick.toml", &config),
            (
                "src/App.fl",
                "module App exposing (main, double)\ndouble : Int -> Int\nlet double x = x * 2\nmain : Unit -> Unit\nlet main () = ()\n",
            ),
        ],
    );
    fs::write(root.join("backend.wasm"), &bytes).expect("write backend.wasm");
    root
}

#[test]
#[ignore = "requires FLICK_BIN, Lua 5.1.5, and LuaJIT 2.1"]
fn lua_repl_live_session_bindings_lists_effects_and_code_views() {
    for dialect in ["lua51", "luajit"] {
        let dir = pinned_lua_project(&format!("repl_live_{dialect}"), dialect);
        let script = "\
let xs = List.filter (fun x -> x > 2) [1, 2, 3, 4, 5]
List.fold_left (fun a b -> a + b) 0 xs
let (_, parts) = List.span (fun x -> x < 4) xs
parts
:type xs
:quit
";
        let out = flick_stdin_in(&dir, &["repl", "--target", "lua"], script);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "dialect={dialect} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stdout.contains("12 : Int"),
            "dialect={dialect} missing fold result:\n{stdout}"
        );
        assert!(
            stdout.contains("[4, 5] : List Int"),
            "dialect={dialect} missing List.span result:\n{stdout}"
        );
        assert!(
            stdout.contains("List Int"),
            "dialect={dialect} missing :type output:\n{stdout}"
        );
        let inspect = flick_in(&dir, &["inspect", "--emit", "output", "src/App.fl"]);
        let inspect_out = String::from_utf8_lossy(&inspect.stdout);
        let inspect_err = String::from_utf8_lossy(&inspect.stderr);
        assert!(
            inspect.status.success(),
            "dialect={dialect} inspect failed:\nstdout:\n{inspect_out}\nstderr:\n{inspect_err}"
        );
        assert!(
            inspect_out.contains("local ") || inspect_out.contains("function"),
            "dialect={dialect} missing Lua inspect output:\n{inspect_out}"
        );
    }
}

#[test]
#[ignore = "requires FLICK_BIN, Lua 5.1.5, and LuaJIT 2.1"]
fn lua_repl_backend_switch_and_compare_preserve_bindings() {
    let dir = pinned_lua_project("repl_switch_lua", "lua51");
    let script = "\
let base = 21
:backend lua
base * 2
:compare --backends vm,lua List.partition (fun n -> n % 2 == 0) [1, 2, 3, 4]
:quit
";
    let out = flick_stdin_in(&dir, &["repl"], script);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "switch/compare failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("42 : Int"),
        "missing preserved binding after :backend lua:\n{stdout}"
    );
    assert!(
        stdout.contains("([2, 4], [1, 3])"),
        "missing :compare result:\n{stdout}"
    );
}
