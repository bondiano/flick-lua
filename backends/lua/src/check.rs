//! The rules of a Lua profile over a request: the environment names a
//! profile, the dialect and capabilities are the host's, foreign ABI pins
//! match `flick.lua-ffi@0.1.0` (`F014`), Lua adapter words and `@export`
//! declarations fit their signatures, and what the program reaches exists on
//! the host. Target refusals are `P012`; inline syntax errors are `F011`.

use std::collections::BTreeSet;

use flick_backend::{BuildRequest, Diagnostic, ModuleRole, Span};
use flick_backend_support::Known;
use flick_ir::{AdapterArg, Binding, Foreign, ForeignMode, IrType, Lang, Program};

use crate::emit::love_bundle;
use crate::emit::names::is_identifier;
use crate::emit::sync_analysis::SyncAnalysis;
use crate::emit::wow;
use crate::exports;
use crate::kernel::{self, Table};
use crate::observations;
use crate::profiles::{self, HostProfile, PROFILES};
use crate::reach::{self, Fact, Reached};
use crate::secrets::{self, SecretTypes};
use crate::{diagnostic, refusal, value_abi};

struct Rules<'a> {
    profile: &'static HostProfile,
    target: String,
    tags: &'a [String],
    kernel: Table<'static>,
    /// The built-in modules, whose JS globals of the kernel are the Lua
    /// kernel's.
    builtin: BTreeSet<&'a str>,
}

/// Checks `request` against its profile, value-ABI pin, adapters, exports,
/// and what the program reaches.
pub(crate) fn check(request: &BuildRequest) -> Result<(Program, Reached), Vec<Diagnostic>> {
    let mut errors = check_foreign_abis(request);
    let platform = request.target.environment.platform.as_str();
    let Some(profile) = profiles::resolve(request) else {
        let known: Vec<String> = PROFILES
            .iter()
            .map(|p| format!("`lua/{}`", p.platform))
            .collect();
        errors.push(refusal(
            format!(
                "the profile `lua/{platform}` is not available on the lua target; its profiles are {}",
                known.join(", ")
            ),
            None,
            vec![],
        ));
        return Err(errors);
    };
    let rules = Rules {
        profile,
        target: format!("lua/{platform}"),
        tags: &request.target.tags,
        kernel: kernel::table(),
        builtin: (request.modules.iter())
            .filter(|m| m.role == ModuleRole::Builtin)
            .map(|m| m.name.as_str())
            .collect(),
    };
    errors.extend(rules.selection());
    if profile.is_wow()
        && let Err(wow_errors) = wow::parse_wow_options(request)
    {
        errors.extend(wow_errors);
    }
    if let Err(opt_errors) = love_bundle::parse_options(request) {
        errors.extend(opt_errors);
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let program = Program::from_cbor(&request.program)
        .map_err(|e| vec![refusal(e.to_string(), None, vec![])])?;
    let known = Known::of(&program.lang);
    let secrets = SecretTypes::collect_and_validate(&program, &mut errors);
    check_inline_preambles(&program, &mut errors);
    let mut facts = Vec::new();
    let reached = reach::walk(&program, request, &mut |fact, site| {
        if let Fact::Foreign {
            foreign, decl_span, ..
        } = &fact
        {
            check_foreign_details(
                foreign,
                *decl_span,
                rules.profile,
                platform,
                &known,
                &secrets,
                &mut errors,
            );
        }
        facts.push((fact, site));
    });
    let sync = SyncAnalysis::analyze_reached(&program, &rules.kernel, Some(&reached));
    if let Err(export_errors) = exports::validate(&program, request, &sync) {
        errors.extend(export_errors);
    }
    for (fact, site) in &facts {
        let Some(message) = rules.refuse(fact, &sync) else {
            continue;
        };
        if errors.iter().any(|d| d.message == message) {
            continue;
        }
        let span = Span {
            file: site.span.file.index(),
            start: site.span.start,
            end: site.span.end,
        };
        let notes = site
            .via
            .as_ref()
            .map(|via| format!("reached through `{via}`"));
        errors.push(refusal(message, Some(span), notes.into_iter().collect()));
    }
    observations::validate_intrinsic_uses(&program, &reached, &mut errors);
    secrets::check(&program, &reached, &secrets, &mut errors);
    if errors.is_empty() {
        return Ok((program, reached));
    }
    errors.sort_by_key(|d| d.span.as_ref().map(|s| (s.file, s.start, s.end)));
    Err(errors)
}

/// Checks that every foreign binding ABI pin in `request.foreign` matches
/// `flick.lua-ffi@0.1.0`, diagnosing mismatches with `F014` before execution.
fn check_foreign_abis(request: &BuildRequest) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    for binding in &request.foreign {
        if (binding.abi.name.as_str(), binding.abi.version.as_str())
            != (value_abi::ABI_NAME, value_abi::ABI_VERSION)
        {
            errors.push(diagnostic(
                "F014",
                format!(
                    "foreign binding ABI mismatch for `{}` in `{}`: expected `{}@{}`, got `{}@{}`",
                    binding.specifier,
                    binding.module,
                    value_abi::ABI_NAME,
                    value_abi::ABI_VERSION,
                    binding.abi.name,
                    binding.abi.version
                ),
                None,
                vec![],
            ));
        }
    }
    errors
}

fn wire_span(span: flick_ir::Span) -> Span {
    Span {
        file: span.file.index(),
        start: span.start,
        end: span.end,
    }
}

fn check_inline_preambles(program: &Program, errors: &mut Vec<Diagnostic>) {
    for module in &program.modules {
        for preamble in &module.preambles {
            if preamble.code.trim().is_empty() {
                errors.push(diagnostic(
                    "F011",
                    format!(
                        "empty `foreign module inline` Lua preamble in `{}`",
                        module.name
                    ),
                    Some(wire_span(preamble.span)),
                    vec![],
                ));
            }
        }
    }
}

/// Validates Lua-specific adapter words (`this`, `variadic`, `returns`, and
/// reviewed host observations) and inline code on a reached foreign binding at
/// their exact source spans.
fn check_foreign_details(
    foreign: &Foreign,
    decl_span: flick_ir::Span,
    profile: &HostProfile,
    active_platform: &str,
    known: &Known<'_>,
    secrets: &SecretTypes,
    errors: &mut Vec<Diagnostic>,
) {
    if let Binding::Inline(inline) = &foreign.binding
        && inline.code.trim().is_empty()
    {
        errors.push(diagnostic(
            "F011",
            format!("empty `from inline` Lua binding on `{}`", foreign.name),
            Some(wire_span(inline.span)),
            vec![],
        ));
    }
    let ty_parts = foreign.ty.as_deref().map(|ty| ty.fun_stages());
    for word in &foreign.adapter.words {
        check_adapter_word(foreign, word, ty_parts.as_ref(), known, errors);
    }
    observations::validate_foreign(
        foreign,
        decl_span,
        profile,
        active_platform,
        ty_parts.as_ref(),
        secrets,
        errors,
    );
}

type FunStages<'a> = (Vec<(&'a flick_ir::TypeRef, flick_ir::Stage)>, &'a IrType);

fn check_adapter_word(
    foreign: &Foreign,
    word: &flick_ir::BackendAdapter,
    ty_parts: Option<&FunStages<'_>>,
    known: &Known<'_>,
    errors: &mut Vec<Diagnostic>,
) {
    let span = Some(wire_span(word.span));
    let mut push_err = |msg: String| {
        if !errors
            .iter()
            .any(|d| d.message == msg && d.span.as_ref() == span.as_ref())
        {
            errors.push(refusal(msg, span, vec![]));
        }
    };
    match word.name.as_str() {
        "this" | "method" => {
            let label = word.name.as_str();
            if foreign.arity == 0 {
                push_err(format!(
                    "`{label}` requires at least one parameter for the Lua receiver (`self`)"
                ));
            }
            if let Binding::Global { name } = &foreign.binding
                && !is_identifier(name)
            {
                push_err(format!(
                    "`{label}` on a global Lua binding takes a single method identifier, not `{name}`"
                ));
            }
        }
        "yields" => {
            if foreign.mode != ForeignMode::Async {
                push_err("`yields` requires an `{Async}` foreign signature".to_owned());
            }
        }
        "variadic" => {
            if foreign.arity == 0 {
                push_err("`variadic` requires at least one parameter (`List a`)".to_owned());
            } else if let Some((params, _)) = ty_parts
                && let Some((last, _)) = params.get(foreign.arity - 1)
            {
                let is_list = matches!(
                    &***last,
                    IrType::Named { module, name, args }
                        if args.len() == 1 && known.is(Lang::List, module, name)
                );
                if !is_list {
                    push_err(
                        "`variadic` requires the last foreign parameter to have type `List a`"
                            .to_owned(),
                    );
                }
            }
        }
        "returns" => check_returns_word(foreign, word, ty_parts, known, &mut push_err),
        _ => {}
    }
}

fn check_returns_word(
    foreign: &Foreign,
    word: &flick_ir::BackendAdapter,
    ty_parts: Option<&FunStages<'_>>,
    known: &Known<'_>,
    push_err: &mut impl FnMut(String),
) {
    let [AdapterArg::Word(kind)] = word.args.as_slice() else {
        push_err("`returns` expects one of `multi`, `nil_err`, or `ok_err`".to_owned());
        return;
    };
    if foreign.adapter.result.nullable {
        push_err(format!(
            "`returns {kind}` cannot be combined with `nullable`"
        ));
    }
    match kind.as_str() {
        "multi" => {
            if let Some((_, result)) = ty_parts
                && !matches!(&**result, IrType::Tuple(_))
            {
                push_err("`returns multi` requires a tuple return type `(a, b, …)`".to_owned());
            }
        }
        "nil_err" | "ok_err" => {
            if let Some((_, result)) = ty_parts {
                let is_result = matches!(
                    &**result,
                    IrType::Named { module, name, args }
                        if args.len() == 2 && known.is(Lang::Result, module, name)
                );
                if !is_result {
                    push_err(format!(
                        "`returns {kind}` requires a `Result e a` return type"
                    ));
                }
            }
        }
        other => {
            push_err(format!(
                "unknown `returns` convention `{other}`; expected `multi`, `nil_err`, or `ok_err`"
            ));
        }
    }
}

impl Rules<'_> {
    fn has(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t == tag)
    }

    fn dialect(&self) -> &'static str {
        profiles::dialect(self.tags).tag
    }

    /// The dialect and capabilities the environment selects.
    fn selection(&self) -> Vec<Diagnostic> {
        let (profile, target) = (self.profile, &self.target);
        let dialect = self.dialect();
        let mut errors = Vec::new();
        if !profile.dialects.contains(&dialect) {
            errors.push(refusal(
                format!(
                    "the dialect `{dialect}` is not available on the {target} target: {} runs {}",
                    profile.title,
                    profile.dialects.join(", ")
                ),
                None,
                vec![],
            ));
        }
        for capability in ["jit", "ffi"] {
            if !self.has(capability) {
                continue;
            }
            let why = if !profile.luajit {
                format!("{} has no LuaJIT", profile.title)
            } else if dialect != "luajit" {
                "it needs the dialect `luajit`".to_owned()
            } else {
                continue;
            };
            errors.push(refusal(
                format!(
                    "the `{capability}` capability is not available on the {target} target: {why}"
                ),
                None,
                vec![],
            ));
        }
        errors
    }

    /// Why the profile cannot run a reached fact, if it cannot.
    fn refuse(&self, fact: &Fact<'_>, sync: &SyncAnalysis) -> Option<String> {
        match fact {
            Fact::Await(inner) => sync
                .may_suspend_await(inner)
                .then(|| self.suspension("`await`"))
                .flatten(),
            Fact::Foreign {
                module, foreign, ..
            } => self.foreign(module, foreign),
        }
    }

    fn suspension(&self, what: &str) -> Option<String> {
        (!self.profile.suspension).then(|| {
            format!(
                "asynchronous suspension ({what}) is not available on the {} target: code runs to \
                 completion inside each host callback",
                self.target
            )
        })
    }

    fn foreign(&self, module: &str, foreign: &Foreign) -> Option<String> {
        let (profile, target) = (self.profile, &self.target);
        let what = format!(
            "`{module}.{}`",
            foreign.source_name.as_ref().unwrap_or(&foreign.name)
        );
        if foreign.mode == ForeignMode::Async && !profile.suspension {
            return self.suspension(&what);
        }
        if profile.is_wow()
            && let Some(msg) = wow::check_restricted_snippet_refusal(foreign, target)
        {
            return Some(msg);
        }
        match &foreign.binding {
            Binding::Inline(_) => None,
            Binding::Module { from, name } if from.starts_with("flick:") => {
                let row = self.kernel.row(from, name);
                if row.is_some_and(|r| r.implemented) {
                    return None;
                }
                if row.is_some_and(|r| r.suspends) && !profile.suspension {
                    return self.suspension(&what);
                }
                Some(format!(
                    "{what} (foreign `{name}` from `{from}`) is not available on the {target} target \
                     yet: the Lua kernel does not implement it"
                ))
            }
            Binding::Module { from, name } => {
                if !profile.require {
                    Some(format!(
                        "{what} (foreign `{name}` from `{from}`) is not available on the {target} \
                         target: {} has no `require`; an addon loads the files its .toc lists",
                        profile.title
                    ))
                } else if from == "ffi" && !self.has("ffi") {
                    Some(format!(
                        "{what} (foreign `{name}` from `{from}`) needs the `ffi` capability on the \
                         {target} target"
                    ))
                } else {
                    None
                }
            }
            Binding::Global { name }
                if self.builtin.contains(module) && self.kernel.row("global", name).is_some() =>
            {
                let implemented = self
                    .kernel
                    .row("global", name)
                    .is_some_and(|r| r.implemented);
                (!implemented).then(|| {
                    format!(
                        "{what} (the kernel's global `{name}`) is not available on the {target} \
                         target yet: the Lua kernel does not implement it"
                    )
                })
            }
            Binding::Global { .. } if value_abi::is_method_call(&foreign.adapter) => None,
            Binding::Global { name } => {
                let root = name.split('.').next().unwrap_or(name);
                if let Some((_, tag)) = profile.needs.iter().find(|(r, _)| *r == root)
                    && !self.has(tag)
                {
                    Some(format!(
                        "{what} (foreign `{name}` global) needs `{tag}` on the {target} target"
                    ))
                } else if !profile.defines(name) {
                    Some(format!(
                        "{what} (foreign `{name}` global) is not available on the {target} target: \
                         it is not in the API snapshot of {} (the profile `{}`)",
                        profile.title, profile.id
                    ))
                } else {
                    None
                }
            }
        }
    }
}
