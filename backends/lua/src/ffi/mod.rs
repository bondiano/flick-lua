//! Contributed `lua:ffi import` and `lua:ffi check` commands for `flick/lua`.
//!
//! Parses Luau definitions (`.d.luau`), `LuaLS` stub annotations (`.d.lua` /
//! `.lua`), Roblox API dumps (`.json`), reviewed LÖVE manifests (`.json` /
//! `.toml`), and pinned World of Warcraft snapshots (`api-snapshot.json`)
//! statically as data — never executing Lua or Luau code.

pub(crate) mod check;
mod check_reviewed;
pub(crate) mod codegen;
mod codegen_lower;
mod codegen_types;
pub(crate) mod guard;
pub(crate) mod love_def;
pub(crate) mod luals;
mod luals_sig;
pub(crate) mod luau;
mod luau_sig;
mod policy;
pub(crate) mod roblox_dump;
pub(crate) mod surface;
pub(crate) mod type_expr;
mod type_lex;
mod wow_curated;
pub(crate) mod wow_snap;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_hosts;

use std::path::Path;
use std::slice;

use flick_backend::command::{
    self, Descriptor, Diagnostic, File, Invocation, Parameter, Plan, Span, Style, ValueKind,
};
use flick_backend::sha256;
use serde_json::Value as JsonValue;

use codegen::GenerateOptions;
use guard::reject_if_lua_script;
use surface::{BindingStatus, FfiError, InputKind, LuaPolicy, LuaSurface, module_part};

const GENERATED_FILE: &str = "Generated.fl";
const LOCK_FILE: &str = "ffi-lock.json";
const POLICY_FILE: &str = "policy.toml";

fn parameter(name: &str, kind: ValueKind, multiple: bool, required: bool, help: &str) -> Parameter {
    Parameter {
        name: name.into(),
        kind,
        multiple,
        required,
        help: help.into(),
    }
}

/// Command descriptors contributed by `flick/lua` (`lua:ffi import` and `lua:ffi check`).
pub(crate) fn descriptors() -> Vec<Descriptor> {
    vec![import_descriptor(), check_descriptor()]
}

fn import_descriptor() -> Descriptor {
    Descriptor {
        name: "ffi import".into(),
        summary: "Imports static Luau, LuaLS, Roblox, LÖVE, or WoW API definitions into Flick FFI bindings".into(),
        positionals: vec![parameter(
            "source",
            ValueKind::Path,
            false,
            true,
            "Static API definition file (.d.luau, LuaLS .d.lua/.lua, Roblox API dump .json, LÖVE .json/.toml, or WoW api-snapshot.json)",
        )],
        options: vec![
            parameter(
                "out",
                ValueKind::Path,
                false,
                true,
                "Directory receiving `<Pkg>/Generated.fl` (or `[host]` package when `--host-package` is set)",
            ),
            parameter(
                "kind",
                ValueKind::Text,
                false,
                false,
                "Input format: `auto`, `luau`, `luals`, `roblox-dump`, `love`, or `wow-snapshot`",
            ),
            parameter(
                "name",
                ValueKind::Text,
                false,
                false,
                "Override the generated module/package stem",
            ),
            parameter(
                "flavor",
                ValueKind::Text,
                false,
                false,
                "Client flavor or host profile (`wow-retail`, `wow-forever`, `love-11.5`, `roblox`, `openresty`)",
            ),
            parameter(
                "select",
                ValueKind::Text,
                false,
                false,
                "Import only these comma-separated symbols",
            ),
            parameter(
                "host-package",
                ValueKind::Text,
                false,
                false,
                "Emit a standalone `[host]` library package (`flick.toml`, `src/Host/<Pkg>/Generated.fl`, `ffi-lock.json`) for this host name",
            ),
            parameter(
                "policy",
                ValueKind::Path,
                false,
                false,
                "Explicit `policy.toml` file path",
            ),
        ],
        inputs: vec![
            "$source".into(),
            "$out".into(),
            "$policy".into(),
            "flick.toml".into(),
        ],
        reads: vec![],
        writes: vec!["$out".into()],
        style: Style::Plan,
    }
}

fn check_descriptor() -> Descriptor {
    Descriptor {
        name: "ffi check".into(),
        summary: "Verifies generated and reviewed Lua FFI bindings, provenance pins, and SHA-256 fingerprints without rewriting files".into(),
        positionals: vec![parameter(
            "paths",
            ValueKind::Path,
            true,
            false,
            "Files or directories to check; defaults to the project's source root",
        )],
        options: vec![
            parameter(
                "source",
                ValueKind::Path,
                true,
                false,
                "Explicit static API definition file(s) when located outside default directories",
            ),
            parameter(
                "policy",
                ValueKind::Path,
                false,
                false,
                "Explicit `policy.toml` override path",
            ),
        ],
        inputs: vec![
            "$paths".into(),
            "$sources".into(),
            "$source".into(),
            "$policy".into(),
            "flick.toml".into(),
            LOCK_FILE.into(),
            "api-snapshot.json".into(),
            "defs".into(),
            "ffi".into(),
            "types".into(),
        ],
        reads: vec![],
        writes: vec![],
        style: Style::Plan,
    }
}

/// Executes `lua:ffi import` or `lua:ffi check` synchronously inside the component.
pub(crate) fn run(invocation: &Invocation) -> Result<Plan, Vec<Diagnostic>> {
    match invocation.name.as_str() {
        "ffi import" => run_import(invocation),
        "ffi check" => Ok(run_check(invocation)),
        other => Err(command::unknown(other)),
    }
}

struct ImportLayout {
    generated_path: String,
    lock_path: String,
    manifest_path: Option<String>,
    default_policy_path: String,
    module_name: String,
}

fn resolve_import_layout(
    sources: &str,
    out_dir: &str,
    surface_pkg: &str,
    name_override: Option<&str>,
    host_package: Option<&str>,
) -> Result<ImportLayout, Vec<Diagnostic>> {
    if let Some(host) = host_package {
        let pkg_seg = module_part(name_override.unwrap_or(host));
        return Ok(ImportLayout {
            generated_path: join(out_dir, &format!("src/Host/{pkg_seg}/{GENERATED_FILE}")),
            lock_path: join(out_dir, LOCK_FILE),
            manifest_path: Some(join(out_dir, "flick.toml")),
            default_policy_path: join(out_dir, POLICY_FILE),
            module_name: format!("Host.{pkg_seg}.Generated"),
        });
    }
    let pkg_seg = module_part(name_override.unwrap_or(surface_pkg));
    let dir = join(out_dir, &pkg_seg);
    let prefix = module_prefix(sources, out_dir)?;
    let module_name = [prefix.as_str(), pkg_seg.as_str(), "Generated"]
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(".");
    Ok(ImportLayout {
        generated_path: join(&dir, GENERATED_FILE),
        lock_path: join(&dir, LOCK_FILE),
        manifest_path: None,
        default_policy_path: join(&dir, POLICY_FILE),
        module_name,
    })
}

fn run_import(invocation: &Invocation) -> Result<Plan, Vec<Diagnostic>> {
    let source_path = first_arg(invocation, "source").ok_or_else(|| {
        vec![Diagnostic::error(
            "F008",
            "missing `<source>` definition path".into(),
        )]
    })?;
    let out_dir = first_arg(invocation, "out")
        .ok_or_else(|| vec![Diagnostic::error("F008", "missing `--out <dir>`".into())])?;
    let kind_override = match first_arg(invocation, "kind") {
        Some(raw) => InputKind::parse_flag(raw).map_err(|e| vec![wire_error(e)])?,
        None => None,
    };
    let name_override = first_arg(invocation, "name");
    let flavor_override = first_arg(invocation, "flavor");
    let host_package = first_arg(invocation, "host-package");
    let explicit_policy = first_arg(invocation, "policy");
    let select: Option<Vec<String>> = first_arg(invocation, "select").map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    });

    let src_file = find_input(invocation, source_path).ok_or_else(|| {
        vec![Diagnostic::error(
            "F008",
            format!("cannot read definition file `{source_path}`: file does not exist"),
        )]
    })?;
    let src_text = String::from_utf8_lossy(&src_file.bytes);
    let surface = parse_surface(
        source_path,
        &src_text,
        kind_override,
        name_override,
        flavor_override,
    )
    .map_err(|e| vec![wire_error(e)])?;

    let layout = resolve_import_layout(
        &invocation.sources,
        out_dir,
        &surface.package,
        name_override,
        host_package,
    )?;
    let policy_path = explicit_policy.unwrap_or(&layout.default_policy_path);
    let (policy, policy_sha) =
        load_import_policy(invocation, policy_path, explicit_policy.is_some())?;

    let generated = codegen::generate(
        &surface,
        &policy,
        &GenerateOptions {
            module_name: &layout.module_name,
            generated_path: &layout.generated_path,
            select: select.as_deref(),
            host_package,
            policy_sha256: policy_sha,
        },
    );
    if !generated.policy_errors.is_empty() {
        return Err(generated
            .policy_errors
            .into_iter()
            .map(wire_error)
            .collect());
    }

    let diags =
        collect_import_diagnostics(&surface, &policy, policy_path, &generated, select.is_some());
    Ok(build_import_plan(&surface, &layout, &generated, diags))
}

fn load_import_policy(
    invocation: &Invocation,
    policy_path: &str,
    is_explicit: bool,
) -> Result<(LuaPolicy, Option<String>), Vec<Diagnostic>> {
    match find_input(invocation, policy_path) {
        Some(pf) => {
            let ptext = String::from_utf8_lossy(&pf.bytes);
            let parsed = LuaPolicy::parse(policy_path, &ptext).map_err(|e| vec![wire_error(e)])?;
            Ok((parsed, Some(sha256(&pf.bytes))))
        }
        None if is_explicit => Err(vec![Diagnostic::error(
            "F008",
            format!("explicit policy file `{policy_path}` was not found"),
        )]),
        None => Ok((LuaPolicy::default(), None)),
    }
}

fn collect_import_diagnostics(
    surface: &LuaSurface,
    policy: &LuaPolicy,
    policy_path: &str,
    generated: &codegen::GeneratedOutput,
    has_select: bool,
) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for key in policy.exports.keys() {
        if surface.find(key).is_none() {
            diags.push(Diagnostic::error(
                "F008",
                format!(
                    "`{policy_path}` sets a policy for `{key}`, which `{}` does not declare",
                    surface.provenance_id()
                ),
            ));
        }
    }
    for miss in &generated.missing {
        diags.push(Diagnostic::error(
            "F008",
            format!("`{}` does not declare `{miss}`", surface.provenance_id()),
        ));
    }
    if has_select {
        for entry in generated
            .lockfile
            .entries
            .iter()
            .filter(|e| e.status == BindingStatus::Blocked)
        {
            diags.push(Diagnostic::error(
                "F005",
                format!(
                    "`{}` (`{}`) is blocked: {}",
                    entry.symbol, entry.flick_name, entry.detail
                ),
            ));
        }
    }
    diags
}

fn build_import_plan(
    surface: &LuaSurface,
    layout: &ImportLayout,
    generated: &codegen::GeneratedOutput,
    diags: Vec<Diagnostic>,
) -> Plan {
    let mut lock_json =
        serde_json::to_string_pretty(&generated.lockfile).expect("lockfile serializes");
    lock_json.push('\n');

    let mut plan = Plan::empty();
    if let (Some(mpath), Some(mtext)) = (&layout.manifest_path, generated.host_manifest.as_ref()) {
        plan.files.push(File {
            path: mpath.clone(),
            bytes: mtext.clone().into_bytes(),
            executable: false,
        });
    }
    plan.files.push(File {
        path: layout.generated_path.clone(),
        bytes: generated.fl_text.clone().into_bytes(),
        executable: false,
    });
    plan.files.push(File {
        path: layout.lock_path.clone(),
        bytes: lock_json.into_bytes(),
        executable: false,
    });
    plan.stdout = generated.report(surface).into_bytes();
    plan.diagnostics = diags;
    plan
}

fn run_check(invocation: &Invocation) -> Plan {
    let checked = collect_checked_fl_files(invocation);
    let explicit_sources = arg_values(invocation, "source");
    let explicit_policy = first_arg(invocation, "policy");
    let diagnostics = check::run_check(
        &checked,
        &invocation.inputs,
        explicit_sources,
        explicit_policy,
    );
    let mut plan = Plan::empty();
    plan.diagnostics = diagnostics;
    if plan.diagnostics.is_empty() {
        plan.stdout = format!("checked {} Flick FFI file(s): ok\n", checked.len()).into_bytes();
    }
    plan
}

/// Auto-detects or validates `kind` and parses `text` into a normalized [`LuaSurface`].
pub(crate) fn parse_surface(
    path: &str,
    text: &str,
    kind: Option<InputKind>,
    name_override: Option<&str>,
    flavor_override: Option<&str>,
) -> Result<LuaSurface, FfiError> {
    let resolved_kind = match kind {
        Some(k) => k,
        None => detect_input_kind(path, text)?,
    };
    match resolved_kind {
        InputKind::Luau => luau::parse_luau(path, text, name_override, flavor_override),
        InputKind::LuaLs => luals::parse_luals(path, text, name_override, flavor_override),
        InputKind::RobloxDump => {
            roblox_dump::parse_roblox_dump(path, text, name_override, flavor_override)
        }
        InputKind::Love => {
            love_def::parse_love_definitions(path, text, name_override, flavor_override)
        }
        InputKind::WowSnapshot => {
            wow_snap::parse_wow_snapshot(path, text, name_override, flavor_override)
        }
    }
}

pub(crate) fn detect_input_kind(path: &str, text: &str) -> Result<InputKind, FfiError> {
    let ext = Path::new(path).extension();
    if ext.is_some_and(|e| e.eq_ignore_ascii_case("luau")) {
        return Ok(InputKind::Luau);
    }
    if ext.is_some_and(|e| e.eq_ignore_ascii_case("lua")) {
        return Ok(InputKind::LuaLs);
    }
    if ext.is_some_and(|e| e.eq_ignore_ascii_case("toml")) {
        return Ok(InputKind::Love);
    }
    if ext.is_some_and(|e| e.eq_ignore_ascii_case("json")) {
        let val: JsonValue = serde_json::from_str(text).map_err(|e| {
            if let Some(exec) = reject_if_lua_script(path, text) {
                return exec;
            }
            FfiError::new(format!("invalid JSON in `{path}`: {e}")).at(path, 0, 0)
        })?;
        if let Some(obj) = val.as_object() {
            if obj.contains_key("Classes") && obj.contains_key("Version") {
                return Ok(InputKind::RobloxDump);
            }
            if obj.contains_key("profiles")
                || obj.contains_key("restricted_snippet_policy")
                || obj.get("package").and_then(JsonValue::as_str) == Some("wow")
            {
                return Ok(InputKind::WowSnapshot);
            }
            if obj.contains_key("flavor") || obj.contains_key("bindings") {
                return Ok(InputKind::Love);
            }
        }
        return Err(FfiError::new(format!(
            "cannot infer JSON definition format for `{path}`; pass `--kind roblox-dump`, `--kind love`, or `--kind wow-snapshot`"
        ))
        .at(path, 0, 0));
    }
    if let Some(exec) = reject_if_lua_script(path, text) {
        return Err(exec);
    }
    Err(FfiError::new(format!(
        "unrecognized extension on `{path}`; pass `--kind luau|luals|roblox-dump|love|wow-snapshot`"
    )))
}

pub(crate) fn wire_error(err: FfiError) -> Diagnostic {
    let mut d = Diagnostic::error(err.code, err.message);
    if let (Some(path), Some((start, end))) = (err.path, err.span) {
        d.span = Some(Span { path, start, end });
    }
    d.help = err.help;
    d
}

fn collect_checked_fl_files(invocation: &Invocation) -> Vec<(String, String)> {
    let paths = arg_values(invocation, "paths");
    let roots: &[String] = if paths.is_empty() {
        slice::from_ref(&invocation.sources)
    } else {
        paths
    };
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for root in roots {
        for f in &invocation.inputs {
            let under = root.is_empty()
                || f.path == *root
                || f.path
                    .strip_prefix(root.as_str())
                    .is_some_and(|r| r.starts_with('/'));
            if under
                && Path::new(&f.path).extension().is_some_and(|e| e == "fl")
                && !seen.contains(&f.path)
            {
                seen.push(f.path.clone());
                out.push((
                    f.path.clone(),
                    String::from_utf8_lossy(&f.bytes).into_owned(),
                ));
            }
        }
    }
    out
}

fn module_prefix(sources: &str, dir: &str) -> Result<String, Vec<Diagnostic>> {
    let relative = if sources.is_empty() {
        Some(dir)
    } else if dir == sources {
        Some("")
    } else {
        dir.strip_prefix(sources).and_then(|r| r.strip_prefix('/'))
    };
    let Some(relative) = relative else {
        return Ok(String::new());
    };
    if relative.is_empty() {
        return Ok(String::new());
    }
    let dotted = relative.replace('/', ".");
    let valid_part = |part: &str| {
        let mut chars = part.chars();
        chars.next().is_some_and(|c| c.is_ascii_uppercase())
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    if !dotted.split('.').all(valid_part) {
        return Err(vec![Diagnostic::error(
            "F008",
            format!(
                "`{dir}` is not a valid Flick module directory under `{sources}`: each path segment must start with an ASCII uppercase letter"
            ),
        )]);
    }
    Ok(dotted)
}

fn arg_values<'a>(invocation: &'a Invocation, name: &str) -> &'a [String] {
    invocation
        .arguments
        .iter()
        .find(|a| a.name == name)
        .map_or(&[], |a| a.values.as_slice())
}

fn first_arg<'a>(invocation: &'a Invocation, name: &str) -> Option<&'a str> {
    arg_values(invocation, name).first().map(String::as_str)
}

fn find_input<'a>(invocation: &'a Invocation, path: &str) -> Option<&'a File> {
    invocation.inputs.iter().find(|f| f.path == path)
}

fn join(a: &str, b: &str) -> String {
    if a.is_empty() {
        b.to_owned()
    } else if b.is_empty() {
        a.to_owned()
    } else {
        format!("{a}/{b}")
    }
}
