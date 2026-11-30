//! Session-scoped reachability and host-profile refusal checks for Lua REPL phrases.
//!
//! Plain Lua REPL sessions run on stock Lua 5.1 or `LuaJIT` 2.1 rather than inside
//! World of Warcraft or LÖVE. Any reached foreign binding outside the selected dialect's API
//! snapshot (including WoW-only and LÖVE-only host globals) is rejected with `P012`
//! naming the missing host environment — never silently falling back.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use flick_backend::{Diagnostic, Span as SourceSpan};
use flick_ir::{
    Binding, Dict, Expr, ExprKind, Foreign, ForeignMode, InstanceInfo, ItemKind, Program, Span,
    default_method,
};

use crate::kernel::{self, Table};
use crate::profiles::{Dialect, PROFILES};
use crate::reach::{Blame, Fact, Reached, Site};
use crate::refusal;

struct PhraseWalker<'p, 'f> {
    program: &'p Program,
    phrase_module: &'p str,
    prior_modules: &'p BTreeSet<&'p str>,
    values: BTreeMap<(&'p str, &'p str), (usize, usize)>,
    instances: BTreeMap<(&'p str, &'p str), (usize, usize)>,
    constructors: BTreeMap<(&'p str, &'p str), (usize, usize)>,
    seen: Reached,
    queue: Vec<(usize, usize, Option<Blame>)>,
    report: &'f mut dyn FnMut(Fact<'p>, Site),
}

struct SessionRules<'a> {
    dialect: &'static Dialect,
    kernel: Table<'static>,
    builtins: &'a BTreeSet<&'a str>,
}

/// Walks reachability starting from all items of `phrase_pos` (skipping already-loaded
/// `prior_modules`) and validates every reached foreign binding against `dialect`.
pub(super) fn check_phrase(
    program: &Program,
    phrase_pos: usize,
    prior_modules: &BTreeSet<&str>,
    builtins: &BTreeSet<&str>,
    dialect: &'static Dialect,
) -> Result<Reached, Vec<Diagnostic>> {
    let rules = SessionRules {
        dialect,
        kernel: kernel::table(),
        builtins,
    };
    let mut errors: Vec<Diagnostic> = Vec::new();
    let reached = walk_phrase(program, phrase_pos, prior_modules, &mut |fact, site| {
        let Some(message) = rules.refuse(&fact) else {
            return;
        };
        if errors.iter().any(|d| d.message == message) {
            return;
        }
        let span = SourceSpan {
            file: site.span.file.index(),
            start: site.span.start,
            end: site.span.end,
        };
        let notes = site.via.map(|via| format!("reached through `{via}`"));
        errors.push(refusal(message, Some(span), notes.into_iter().collect()));
    });
    if errors.is_empty() {
        return Ok(reached);
    }
    errors.sort_by_key(|d| d.span.as_ref().map(|s| (s.file, s.start, s.end)));
    Err(errors)
}

fn walk_phrase<'p>(
    program: &'p Program,
    phrase_pos: usize,
    prior_modules: &'p BTreeSet<&'p str>,
    report: &mut dyn FnMut(Fact<'p>, Site),
) -> Reached {
    let phrase_module = program.modules[phrase_pos].name.as_str();
    let mut w = PhraseWalker {
        program,
        phrase_module,
        prior_modules,
        values: BTreeMap::new(),
        instances: BTreeMap::new(),
        constructors: BTreeMap::new(),
        seen: BTreeMap::new(),
        queue: Vec::new(),
        report,
    };

    for (mi, module) in program.modules.iter().enumerate() {
        let m = module.name.as_str();
        for (ii, item) in module.items.iter().enumerate() {
            match &item.kind {
                ItemKind::Value { name, .. } => {
                    w.values.insert((m, name.as_str()), (mi, ii));
                }
                ItemKind::Foreign(f) => {
                    w.values.insert((m, f.name.as_str()), (mi, ii));
                }
                ItemKind::Destructure { pattern, .. } => {
                    let mut names = Vec::new();
                    pattern.binders(&mut names);
                    for name in names {
                        w.values.insert((m, name), (mi, ii));
                    }
                }
                ItemKind::Instance { info, .. } => {
                    w.instances.insert((m, info.name.as_str()), (mi, ii));
                }
                ItemKind::Constructor(c) => {
                    w.constructors.insert((m, c.name.as_str()), (mi, ii));
                }
                ItemKind::Service { .. } => {}
            }
        }
    }

    // Seed every item in the current phrase module so declarations, types,
    // instances, and foreign declarations are checked and emitted.
    for (ii, item) in program.modules[phrase_pos].items.iter().enumerate() {
        w.enqueue(phrase_pos, ii, None);
        if let ItemKind::Foreign(foreign) = &item.kind {
            w.fact(
                Fact::Foreign {
                    module: phrase_module,
                    foreign,
                    decl_span: item.span,
                },
                item.span,
                None,
            );
        }
    }

    while let Some((mi, ii, blame)) = w.queue.pop() {
        let item = &program.modules[mi].items[ii];
        item.each_body(&mut |body| w.expr(body, blame.as_ref()));
        if let ItemKind::Instance { info, .. } = &item.kind {
            w.instance(info, item.span, blame.as_ref());
        }
    }
    w.seen
}

impl<'p> PhraseWalker<'p, '_> {
    fn enqueue(&mut self, mi: usize, ii: usize, blame: Option<Blame>) {
        if let Entry::Vacant(entry) = self.seen.entry((mi, ii)) {
            entry.insert(blame.clone());
            self.queue.push((mi, ii, blame));
        }
    }

    fn fact(&mut self, fact: Fact<'p>, span: Span, blame: Option<&Blame>) {
        let site = Site {
            span: blame.map_or(span, |b| b.span),
            via: blame.map(|b| b.via.clone()),
        };
        (self.report)(fact, site);
    }

    fn instance(&mut self, info: &'p InstanceInfo, span: Span, blame: Option<&Blame>) {
        let derived = info.derived.iter().flat_map(|(fields, _)| fields);
        let extra = info.defaults.iter().flat_map(|(_, _, extra)| extra);
        for dict in (info.supers.iter().map(|(_, d)| d))
            .chain(derived)
            .chain(extra)
        {
            self.dict(dict, span, blame);
        }
        let (module, class) = &info.class;
        for (name, _, _) in &info.defaults {
            self.global(module, &default_method(class, name), span, blame);
        }
    }

    fn expr(&mut self, e: &'p Expr, blame: Option<&Blame>) {
        match &e.kind {
            ExprKind::Await(inner) => self.fact(Fact::Await(inner), e.span, blame),
            ExprKind::Global { module, name, .. } => self.global(module, name, e.span, blame),
            ExprKind::Con(c) => self.constructor(&c.module, &c.name, e.span, blame),
            ExprKind::Method { dict, .. } => self.dict(dict, e.span, blame),
            ExprKind::Dicts(_, dicts) => {
                for dict in dicts {
                    self.dict(dict, e.span, blame);
                }
            }
            _ => {}
        }
        e.each_child(&mut |child| self.expr(child, blame));
    }

    fn dict(&mut self, dict: &'p Dict, span: Span, blame: Option<&Blame>) {
        match dict {
            Dict::Instance { module, name, args } => {
                if !self.prior_modules.contains(module.as_str())
                    && let Some(&(mi, ii)) = self.instances.get(&(module.as_str(), name.as_str()))
                {
                    self.reach(mi, ii, span, blame, name);
                }
                for arg in args {
                    self.dict(arg, span, blame);
                }
            }
            Dict::Value { module, name } => self.global(module, name, span, blame),
            Dict::Super { dict, .. } => self.dict(dict, span, blame),
            Dict::Structural { fields, .. } => {
                for f in fields {
                    self.dict(f, span, blame);
                }
            }
            Dict::Given(_)
            | Dict::Opened { .. }
            | Dict::Field(_)
            | Dict::Site { .. }
            | Dict::Primitive { .. }
            | Dict::Error => {}
        }
    }

    fn constructor(&mut self, module: &str, name: &str, span: Span, blame: Option<&Blame>) {
        if self.prior_modules.contains(module) {
            return;
        }
        if let Some(&(mi, ii)) = self.constructors.get(&(module, name)) {
            self.reach(mi, ii, span, blame, name);
        }
    }

    fn global(&mut self, module: &str, name: &str, span: Span, blame: Option<&Blame>) {
        if self.prior_modules.contains(module) {
            return;
        }
        let Some(&(mi, ii)) = self.values.get(&(module, name)) else {
            return;
        };
        let target = &self.program.modules[mi];
        if let ItemKind::Foreign(foreign) = &target.items[ii].kind {
            self.fact(
                Fact::Foreign {
                    module: target.name.as_str(),
                    foreign,
                    decl_span: target.items[ii].span,
                },
                span,
                blame,
            );
        }
        self.reach(mi, ii, span, blame, name);
    }

    fn reach(&mut self, mi: usize, ii: usize, span: Span, blame: Option<&Blame>, name: &str) {
        let mod_name = self.program.modules[mi].name.as_str();
        let next_blame = blame.cloned().or_else(|| {
            (mod_name != self.phrase_module).then(|| Blame {
                span,
                via: format!("{mod_name}.{name}"),
            })
        });
        self.enqueue(mi, ii, next_blame);
    }
}

impl SessionRules<'_> {
    fn refuse(&self, fact: &Fact<'_>) -> Option<String> {
        match fact {
            Fact::Await(_) => Some(
                "asynchronous suspension (`await`) is not available in the Lua REPL session"
                    .to_owned(),
            ),
            Fact::Foreign {
                module, foreign, ..
            } => self.foreign(module, foreign),
        }
    }

    fn foreign(&self, module: &str, foreign: &Foreign) -> Option<String> {
        let what = format!(
            "`{module}.{}`",
            foreign.source_name.as_ref().unwrap_or(&foreign.name)
        );
        if foreign.mode == ForeignMode::Async {
            return Some(format!(
                "asynchronous suspension ({what}) is not available in the Lua REPL session"
            ));
        }
        match &foreign.binding {
            Binding::Inline(_) => None,
            Binding::Module { from, name } if from.starts_with("flick:") => {
                let row = self.kernel.row(from, name);
                if row.is_some_and(|r| r.implemented) {
                    return None;
                }
                Some(format!(
                    "{what} (foreign `{name}` from `{from}`) is not available in the Lua REPL \
                     session yet: the Lua kernel does not implement it"
                ))
            }
            Binding::Module { from, name } => {
                if from == "ffi" && self.dialect.tag != "luajit" {
                    Some(format!(
                        "{what} (foreign `{name}` from `{from}`) needs the `luajit` dialect and \
                         `ffi` capability"
                    ))
                } else {
                    None
                }
            }
            Binding::Global { name }
                if self.builtins.contains(module) && self.kernel.row("global", name).is_some() =>
            {
                let implemented = self
                    .kernel
                    .row("global", name)
                    .is_some_and(|r| r.implemented);
                (!implemented).then(|| {
                    format!(
                        "{what} (the kernel's global `{name}`) is not available in the Lua REPL \
                         session yet: the Lua kernel does not implement it"
                    )
                })
            }
            Binding::Global { name } => {
                if self.dialect.defines(name) {
                    return None;
                }
                let host_envs: Vec<String> = PROFILES
                    .iter()
                    .filter(|p| p.defines(name))
                    .map(|p| format!("`lua/{}` ({})", p.platform, p.title))
                    .collect();
                if host_envs.is_empty() {
                    Some(format!(
                        "{what} (foreign `{name}` global) is not available in the Lua REPL \
                         session: it is not defined by {}",
                        self.dialect.title
                    ))
                } else {
                    Some(format!(
                        "{what} (foreign `{name}` global) is not available in the Lua REPL \
                         session: it requires a host environment ({})",
                        host_envs.join(", ")
                    ))
                }
            }
        }
    }
}
