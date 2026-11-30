//! Shared helpers running `FLICK_BIN` (or `flick` on `PATH`) against isolated
//! temporary projects pinned to this repository's `backends/lua/package/component.wasm`.

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[allow(dead_code, reason = "not every test binary uses every helper")]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

pub fn flick_bin() -> String {
    env::var("FLICK_BIN").unwrap_or_else(|_| "flick".to_owned())
}

#[allow(dead_code, reason = "not every test binary uses every helper")]
pub fn flick_in(dir: impl AsRef<Path>, args: &[&str]) -> Output {
    let mut cmd = Command::new(flick_bin());
    cmd.args(args)
        .current_dir(dir)
        .env("FLICK_BACKENDS_PATH", repo_root().join("backends"))
        .env_remove("NO_COLOR");
    cmd.output()
        .unwrap_or_else(|e| panic!("failed to execute `{}`: {e}", flick_bin()))
}

#[allow(dead_code, reason = "used by live REPL integration tests")]
pub fn flick_stdin_in(dir: impl AsRef<Path>, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(flick_bin())
        .args(args)
        .current_dir(dir)
        .env("FLICK_BACKENDS_PATH", repo_root().join("backends"))
        .env_remove("NO_COLOR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn `{}`: {e}", flick_bin()));
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("flick exits")
}

pub fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    for (file, contents) in files {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().expect("a parent")).expect("dir");
        fs::write(path, contents).expect("write");
    }
    dir
}
