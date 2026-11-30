//! Every `#[ignore]` test in the workspace must carry an explicit reason and
//! be executed by `just test-e2e` (which `just all` and CI invoke).
//!
//! Mirrors `flick/tests/ignored_tests.rs` from `bondiano/flick-lang` so new
//! integration tests under `tests/tests/` or any workspace crate can never be
//! silently skipped in CI.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct IgnoredTest {
    package: String,
    file: String,
    line: usize,
    reason: Option<String>,
    fn_name: String,
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).expect("read directory");
    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.file_name().is_some_and(|n| n == "target") {
            continue;
        }
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn parse_ignore_reason(attr_line: &str) -> Option<String> {
    let rest = attr_line.trim().strip_prefix("#[ignore")?;
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    let reason = rest[..end].trim();
    if reason.is_empty() {
        None
    } else {
        Some(reason.to_owned())
    }
}

fn scan_crate_ignored(root: &Path, member: &str, package: &str) -> Vec<IgnoredTest> {
    let mut rs_files = Vec::new();
    collect_rs_files(&root.join(member), &mut rs_files);
    rs_files.sort();

    let mut found = Vec::new();
    for file in rs_files {
        let content = fs::read_to_string(&file).expect("read .rs file");
        let lines: Vec<&str> = content.lines().collect();
        for (idx, raw) in lines.iter().enumerate() {
            let trimmed = raw.trim();
            if !trimmed.starts_with("#[ignore") {
                continue;
            }
            let reason = parse_ignore_reason(trimmed);
            let fn_name = lines[idx + 1..]
                .iter()
                .find_map(|next| {
                    let next = next.trim();
                    let rest = next
                        .strip_prefix("fn ")
                        .or_else(|| next.strip_prefix("pub fn "))?;
                    Some(
                        rest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .next()
                            .unwrap_or("<unknown>")
                            .to_owned(),
                    )
                })
                .unwrap_or_else(|| "<unknown>".to_owned());
            let rel = file
                .strip_prefix(root)
                .unwrap_or(&file)
                .to_string_lossy()
                .replace('\\', "/");
            found.push(IgnoredTest {
                package: package.to_owned(),
                file: rel,
                line: idx + 1,
                reason,
                fn_name,
            });
        }
    }
    found
}

#[test]
fn every_ignored_test_has_a_reason_and_is_run_by_test_e2e() {
    let root = workspace_root();
    let crates = [
        ("tools/component-build", "flick-component-build"),
        ("backends/lua", "flick-backend-lua"),
        ("tests", "flick-lua-tests"),
    ];
    let mut all = Vec::new();
    for (member, pkg) in crates {
        all.extend(scan_crate_ignored(&root, member, pkg));
    }
    assert!(
        !all.is_empty(),
        "expected integration tests in flick-lua-tests"
    );

    for test in &all {
        assert!(
            test.reason.is_some(),
            "{}:{} (`{}`) uses bare `#[ignore]` without an explanation string",
            test.file,
            test.line,
            test.fn_name
        );
        assert_eq!(
            test.package, "flick-lua-tests",
            "{}:{} (`{}`) is in `{}` which `just test-e2e` does not run with `--ignored`",
            test.file, test.line, test.fn_name, test.package
        );
    }

    let justfile = fs::read_to_string(root.join("justfile")).expect("read justfile");
    for required in [
        "test-e2e",
        "-p flick-lua-tests",
        "--run-ignored only",
        "(test-e2e flick_bin)",
    ] {
        assert!(
            justfile.contains(required),
            "`justfile` is missing required e2e runner anchor `{required}`"
        );
    }
}
