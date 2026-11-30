//! LÖVE 11.5 game bundling: option validation, early `conf.lua` emission,
//! case-preserving asset copying, entry-invoking `main.lua`, and deterministic
//! `.love` ZIP archive generation.

use std::collections::BTreeMap;
use std::path::Path;

use flick_backend::{Artifact, ArtifactKind, BuildRequest, Diagnostic, InputKind, Inputs};

use super::artifacts::{artifact, artifact_id};
use super::love_zip::{build_archive, validate_entry_path};
use crate::refusal;

const CONF_INPUT_PREFIX: &str = "resource/conf/";
const ASSET_INPUT_PREFIX: &str = "resource/assets/";

const DEFAULT_TITLE: &str = "Flick LÖVE Game";
const DEFAULT_IDENTITY: &str = "flick_game";
const DEFAULT_WIDTH: u32 = 800;
const DEFAULT_HEIGHT: u32 = 600;
const MAX_DIMENSION: u32 = 16_384;

/// Parsed LÖVE bundle settings from `[target.lua]` / CLI options.
#[derive(Debug, Clone)]
pub(crate) struct LoveBundleOptions {
    pub enabled: bool,
    pub archive_name: String,
    pub title: String,
    pub identity: String,
    pub width: u32,
    pub height: u32,
    pub resizable: bool,
    pub headless: bool,
    pub custom_conf: Option<String>,
}

fn option<'a>(request: &'a BuildRequest, key: &str) -> Option<&'a str> {
    let wire = format!("option.{key}");
    request
        .target
        .options
        .iter()
        .rev()
        .find(|o| o.key == wire)
        .map(|o| o.value.as_str())
}

fn has_option(request: &BuildRequest, key: &str) -> bool {
    let wire = format!("option.{key}");
    request.target.options.iter().any(|o| o.key == wire)
}

fn flag(request: &BuildRequest, key: &str, default: bool) -> bool {
    match option(request, key) {
        Some("true") => true,
        Some("false") => false,
        _ => default,
    }
}

fn parse_dim(raw: Option<&str>, key: &str, default: u32) -> Result<u32, Diagnostic> {
    let Some(text) = raw else {
        return Ok(default);
    };
    let parsed: u32 = text.parse().map_err(|_| {
        refusal(
            format!(
                "invalid `[target.lua] {key} = \"{text}\"`: expected a positive integer (1..={MAX_DIMENSION})"
            ),
            None,
            vec![],
        )
    })?;
    if parsed == 0 || parsed > MAX_DIMENSION {
        return Err(refusal(
            format!(
                "invalid `[target.lua] {key} = \"{text}\"`: expected a positive integer (1..={MAX_DIMENSION})"
            ),
            None,
            vec![],
        ));
    }
    Ok(parsed)
}

fn validate_archive_name(name: &str) -> Result<(), Diagnostic> {
    let has_love_ext = Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("love"));
    if name.is_empty()
        || !has_love_ext
        || name == ".love"
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
    {
        return Err(refusal(
            format!(
                "invalid `[target.lua] archive = \"{name}\"`: expected a plain filename ending with `.love` (for example `game.love`)"
            ),
            None,
            vec![],
        ));
    }
    Ok(())
}

/// Validates `[target.lua]` LÖVE packaging options against the selected profile.
pub(crate) fn parse_options(request: &BuildRequest) -> Result<LoveBundleOptions, Vec<Diagnostic>> {
    let platform = request.target.environment.platform.as_str();
    let format = option(request, "format").unwrap_or("chunks");
    let love_only_used = [
        ("archive", has_option(request, "archive")),
        ("conf", has_option(request, "conf")),
        ("assets", has_option(request, "assets")),
        ("title", has_option(request, "title")),
        ("identity", has_option(request, "identity")),
        ("width", has_option(request, "width")),
        ("height", has_option(request, "height")),
        ("headless", flag(request, "headless", false)),
    ];
    let mut errors = Vec::new();
    if platform != "love" {
        if format == "love" {
            errors.push(refusal(
                format!(
                    "`[target.lua] format = \"love\"` is only available on the `lua/love` target, not `lua/{platform}`"
                ),
                None,
                vec![],
            ));
        }
        for (name, used) in love_only_used {
            if used {
                errors.push(refusal(
                    format!(
                        "`[target.lua] {name}` is only available on the `lua/love` target, not `lua/{platform}`"
                    ),
                    None,
                    vec![],
                ));
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
    }

    let enabled = platform == "love" && format == "love";
    let identity = option(request, "identity")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_IDENTITY)
        .to_owned();
    let archive_name =
        option(request, "archive").map_or_else(|| format!("{identity}.love"), str::to_owned);
    if (enabled || has_option(request, "archive"))
        && let Err(err) = validate_archive_name(&archive_name)
    {
        errors.push(err);
    }
    let width = match parse_dim(option(request, "width"), "width", DEFAULT_WIDTH) {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            DEFAULT_WIDTH
        }
    };
    let height = match parse_dim(option(request, "height"), "height", DEFAULT_HEIGHT) {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            DEFAULT_HEIGHT
        }
    };
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(LoveBundleOptions {
        enabled,
        archive_name,
        title: option(request, "title").unwrap_or(DEFAULT_TITLE).to_owned(),
        identity,
        width,
        height,
        resizable: flag(request, "resizable", true),
        headless: flag(request, "headless", false),
        custom_conf: option(request, "conf").map(str::to_owned),
    })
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
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Generates early-initialization `conf.lua` (executed by LÖVE before window,
/// graphics, and audio modules are initialized).
pub(crate) fn generate_conf_lua(opts: &LoveBundleOptions) -> String {
    let identity = lua_quote(&opts.identity);
    if opts.headless {
        return format!(
            "-- Generated by Flick for LÖVE 11.5 (runs before graphics/audio modules initialize).\n\
             function love.conf(t)\n\
             \x20 t.version = \"11.5\"\n\
             \x20 t.identity = {identity}\n\
             \x20 t.window = false\n\
             \x20 t.modules.window = false\n\
             \x20 t.modules.graphics = true\n\
             \x20 t.modules.audio = true\n\
             \x20 t.modules.sound = true\n\
             \x20 t.modules.physics = true\n\
             \x20 t.modules.keyboard = true\n\
             \x20 t.modules.mouse = true\n\
             \x20 t.modules.timer = true\n\
             \x20 t.modules.image = true\n\
             end\n"
        );
    }
    let title = lua_quote(&opts.title);
    let resizable = if opts.resizable { "true" } else { "false" };
    format!(
        "-- Generated by Flick for LÖVE 11.5 (runs before graphics/audio modules initialize).\n\
         function love.conf(t)\n\
         \x20 t.version = \"11.5\"\n\
         \x20 t.identity = {identity}\n\
         \x20 t.window.title = {title}\n\
         \x20 t.window.width = {width}\n\
         \x20 t.window.height = {height}\n\
         \x20 t.window.resizable = {resizable}\n\
         end\n",
        width = opts.width,
        height = opts.height,
    )
}

/// Reads custom `conf.lua` (if supplied via `conf` option) or generates one,
/// copies declared `assets`, validates case-sensitive paths, and appends the
/// deterministic `.love` ZIP archive to `artifacts`.
pub(crate) fn append_bundle_artifacts(
    opts: &LoveBundleOptions,
    request: &BuildRequest,
    inputs: &mut dyn Inputs,
    artifacts: &mut Vec<Artifact>,
) -> Result<(), Vec<Diagnostic>> {
    // 1. Resolve `conf.lua`.
    let conf_text = read_custom_conf(opts, request, inputs)?;
    artifacts.push(artifact("conf.lua".into(), ArtifactKind::Source, conf_text));

    // 2. Collect existing artifact paths (case-insensitive collision table).
    let mut lower_paths: BTreeMap<String, String> = BTreeMap::new();
    for existing in artifacts.iter() {
        let lower = existing.path.to_ascii_lowercase();
        if let Some(prev) = lower_paths.insert(lower, existing.path.clone()) {
            return Err(vec![refusal(
                format!(
                    "LÖVE bundle contains case-colliding paths `{prev}` and `{}`",
                    existing.path
                ),
                None,
                vec![],
            )]);
        }
    }

    // 3. Read declared project assets from `InputKind::Resource` (`resource/assets/<rel>`).
    let mut asset_inputs: Vec<(&str, &str)> = request
        .inputs
        .iter()
        .filter(|i| i.kind == InputKind::Resource)
        .filter_map(|i| {
            let rel = i.id.strip_prefix(ASSET_INPUT_PREFIX)?;
            Some((i.id.as_str(), rel))
        })
        .collect();
    asset_inputs.sort_by(|a, b| a.1.cmp(b.1));

    for (input_id, rel) in asset_inputs {
        if let Err(why) = validate_entry_path(rel) {
            return Err(vec![refusal(why, None, vec![])]);
        }
        let lower = rel.to_ascii_lowercase();
        if let Some(prev) = lower_paths.insert(lower, rel.to_owned()) {
            return Err(vec![refusal(
                format!(
                    "LÖVE asset `{rel}` collides (case-insensitively) with `{prev}`; `.love` archives require case-unique paths"
                ),
                None,
                vec![],
            )]);
        }
        let bytes = inputs.read(input_id).map_err(|e| {
            vec![refusal(
                format!("cannot read declared asset `{rel}`: {e:?}"),
                None,
                vec![],
            )]
        })?;
        artifacts.push(Artifact {
            id: artifact_id(rel),
            path: rel.to_owned(),
            kind: ArtifactKind::Resource,
            bytes,
        });
    }

    // 4. Build deterministic `.love` archive containing every file of the bundle
    //    (root `main.lua`, `conf.lua`, kernel/module chunks, source maps, `chunks.txt`, assets).
    let archive_bytes = build_archive(
        artifacts
            .iter()
            .map(|a| (a.path.as_str(), a.bytes.as_slice())),
    )
    .map_err(|why| vec![refusal(why, None, vec![])])?;

    artifacts.push(Artifact {
        id: artifact_id(&opts.archive_name),
        path: opts.archive_name.clone(),
        kind: ArtifactKind::Resource,
        bytes: archive_bytes,
    });
    Ok(())
}

fn read_custom_conf(
    opts: &LoveBundleOptions,
    request: &BuildRequest,
    inputs: &mut dyn Inputs,
) -> Result<String, Vec<Diagnostic>> {
    if opts.custom_conf.is_none() {
        return Ok(generate_conf_lua(opts));
    }
    let Some(input) = request
        .inputs
        .iter()
        .find(|i| i.kind == InputKind::Resource && i.id.starts_with(CONF_INPUT_PREFIX))
    else {
        return Err(vec![refusal(
            format!(
                "custom LÖVE `conf` file `{}` was not provided in build inputs",
                opts.custom_conf.as_deref().unwrap_or("conf.lua")
            ),
            None,
            vec![],
        )]);
    };
    let bytes = inputs.read(&input.id).map_err(|e| {
        vec![refusal(
            format!("cannot read custom LÖVE `conf` file `{}`: {e:?}", input.id),
            None,
            vec![],
        )]
    })?;
    let text = String::from_utf8(bytes).map_err(|_| {
        vec![refusal(
            "custom LÖVE `conf.lua` must be valid UTF-8".to_owned(),
            None,
            vec![],
        )]
    })?;
    if !text.contains("love.conf") {
        return Err(vec![refusal(
            "custom LÖVE `conf.lua` must define `love.conf(t)` for early configuration before graphics and audio modules initialize".to_owned(),
            None,
            vec![],
        )]);
    }
    Ok(text)
}
