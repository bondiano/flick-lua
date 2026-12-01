//! The Lua backend: the host profiles of `profiles/`, a `check-target`
//! that refuses what a selected profile cannot run, at the source of the
//! reachable use, and a `generate` that writes the chunks of the pure core
//! of a program ([`emit`]).

mod check;
mod emit;
mod exports;
pub(crate) mod ffi;
mod kernel;
mod observations;
pub(crate) mod opt;
mod optimize;
mod profiles;
mod reach;
mod secrets;
mod session;
mod value_abi;

use flick_backend::{
    Backend, BackendId, BuildRequest, BuildResult, CHECK_TARGET_CAPABILITY, Capability, Descriptor,
    Diagnostic, Environment, Inputs, Launch, LaunchKind, Mode, NamedRange, OptionDescriptor,
    Parameter, Profile, Severity, Span, TagAxis, TargetSupport, Toolchain, ValueKind, Verb,
    VersionRange, command as backend_cmd,
};

use profiles::PROFILES;

#[derive(Default)]
pub struct Lua;

/// A backend error diagnostic with an explicit Flick diagnostic code.
fn diagnostic(code: &str, message: String, span: Option<Span>, notes: Vec<String>) -> Diagnostic {
    Diagnostic {
        code: code.into(),
        severity: Severity::Error,
        message,
        span,
        notes,
    }
}

/// The diagnostic of the backend: `P012`, what a target cannot do.
fn refusal(message: String, span: Option<Span>, notes: Vec<String>) -> Diagnostic {
    diagnostic("P012", message, span, notes)
}

fn option(
    name: &str,
    kind: ValueKind,
    default: &str,
    choices: &[&str],
    help: &str,
) -> OptionDescriptor {
    OptionDescriptor {
        parameter: Parameter {
            name: name.into(),
            kind,
            multiple: false,
            required: false,
            help: help.into(),
        },
        default: Some(default.into()),
        implicit_value: None,
        choices: choices.iter().map(|&c| c.into()).collect(),
        verbs: vec![Verb::Build, Verb::Run, Verb::Dev, Verb::Test, Verb::Inspect],
    }
}

fn multi_option(name: &str, help: &str) -> OptionDescriptor {
    optional_option(
        name,
        ValueKind::Text,
        true,
        &[Verb::Build, Verb::Run, Verb::Dev, Verb::Test, Verb::Inspect],
        help,
    )
}

fn optional_option(
    name: &str,
    kind: ValueKind,
    multiple: bool,
    verbs: &[Verb],
    help: &str,
) -> OptionDescriptor {
    OptionDescriptor {
        parameter: Parameter {
            name: name.into(),
            kind,
            multiple,
            required: false,
            help: help.into(),
        },
        default: None,
        implicit_value: None,
        choices: vec![],
        verbs: verbs.to_vec(),
    }
}

fn lua_options() -> Vec<OptionDescriptor> {
    let mut options = vec![
        option(
            "dialect",
            ValueKind::Text,
            "lua51",
            &["lua51", "luajit"],
            "The Lua dialect: portable Lua 5.1 (`lua51`) or LuaJIT 2.1 (`luajit`).",
        ),
        option(
            "jit",
            ValueKind::Flag,
            "false",
            &[],
            "Allow the LuaJIT `jit` library (needs `dialect = \"luajit\"`).",
        ),
        option(
            "ffi",
            ValueKind::Flag,
            "false",
            &[],
            "Allow the LuaJIT FFI, which keeps Int64 and UInt64 exact (needs `dialect = \"luajit\"`).",
        ),
        // what the build is, as on the other targets: a Lua program
        // is loaded by its host, so it has no launch to run
        option(
            "kind",
            ValueKind::Text,
            "library",
            &["library"],
            "Artifact kind: a host library (library), which World of Warcraft or LÖVE loads and calls.",
        ),
        option(
            "custom-host",
            ValueKind::Flag,
            "false",
            &[],
            "Allow a custom `[host]` environment outside built-in LÖVE/WoW profiles using the selected dialect's VM profile.",
        ),
    ];
    options.extend(wow_options());
    options.extend(love_options());
    options
}

fn wow_options() -> Vec<OptionDescriptor> {
    vec![
        option(
            "addon-name",
            ValueKind::Text,
            "",
            &[],
            "WoW addon folder and `.toc` file stem (defaults to the entry module name on `lua/wow-*`).",
        ),
        option(
            "addon-title",
            ValueKind::Text,
            "",
            &[],
            "WoW `.toc` `## Title:` header (defaults to `addon-name`).",
        ),
        option(
            "addon-notes",
            ValueKind::Text,
            "",
            &[],
            "WoW `.toc` `## Notes:` header.",
        ),
        option(
            "addon-author",
            ValueKind::Text,
            "",
            &[],
            "WoW `.toc` `## Author:` header.",
        ),
        option(
            "addon-version",
            ValueKind::Text,
            "0.1.0",
            &[],
            "WoW `.toc` `## Version:` header.",
        ),
        multi_option(
            "saved-variables",
            "Account-wide WoW `## SavedVariables:` global table names.",
        ),
        multi_option(
            "saved-variables-per-character",
            "Character-scoped WoW `## SavedVariablesPerCharacter:` global table names.",
        ),
        multi_option(
            "dependencies",
            "Required WoW addon dependencies (`## Dependencies:`).",
        ),
        multi_option(
            "optional-deps",
            "Optional WoW addon dependencies (`## OptionalDeps:`).",
        ),
        multi_option(
            "addon-assets",
            "Static WoW addon asset paths (`.xml` files are appended to `.toc`; others are recorded in `## X-Flick-Assets:`).",
        ),
    ]
}

fn love_options() -> Vec<OptionDescriptor> {
    vec![
        option(
            "format",
            ValueKind::Text,
            "chunks",
            &["chunks", "love"],
            "Output layout: raw Lua chunks (chunks) or a LÖVE game bundle with conf.lua, assets, and a deterministic .love archive (love).",
        ),
        optional_option(
            "archive",
            ValueKind::Text,
            false,
            &[Verb::Build, Verb::Inspect],
            "Filename of the deterministic .love archive emitted when `format = \"love\"` (defaults to `<identity>.love`).",
        ),
        optional_option(
            "conf",
            ValueKind::Path,
            false,
            &[Verb::Build, Verb::Inspect],
            "Project-relative custom LÖVE `conf.lua` file copied into the bundle and .love archive.",
        ),
        optional_option(
            "assets",
            ValueKind::Path,
            true,
            &[Verb::Build, Verb::Inspect],
            "Project-relative asset files or directories packaged with exact case-correct paths into the LÖVE bundle and .love archive.",
        ),
        optional_option(
            "title",
            ValueKind::Text,
            false,
            &[Verb::Build, Verb::Inspect],
            "Window title for generated LÖVE `conf.lua`.",
        ),
        optional_option(
            "identity",
            ValueKind::Text,
            false,
            &[Verb::Build, Verb::Inspect],
            "Save-directory identity for generated LÖVE `conf.lua`.",
        ),
        optional_option(
            "width",
            ValueKind::Text,
            false,
            &[Verb::Build, Verb::Inspect],
            "Window width in pixels for generated LÖVE `conf.lua`.",
        ),
        optional_option(
            "height",
            ValueKind::Text,
            false,
            &[Verb::Build, Verb::Inspect],
            "Window height in pixels for generated LÖVE `conf.lua`.",
        ),
        option(
            "resizable",
            ValueKind::Flag,
            "true",
            &[],
            "Whether the window in generated LÖVE `conf.lua` is resizable.",
        ),
        option(
            "headless",
            ValueKind::Flag,
            "false",
            &[],
            "Generate LÖVE `conf.lua` with `t.window = false` for headless execution.",
        ),
    ]
}

impl Backend for Lua {
    fn describe(&self) -> Descriptor {
        let range = |minimum: &str, maximum: &str| VersionRange {
            minimum: minimum.into(),
            maximum_exclusive: maximum.into(),
        };
        Descriptor {
            identity: BackendId {
                id: "flick/lua".into(),
                version: "0.1.0".into(),
            },
            backend_api: range("0.1.0", "0.2.0"),
            ir: range("0.20.0", "0.21.0"),
            language: range("0.2.0", "0.3.0"),
            // every request names the runtime ABI of the compiler and the
            // primitive kernel
            runtime_abis: vec![
                NamedRange {
                    name: "flickrt".into(),
                    versions: range("0.2.0", "0.3.0"),
                },
                NamedRange {
                    name: "flick.kernel".into(),
                    versions: range("0.1.0", "0.2.0"),
                },
            ],
            environments: PROFILES
                .iter()
                .map(|p| Environment {
                    backend: "lua".into(),
                    platform: p.platform.into(),
                })
                .collect(),
            tags: vec!["lua".into()],
            axes: vec![
                TagAxis {
                    name: "dialect".into(),
                    tags: vec!["lua51".into(), "luajit".into()],
                    default: Some("lua51".into()),
                    exclusive: true,
                },
                TagAxis {
                    name: "capabilities".into(),
                    tags: vec!["jit".into(), "ffi".into()],
                    default: None,
                    exclusive: false,
                },
            ],
            profiles: vec![Profile::Debug, Profile::Release],
            modes: vec![Mode::WholeProgram],
            // checks every program, not only one with foreign items
            capabilities: vec![Capability {
                name: CHECK_TARGET_CAPABILITY.into(),
                version: "0.1.0".into(),
            }],
            options: lua_options(),
            launch_runtimes: vec![],
            // the interpreters `flick test` runs a test build on
            host_tools: vec!["lua".into(), "luajit".into()],
            projections: vec![],
            stages_by_class_option: None,
            foreign_extension: None,
            foreign_suffixes: vec![],
            handled_services: vec![],
            foreign_adapters: value_abi::adapters(),
            type_form_attributes: value_abi::type_form_attributes(),
            value_abi: Some(value_abi::table()),
        }
    }

    fn check_target(
        &self,
        request: &BuildRequest,
        _inputs: &mut dyn Inputs,
    ) -> Result<TargetSupport, Vec<Diagnostic>> {
        check::check(request)?;
        Ok(TargetSupport {
            capabilities: vec![],
        })
    }

    fn generate(
        &self,
        request: &BuildRequest,
        inputs: &mut dyn Inputs,
    ) -> Result<BuildResult, Vec<Diagnostic>> {
        let name = format!("lua/{}", request.target.environment.platform);
        if let Some(refused) = unlaunched(request, &name) {
            return Err(vec![refused]);
        }
        let dialect = profiles::dialect(&request.target.tags);
        let runtime = match command(request) {
            Some("test") => Some(interpreter(request, &name, dialect.tag)?),
            _ => None,
        };
        let (mut program, mut reached) = check::check(request)?;
        let release = request.target.profile == Profile::Release;
        let (opt_plan, ir_opt) = if release {
            let (plan, report, _) =
                optimize::optimize_with_cache_plan(&mut program, request, &reached, None);
            reached = reach::walk(&program, request, &mut |_, _| {});
            (Some(plan), Some(report))
        } else {
            (None, None)
        };
        let target = emit::Target {
            name: &name,
            dialect,
            release,
        };
        let suites: Vec<&str> = (request.test_roots.iter())
            .map(|root| root.module.as_str())
            .collect();
        let tests = runtime.is_some().then_some(suites.as_slice());
        let (artifacts, _) = emit::build_with_plan(
            &program,
            request,
            &reached,
            &target,
            tests,
            ir_opt.as_ref(),
            opt_plan,
            false,
            inputs,
        )?;
        let launches = (runtime.into_iter())
            .map(|runtime| Launch {
                name: "test".into(),
                kind: LaunchKind::Test,
                artifact: emit::artifact_id(emit::TEST_ENTRY),
                runtime: Some(runtime),
                runtime_arguments: vec![],
                arguments: vec![],
                environment: vec![],
            })
            .collect();
        Ok(BuildResult {
            artifacts,
            steps: vec![],
            runtime_dependencies: vec![],
            launches,
            diagnostics: vec![],
        })
    }

    fn commands(&self) -> Vec<backend_cmd::Descriptor> {
        ffi::descriptors()
    }

    fn run(
        &self,
        invocation: &backend_cmd::Invocation,
    ) -> Result<backend_cmd::Plan, Vec<backend_cmd::Diagnostic>> {
        ffi::run(invocation)
    }
}

/// The command the build is for, `build`, `run`, `test` or `dev`.
fn command(request: &BuildRequest) -> Option<&str> {
    (request.target.options.iter())
        .find(|o| o.key == "command")
        .map(|o| o.value.as_str())
}

/// The refusal of a command that would run the program: its host runs it.
/// `flick test` runs the tests on a Lua interpreter instead of LÖVE, whose
/// Lua it is; no World of Warcraft client runs here.
fn unlaunched(request: &BuildRequest, target: &str) -> Option<Diagnostic> {
    let command = command(request)?;
    let why = match command {
        "run" | "dev" => {
            "a Lua program runs in its host, World of Warcraft or LÖVE, which loads the chunks \
             `flick build` writes"
        }
        "test" if request.target.environment.platform != "love" => {
            "its tests run on a Lua interpreter as LÖVE's, and no World of Warcraft client runs \
             them here; test on `lua/love`"
        }
        _ => return None,
    };
    Some(refusal(
        format!("`flick {command}` is not available on the {target} target yet: {why}"),
        None,
        vec![],
    ))
}

/// The interpreter a test build runs on: `LuaJIT` 2.1 when the project allows
/// it, otherwise Lua 5.1, which runs the dialect `lua51` only.
fn interpreter(
    request: &BuildRequest,
    target: &str,
    dialect: &str,
) -> Result<Toolchain, Vec<Diagnostic>> {
    let tool = |id: &str| request.toolchains.iter().find(|t| t.id == id);
    let (found, series) = match (tool("luajit"), tool("lua")) {
        (Some(luajit), _) => (luajit, "2.1."),
        (None, Some(lua)) if dialect == "lua51" => (lua, "5.1."),
        _ => {
            let needs = if dialect == "lua51" {
                "`luajit` or `lua`"
            } else {
                "`luajit`"
            };
            return Err(vec![refusal(
                format!(
                    "`flick test` on the {target} target with the dialect `{dialect}` needs {needs} \
                     on PATH, allowed by `[tools]` or `--allow-tool`"
                ),
                None,
                vec![],
            )]);
        }
    };
    if !found.version.starts_with(series) {
        return Err(vec![refusal(
            format!(
                "`flick test` on the {target} target needs `{}` {series}x, the version its \
                 profile pins, not {}",
                found.id, found.version
            ),
            None,
            vec![],
        )]);
    }
    Ok(found.clone())
}

#[cfg(feature = "guest")]
mod guest {
    use flick_backend::bindings::flick::backend::inputs;
    use flick_backend::bindings::{Guest, export_component};
    use flick_backend::command::Dependency;
    use flick_backend::{
        Backend, BuildRequest, BuildResult, Descriptor, Diagnostic, InputError, Inputs,
        OptionValue, Packages, ProjectFile, TargetSupport,
    };

    use super::Lua;

    struct Imports;
    impl Inputs for Imports {
        fn read(&mut self, id: &str) -> Result<Vec<u8>, InputError> {
            inputs::read(id)
        }
    }

    struct Component;
    impl Guest for Component {
        fn describe() -> Descriptor {
            Lua.describe()
        }
        fn check_target(request: BuildRequest) -> Result<TargetSupport, Vec<Diagnostic>> {
            Lua.check_target(&request, &mut Imports)
        }
        fn generate(request: BuildRequest) -> Result<BuildResult, Vec<Diagnostic>> {
            Lua.generate(&request, &mut Imports)
        }
        fn package_files() -> Vec<String> {
            Lua.package_files()
        }
        fn packages(
            files: Vec<ProjectFile>,
            dependencies: Vec<Dependency>,
            options: Vec<OptionValue>,
        ) -> Packages {
            Lua.packages(&files, &dependencies, &options)
        }
    }
    export_component!(Component);
    flick_backend::export_commands!(Component, Lua);
    flick_backend::export_session!(Component, Lua);
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_abi;
#[cfg(test)]
mod tests_alloc;
#[cfg(test)]
mod tests_observations;
#[cfg(test)]
mod tests_opt;
#[cfg(test)]
mod tests_wow;
