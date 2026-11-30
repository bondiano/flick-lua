//! World of Warcraft addon packaging: `.toc` generation, option validation,
//! restricted-snippet security guards, and embedded no-debug source-mapped
//! error reporting (`_flick/sourcemap.lua`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use flick_backend::{BuildRequest, Diagnostic};
use flick_ir::{Binding, Foreign};

use super::names::is_identifier;
use super::print::Printed;
use crate::profiles::HostProfile;
use crate::refusal;

/// Embedded source-map and error-rewriter chunk loaded on World of Warcraft
/// profiles without `require`, `loadfile`, `io`, or `debug.getinfo`.
pub(crate) const SOURCEMAP_CHUNK: &str = "_flick/sourcemap.lua";

/// Blizzard restricted-environment / secure-snippet APIs that ordinary
/// generated Flick Lua must never target.
const RESTRICTED_SNIPPET_APIS: &[&str] = &[
    "SecureHandlerExecute",
    "SecureHandlerWrapScript",
    "SecureHandlerUnwrapScript",
    "SecureHandlerSetFrameRef",
    "RegisterStateDriver",
    "UnregisterStateDriver",
    "RegisterAttributeDriver",
    "UnregisterAttributeDriver",
    "RestrictedEnvironment",
];

/// Validated `[target.lua]` World of Warcraft addon metadata and `.toc`
/// configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WowAddonOptions {
    pub addon_name: String,
    pub title: String,
    pub notes: String,
    pub author: String,
    pub version: String,
    pub saved_variables: Vec<String>,
    pub saved_variables_per_character: Vec<String>,
    pub dependencies: Vec<String>,
    pub optional_deps: Vec<String>,
    pub addon_assets: Vec<String>,
}

impl WowAddonOptions {
    /// Path of the generated `.toc` manifest for this addon.
    pub(crate) fn toc_path(&self) -> String {
        format!("{}.toc", self.addon_name)
    }
}

fn opt_last<'a>(request: &'a BuildRequest, key: &str) -> Option<&'a str> {
    let wire = format!("option.{key}");
    request
        .target
        .options
        .iter()
        .rev()
        .find(|o| o.key == wire)
        .map(|o| o.value.as_str())
}

fn opt_all(request: &BuildRequest, key: &str) -> Vec<String> {
    let wire = format!("option.{key}");
    request
        .target
        .options
        .iter()
        .filter(|o| o.key == wire && !o.value.is_empty())
        .map(|o| o.value.clone())
        .collect()
}

fn is_valid_addon_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_single_line(text: &str) -> bool {
    !text.contains('\n') && !text.contains('\r')
}

fn is_safe_asset_path(path: &str) -> bool {
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || !is_single_line(path)
        || path.contains('\\')
    {
        return false;
    }
    path.split('/')
        .all(|seg| !seg.is_empty() && seg != ".." && seg != ".")
}

fn default_addon_name(request: &BuildRequest) -> String {
    let candidate = request.entries.first().map_or_else(
        || "FlickAddon".to_owned(),
        |e| e.symbol.module.replace('.', "_"),
    );
    if is_valid_addon_name(&candidate) {
        candidate
    } else {
        "FlickAddon".to_owned()
    }
}

fn validate_var_list(
    option: &str,
    values: &[String],
    seen_all: &mut BTreeSet<String>,
    errors: &mut Vec<Diagnostic>,
) {
    for name in values {
        if !is_identifier(name) {
            errors.push(refusal(
                format!(
                    "invalid `{option}` global `{name}`: must be a non-reserved Lua 5.1 identifier"
                ),
                None,
                vec![],
            ));
        } else if !seen_all.insert(name.clone()) {
            errors.push(refusal(
                format!(
                    "duplicate `{option}` global `{name}`: each SavedVariables global must be declared once"
                ),
                None,
                vec![],
            ));
        }
    }
}

fn validate_deps_and_assets(
    dependencies: &[String],
    optional_deps: &[String],
    addon_assets: &[String],
    errors: &mut Vec<Diagnostic>,
) {
    for (key, list) in [
        ("dependencies", dependencies),
        ("optional-deps", optional_deps),
    ] {
        for dep in list {
            if !is_valid_addon_name(dep) {
                errors.push(refusal(
                    format!("invalid addon dependency `{dep}` in `{key}`"),
                    None,
                    vec![],
                ));
            }
        }
    }
    for asset in addon_assets {
        if !is_safe_asset_path(asset) {
            errors.push(refusal(
                format!(
                    "invalid `addon-assets` path `{asset}`: must be a clean relative `/` path without `..`"
                ),
                None,
                vec![],
            ));
        }
    }
}

/// Parses and validates World of Warcraft addon options from `request.target.options`.
pub(crate) fn parse_wow_options(
    request: &BuildRequest,
) -> Result<WowAddonOptions, Vec<Diagnostic>> {
    let mut errors = Vec::new();
    let raw_name = opt_last(request, "addon-name").unwrap_or("").trim();
    let addon_name = if raw_name.is_empty() {
        default_addon_name(request)
    } else {
        if !is_valid_addon_name(raw_name) {
            errors.push(refusal(
                format!(
                    "invalid `addon-name` `{raw_name}`: must start with an ASCII letter or `_` \
                     and contain only ASCII letters, digits, `_`, or `-`"
                ),
                None,
                vec![],
            ));
        }
        raw_name.to_owned()
    };

    let raw_title = opt_last(request, "addon-title").unwrap_or("").trim();
    let title = if raw_title.is_empty() {
        addon_name.clone()
    } else {
        raw_title.to_owned()
    };
    let notes = opt_last(request, "addon-notes")
        .unwrap_or("")
        .trim()
        .to_owned();
    let author = opt_last(request, "addon-author")
        .unwrap_or("")
        .trim()
        .to_owned();
    let raw_version = opt_last(request, "addon-version").unwrap_or("0.1.0").trim();
    let version = if raw_version.is_empty() {
        "0.1.0".to_owned()
    } else {
        raw_version.to_owned()
    };

    for (key, value) in [
        ("addon-title", title.as_str()),
        ("addon-notes", notes.as_str()),
        ("addon-author", author.as_str()),
        ("addon-version", version.as_str()),
    ] {
        if !is_single_line(value) {
            errors.push(refusal(
                format!("`{key}` must be a single line without line breaks"),
                None,
                vec![],
            ));
        }
    }

    let saved_variables = opt_all(request, "saved-variables");
    let saved_variables_per_character = opt_all(request, "saved-variables-per-character");
    let mut seen_vars = BTreeSet::new();
    validate_var_list(
        "saved-variables",
        &saved_variables,
        &mut seen_vars,
        &mut errors,
    );
    validate_var_list(
        "saved-variables-per-character",
        &saved_variables_per_character,
        &mut seen_vars,
        &mut errors,
    );

    let dependencies = opt_all(request, "dependencies");
    let optional_deps = opt_all(request, "optional-deps");
    let addon_assets = opt_all(request, "addon-assets");
    validate_deps_and_assets(&dependencies, &optional_deps, &addon_assets, &mut errors);

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(WowAddonOptions {
        addon_name,
        title,
        notes,
        author,
        version,
        saved_variables,
        saved_variables_per_character,
        dependencies,
        optional_deps,
        addon_assets,
    })
}

/// Refuses ordinary Flick foreign bindings that attempt to target World of
/// Warcraft secure restricted-environment snippet APIs.
pub(crate) fn check_restricted_snippet_refusal(foreign: &Foreign, target: &str) -> Option<String> {
    let name = match &foreign.binding {
        Binding::Global { name } => name.as_str(),
        _ => return None,
    };
    let root = name.split('.').next().unwrap_or(name);
    if RESTRICTED_SNIPPET_APIS.contains(&name) || RESTRICTED_SNIPPET_APIS.contains(&root) {
        let what = format!(
            "`{}`",
            foreign.source_name.as_ref().unwrap_or(&foreign.name)
        );
        return Some(format!(
            "{what} targets WoW restricted snippet API `{name}` on {target}: ordinary generated \
             Flick Lua is not accepted as a Blizzard secure restricted snippet"
        ));
    }
    None
}

fn is_xml_asset(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
}

/// Generates the deterministic `.toc` manifest for a World of Warcraft addon build.
pub(crate) fn toc_file(
    opts: &WowAddonOptions,
    profile: &HostProfile,
    lua_chunks: &[String],
) -> String {
    let interface = profile
        .interface
        .expect("WoW profile has interface version");
    let mut out = String::new();
    let _ = writeln!(out, "## Interface: {interface}");
    let _ = writeln!(out, "## Title: {}", opts.title);
    if !opts.notes.is_empty() {
        let _ = writeln!(out, "## Notes: {}", opts.notes);
    }
    if !opts.author.is_empty() {
        let _ = writeln!(out, "## Author: {}", opts.author);
    }
    let _ = writeln!(out, "## Version: {}", opts.version);
    if !opts.saved_variables.is_empty() {
        let _ = writeln!(
            out,
            "## SavedVariables: {}",
            opts.saved_variables.join(", ")
        );
    }
    if !opts.saved_variables_per_character.is_empty() {
        let _ = writeln!(
            out,
            "## SavedVariablesPerCharacter: {}",
            opts.saved_variables_per_character.join(", ")
        );
    }
    if !opts.dependencies.is_empty() {
        let _ = writeln!(out, "## Dependencies: {}", opts.dependencies.join(", "));
    }
    if !opts.optional_deps.is_empty() {
        let _ = writeln!(out, "## OptionalDeps: {}", opts.optional_deps.join(", "));
    }
    let _ = writeln!(out, "## X-Flick-Profile: {}", profile.id);
    let _ = writeln!(out, "## X-Flick-Build: {}", profile.build);
    let non_xml_assets: Vec<&str> = opts
        .addon_assets
        .iter()
        .filter(|a| !is_xml_asset(a))
        .map(String::as_str)
        .collect();
    if !non_xml_assets.is_empty() {
        let _ = writeln!(out, "## X-Flick-Assets: {}", non_xml_assets.join(", "));
    }
    out.push('\n');
    for path in lua_chunks {
        let _ = writeln!(out, "{path}");
    }
    for asset in opts.addon_assets.iter().filter(|a| is_xml_asset(a)) {
        let _ = writeln!(out, "{asset}");
    }
    out
}

fn lua_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Generates `_flick/sourcemap.lua`: embedded chunk->Flick line tables and a
/// pure Lua 5.1 error/traceback mapper that needs no `require`, `loadfile`,
/// `io`, or `debug` library.
pub(crate) fn sourcemap_chunk(
    chunks: &[(String, Printed)],
    request: &BuildRequest,
    addon_name: &str,
) -> String {
    let mut source_indices: BTreeMap<String, usize> = BTreeMap::new();
    let mut source_list: Vec<String> = Vec::new();
    let mut chunk_tables: Vec<(String, Vec<(u32, u64)>)> = Vec::with_capacity(chunks.len());

    for (path, printed) in chunks {
        let mut entries: Vec<(u32, u64)> = Vec::new();
        let mut last_line = 0_u32;
        for &(gen_line, span) in &printed.lines {
            let gen_1 = gen_line + 1;
            if gen_1 == last_line {
                continue;
            }
            let Some(source) = request.sources.get(span.file.index() as usize) else {
                continue;
            };
            let src_idx = if let Some(&idx) = source_indices.get(&source.name) {
                idx
            } else {
                let idx = source_list.len() + 1;
                source_indices.insert(source.name.clone(), idx);
                source_list.push(source.name.clone());
                idx
            };
            let flick_line = source
                .line_starts
                .partition_point(|&start| start <= span.start)
                .saturating_sub(1)
                + 1;
            let packed = (src_idx as u64) * 1_048_576 + (flick_line as u64);
            entries.push((gen_1, packed));
            last_line = gen_1;
        }
        chunk_tables.push((path.clone(), entries));
    }

    let mut keys: Vec<&str> = chunk_tables.iter().map(|(p, _)| p.as_str()).collect();
    keys.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    let mut out = String::new();
    out.push_str("-- Embedded Flick source map for WoW (no require/loadfile/io/debug).\n");
    out.push_str("local addonName, ns = ...\n");
    let _ = writeln!(
        out,
        "local resolved_name = addonName or {}",
        lua_quote(addon_name)
    );
    out.push_str("ns.addon_name = resolved_name\n");
    out.push_str("if ns.k then ns.k.addon_name = resolved_name end\n");
    out.push_str("local gsub, sub, tostring, tonumber, type, rawget = string.gsub, string.sub, tostring, tonumber, type, rawget\n");
    out.push_str("local select, unpack, xpcall = select, unpack, xpcall\n");
    out.push_str("local S = {\n");
    for src in &source_list {
        let _ = writeln!(out, "  {},", lua_quote(src));
    }
    out.push_str("}\n");
    out.push_str("local M = {\n");
    for (path, entries) in &chunk_tables {
        let _ = write!(out, "  [{}] = {{", lua_quote(path));
        for (i, &(gen_line, packed)) in entries.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "[{gen_line}]={packed}");
        }
        out.push_str("},\n");
    }
    out.push_str("}\n");
    out.push_str("local KEYS = {");
    for (i, key) in keys.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&lua_quote(key));
    }
    out.push_str("}\n");
    out.push_str(SOURCEMAP_RUNTIME);
    out
}

const SOURCEMAP_RUNTIME: &str = r##"local function match_chunk(raw_path)
  local norm = gsub(raw_path, "\\", "/")
  if sub(norm, 1, 1) == "@" then
    norm = sub(norm, 2)
  end
  if sub(norm, 1, 3) == "..." then
    norm = sub(norm, 4)
  end
  if M[norm] then
    return norm
  end
  local nlen = #norm
  for i = 1, #KEYS do
    local k = KEYS[i]
    local klen = #k
    if nlen >= klen and sub(norm, nlen - klen + 1) == k then
      if nlen == klen or sub(norm, nlen - klen, nlen - klen) == "/" then
        return k
      end
    end
  end
  return nil
end

local function map_location(raw_path, line_str)
  local key = match_chunk(raw_path)
  if not key then
    return nil
  end
  local line = tonumber(line_str)
  if not line then
    return nil
  end
  local tbl = M[key]
  local packed = tbl[line]
  if not packed then
    for prev = line - 1, 1, -1 do
      if tbl[prev] then
        packed = tbl[prev]
        break
      end
    end
  end
  if not packed then
    return nil
  end
  local flick_line = packed % 1048576
  local src_idx = (packed - flick_line) / 1048576
  local src = S[src_idx]
  if not src then
    return nil
  end
  return src .. ":" .. tostring(flick_line)
end

local SM = {
  addon_name = resolved_name,
  sources = S,
  chunks = M,
  map_location = map_location,
}

function SM.rewrite(text)
  if type(text) ~= "string" then
    text = tostring(text)
  end
  return (gsub(text, "([^%s'\"%(%)%[%]<>]+%.lua):(%d+)", function(p, l)
    return map_location(p, l) or (p .. ":" .. l)
  end))
end

function SM.format_error(err, stack)
  local text = err
  if type(err) == "table" and ns.k and ns.k.rt_defect_text then
    text = ns.k.rt_defect_text(err)
  end
  local head = SM.rewrite(text)
  if type(stack) == "string" and #stack > 0 then
    return head .. "\n" .. SM.rewrite(stack)
  end
  return head
end

function SM.pcall(fn, ...)
  local n = select("#", ...)
  local args = { ... }
  local stack_text = nil
  local ok, res = xpcall(function()
    return fn(unpack(args, 1, n))
  end, function(err)
    local ds = _G and rawget(_G, "debugstack")
    if type(ds) == "function" then
      stack_text = ds(2)
    end
    return err
  end)
  if ok then
    return true, res
  end
  return false, SM.format_error(res, stack_text)
end

ns.__flick_source_map = SM
if ns.k then
  ns.k.source_map = SM
end
"##;
