//! Integration tests for LÖVE 11.5 game bundling (`kind = "love"`),
//! deterministic `.love` archives, case-preserving assets, cache invalidation
//! when assets/conf change, and compile-time `Contact (s : Region)` non-escape.

use std::fs;
use std::path::{Path, PathBuf};

use super::common::{flick_in, project};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn lua_component_bytes() -> (Vec<u8>, String) {
    let bytes = fs::read(repo_root().join("backends/lua/package/component.wasm"))
        .expect("committed lua component");
    let sha = flick_backend::sha256(&bytes);
    (bytes, sha)
}

fn love_package_path() -> String {
    repo_root()
        .join("packages/love")
        .to_string_lossy()
        .replace('\\', "/")
}

#[test]
#[ignore = "requires FLICK_BIN (just test-e2e)"]
fn love_bundle_builds_deterministic_archive_and_invalidates_on_asset_change() {
    let (bytes, sha) = lua_component_bytes();
    let love_pkg = love_package_path();
    let config = format!(
        "schema-version = 1\n\
         [project]\nkind = \"app\"\nentry = \"App\"\n\n\
         [dependencies]\nlove = {{ path = \"{love_pkg}\" }}\n\n\
         [build]\nenvironment = \"lua/love\"\n\n\
         [build.backend]\nid = \"flick/lua\"\nversion = \"0.1.0\"\nsha256 = \"{sha}\"\ncomponent = \"backend.wasm\"\n\n\
         [target.lua]\nformat = \"love\"\narchive = \"demo.love\"\nidentity = \"demo_id\"\ntitle = \"Demo Game\"\nheadless = true\nassets = [\"assets\"]\n"
    );
    let app = r"module App exposing (main)

import Love
import Love.Filesystem as Filesystem

main : Unit ->{} Unit
let main () =
  let _ = Love.api_version
  let _ = Filesystem.get_identity ()
  ()
";
    let root = project(
        "love_bundle_det",
        &[
            ("flick.toml", &config),
            ("src/App.fl", app),
            ("assets/Levels/StageOne.txt", "coin=1\n"),
        ],
    );
    fs::write(root.join("backend.wasm"), &bytes).expect("component");

    let first = flick_in(&root, &["build", "--offline"]);
    assert!(first.status.success(), "{first:?}");
    let archive1 = fs::read(root.join("dist/demo.love")).expect("demo.love");
    assert!(root.join("dist/main.lua").is_file());
    assert!(root.join("dist/conf.lua").is_file());
    assert_eq!(
        fs::read_to_string(root.join("dist/assets/Levels/StageOne.txt")).expect("asset"),
        "coin=1\n"
    );

    // Clean cache and rebuild: `.love` archive must be byte-identical.
    assert!(flick_in(&root, &["clean", "--cache"]).status.success());
    let second = flick_in(&root, &["build", "--offline"]);
    assert!(second.status.success(), "{second:?}");
    let archive2 = fs::read(root.join("dist/demo.love")).expect("demo.love rebuilt");
    assert_eq!(archive1, archive2, ".love archive must be deterministic");

    // Mutate asset: cache must invalidate and update both dist asset and `.love`.
    fs::write(root.join("assets/Levels/StageOne.txt"), "coin=2\n").expect("update asset");
    let third = flick_in(&root, &["build", "--offline"]);
    assert!(third.status.success(), "{third:?}");
    assert_eq!(
        fs::read_to_string(root.join("dist/assets/Levels/StageOne.txt")).expect("updated asset"),
        "coin=2\n"
    );
    let archive3 = fs::read(root.join("dist/demo.love")).expect("demo.love updated");
    assert_ne!(
        archive1, archive3,
        "changing an asset must invalidate cache and rebuild `.love`"
    );
}

#[test]
#[ignore = "requires FLICK_BIN (just test-e2e)"]
fn physics_contact_borrow_cannot_escape_through_storage_or_closures() {
    let (bytes, sha) = lua_component_bytes();
    let love_pkg = love_package_path();
    let config = format!(
        "schema-version = 1\n\
         [project]\nkind = \"app\"\nentry = \"App\"\n\n\
         [dependencies]\nlove = {{ path = \"{love_pkg}\" }}\n\n\
         [build]\nenvironment = \"lua/love\"\n\n\
         [build.backend]\nid = \"flick/lua\"\nversion = \"0.1.0\"\nsha256 = \"{sha}\"\ncomponent = \"backend.wasm\"\n"
    );
    let cases = [
        (
            "love_contact_escape_storage",
            "module App exposing (main)\n\n\
             import Love.Physics as Physics\n\
             import Ref\n\n\
             main : Unit ->{} Unit\n\
             let main () =\n\
               let world = Physics.new_world 0.0 0.0 true\n\
               let leaked = Ref.make None\n\
               Physics.set_begin_contact world (fun _ _ contact ->\n\
                 Ref.set leaked (Some contact)\n\
               )\n",
        ),
        (
            "love_contact_escape_closure",
            "module App exposing (main)\n\n\
             import Love.Physics as Physics\n\
             import Ref\n\n\
             main : Unit ->{} Unit\n\
             let main () =\n\
               let world = Physics.new_world 0.0 0.0 true\n\
               let leaked = Ref.make (fun () -> false)\n\
               Physics.set_begin_contact world (fun _ _ contact ->\n\
                 Ref.set leaked (fun () -> Physics.contact_is_touching contact)\n\
               )\n",
        ),
    ];
    for (name, src) in cases {
        let root = project(name, &[("flick.toml", &config), ("src/App.fl", src)]);
        fs::write(root.join("backend.wasm"), &bytes).expect("component");
        let out = flick_in(&root, &["check", "--diagnostics", "json", "--offline"]);
        assert!(
            !out.status.success(),
            "{name}: escaping Contact borrow must fail typechecking\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
