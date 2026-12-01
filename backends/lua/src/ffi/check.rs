//! `lua:ffi check`: read-only verification of `Generated.fl`, `ffi-lock.json`,
//! `policy.toml`, and hand-written `reviewed` foreign bindings against their
//! static Lua/Luau/Roblox/LÖVE/`WoW` source definitions.

use std::collections::BTreeMap;

use flick_backend::command::{Diagnostic, File, Span};
use flick_backend::sha256;

use super::check_reviewed::{check_one_reviewed, load_explicit_surfaces, scan_reviewed_bindings};
use super::codegen::{self, GenerateOptions, HEADER_PREFIX};
use super::parse_surface;
use super::surface::{FfiLockfile, InputKind, LuaPolicy, LuaSurface};

/// Parsed header from line 1 of a generated `.fl` module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GeneratedHeader {
    pub source_path: String,
    pub kind: Option<InputKind>,
    pub flavor: Option<String>,
    pub host_package: Option<String>,
    pub select: Option<Vec<String>>,
}

/// Parses `// flick lua:ffi import <source> [--kind k] [--flavor f] [--host-package h] [--select a,b]`.
pub(crate) fn parse_header(text: &str) -> Option<GeneratedHeader> {
    let first = text.lines().next()?.strip_prefix(HEADER_PREFIX)?.trim();
    let mut tokens = first.split_whitespace();
    let source_path = tokens.next()?.to_owned();
    let mut kind = None;
    let mut flavor = None;
    let mut host_package = None;
    let mut select = None;

    while let Some(flag) = tokens.next() {
        match (flag, tokens.next()) {
            ("--kind", Some(v)) => kind = InputKind::parse_flag(v).ok().flatten(),
            ("--flavor", Some(v)) => flavor = Some(v.to_owned()),
            ("--host-package", Some(v)) => host_package = Some(v.to_owned()),
            ("--select", Some(v)) => {
                select = Some(
                    v.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect(),
                );
            }
            _ => {}
        }
    }

    Some(GeneratedHeader {
        source_path,
        kind,
        flavor,
        host_package,
        select,
    })
}

/// Runs `lua:ffi check` across `checked_fl_files` using `inputs` without writing files.
pub(crate) fn run_check(
    checked_fl_files: &[(String, String)],
    inputs: &[File],
    explicit_sources: &[String],
    explicit_policy: Option<&str>,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let mut cached_surfaces: BTreeMap<(String, Option<String>), LuaSurface> = BTreeMap::new();
    let mut reviewed_bindings = Vec::new();

    for (fl_path, fl_text) in checked_fl_files {
        if let Some(header) = parse_header(fl_text) {
            check_generated_file(
                fl_path,
                fl_text,
                &header,
                inputs,
                explicit_sources,
                explicit_policy,
                &mut cached_surfaces,
                &mut diagnostics,
            );
        } else {
            reviewed_bindings.extend(scan_reviewed_bindings(fl_path, fl_text));
        }
    }

    if !reviewed_bindings.is_empty() {
        load_explicit_surfaces(
            explicit_sources,
            inputs,
            &mut cached_surfaces,
            &mut diagnostics,
        );
        for rb in &reviewed_bindings {
            check_one_reviewed(rb, inputs, &mut cached_surfaces, &mut diagnostics);
        }
    }

    diagnostics
}

#[allow(clippy::too_many_arguments)]
fn check_generated_file(
    fl_path: &str,
    fl_text: &str,
    header: &GeneratedHeader,
    inputs: &[File],
    explicit_sources: &[String],
    explicit_policy: Option<&str>,
    cached_surfaces: &mut BTreeMap<(String, Option<String>), LuaSurface>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(src_file) = find_source_input(&header.source_path, explicit_sources, inputs) else {
        diagnostics.push(Diagnostic::error(
            "F008",
            format!(
                "`{fl_path}` was generated from `{}`, which was not found in inputs (pass `--source {}` if outside default directories)",
                header.source_path, header.source_path
            ),
        ));
        return;
    };
    let src_text = String::from_utf8_lossy(&src_file.bytes);
    let key = (src_file.path.clone(), header.flavor.clone());
    if !cached_surfaces.contains_key(&key) {
        match parse_surface(
            &header.source_path,
            &src_text,
            header.kind,
            None,
            header.flavor.as_deref(),
        ) {
            Ok(surface) => {
                cached_surfaces.insert(key.clone(), surface);
            }
            Err(err) => {
                diagnostics.push(super::wire_error(err));
                return;
            }
        }
    }
    let surface = &cached_surfaces[&key];

    let root_dir = generated_root_dir(fl_path, header.host_package.is_some());
    let Some((policy_path, policy, policy_sha)) =
        load_policy_for_check(&root_dir, explicit_policy, inputs, diagnostics)
    else {
        return;
    };

    for export_key in policy.exports.keys() {
        if surface.find(export_key).is_none() {
            diagnostics.push(Diagnostic::error(
                "F008",
                format!(
                    "`{policy_path}` sets a policy for `{export_key}`, which `{}` does not declare",
                    surface.provenance_id()
                ),
            ));
        }
    }

    let module_name = fl_text
        .lines()
        .find_map(|l| l.strip_prefix("module "))
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or("Generated");

    let fresh = codegen::generate(
        surface,
        &policy,
        &GenerateOptions {
            module_name,
            generated_path: fl_path,
            select: header.select.as_deref(),
            host_package: header.host_package.as_deref(),
            policy_sha256: policy_sha,
        },
    );

    for perr in fresh.policy_errors {
        diagnostics.push(super::wire_error(perr));
    }

    if fresh.fl_text != fl_text {
        let mut d = Diagnostic::error(
            "F006",
            format!(
                "`{fl_path}` differs from what `flick lua:ffi import` generates for `{}` now",
                surface.provenance_id()
            ),
        );
        d.span = Some(Span {
            path: fl_path.to_owned(),
            start: 0,
            end: u32::try_from(fl_text.lines().next().map_or(0, str::len)).unwrap_or(0),
        });
        d.help = Some(format!(
            "re-run `flick lua:ffi import {}` to refresh generated bindings",
            header.source_path
        ));
        diagnostics.push(d);
    }

    let lock_path = join_rel(&root_dir, "ffi-lock.json");
    if let Some(lock_file) = inputs.iter().find(|f| f.path == lock_path) {
        check_lockfile(&lock_path, lock_file, &fresh.lockfile, diagnostics);
    }
}

fn load_policy_for_check(
    root_dir: &str,
    explicit_policy: Option<&str>,
    inputs: &[File],
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<(String, LuaPolicy, Option<String>)> {
    let policy_path =
        explicit_policy.map_or_else(|| join_rel(root_dir, "policy.toml"), str::to_owned);
    let Some(pf) = inputs.iter().find(|f| f.path == policy_path) else {
        return Some((policy_path, LuaPolicy::default(), None));
    };
    let ptext = String::from_utf8_lossy(&pf.bytes);
    match LuaPolicy::parse(&policy_path, &ptext) {
        Ok(parsed) => Some((policy_path, parsed, Some(sha256(&pf.bytes)))),
        Err(err) => {
            diagnostics.push(super::wire_error(err));
            None
        }
    }
}

fn check_lockfile(
    lock_path: &str,
    lock_file: &File,
    expected: &FfiLockfile,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let text = String::from_utf8_lossy(&lock_file.bytes);
    let parsed: FfiLockfile = match serde_json::from_str(&text) {
        Ok(l) => l,
        Err(e) => {
            diagnostics.push(Diagnostic::error(
                "F008",
                format!("malformed lockfile `{lock_path}`: {e}"),
            ));
            return;
        }
    };
    if parsed.source_sha256 != expected.source_sha256
        || parsed.policy_sha256 != expected.policy_sha256
        || parsed.provenance != expected.provenance
        || parsed.entries != expected.entries
    {
        let mut d = Diagnostic::error(
            "F006",
            format!(
                "`{lock_path}` provenance or symbol fingerprints are out of date for `{}`",
                expected.provenance
            ),
        );
        d.span = Some(Span {
            path: lock_path.to_owned(),
            start: 0,
            end: 0,
        });
        diagnostics.push(d);
    }
}

fn find_source_input<'a>(
    recorded_path: &str,
    explicit_sources: &[String],
    inputs: &'a [File],
) -> Option<&'a File> {
    if let Some(exact) = inputs.iter().find(|f| f.path == recorded_path) {
        return Some(exact);
    }
    let recorded_base = recorded_path.rsplit('/').next().unwrap_or(recorded_path);
    for exp in explicit_sources {
        if let Some(f) = inputs
            .iter()
            .find(|f| &f.path == exp && f.path.ends_with(recorded_base))
        {
            return Some(f);
        }
    }
    inputs.iter().find(|f| f.path.ends_with(recorded_path))
}

fn generated_root_dir(fl_path: &str, is_host_package: bool) -> String {
    let dir = fl_path.rsplit_once('/').map_or("", |(d, _)| d);
    if !is_host_package {
        return dir.to_owned();
    }
    let mut cur = dir;
    for _ in 0..3 {
        cur = cur.rsplit_once('/').map_or("", |(d, _)| d);
    }
    cur.to_owned()
}

fn join_rel(a: &str, b: &str) -> String {
    if a.is_empty() {
        b.to_owned()
    } else if b.is_empty() {
        a.to_owned()
    } else {
        format!("{a}/{b}")
    }
}
