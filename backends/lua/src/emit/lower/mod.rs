//! The pure core of the IR as structured Lua.
//!
//! An IR expression becomes a Lua expression; what needs statements (a
//! `match`, an `if`, a block) is lowered into the statements of the block
//! being built before it, and earlier operands are first moved into locals,
//! so that evaluation stays left to right. Lua 5.1 and `LuaJIT` evaluate the
//! operands of an operator, the arguments of a call and the items of a
//! table constructor left to right, which the lowering relies on.
//!
//! Values: Unit is `true`, so no value is `nil` and a table never has a hole.
//! A tuple or list is a table of its items from 1, a record a table of its
//! labels. A tagged constructor's value is a table `{_tag = tag, …}` of its
//! fields from 1, then the dictionaries it holds; an unboxed or untagged
//! one is its field, an enum constructor its literal. An instance is a
//! table of its methods; its superclasses (`$Class`) and the methods it
//! takes from defaults are computed at each read, as the JS target's getters
//! are. A module's top-level values are fields of its table: `M` for the
//! module being lowered, `ns[name]` for another. These are private to the
//! generated code; values crossing to the host need the value ABI.
//!
//! Only what Lua computes exactly as Flick does is lowered. Effects,
//! non-pure stages, foreign functions and the operators whose numeric or
//! string semantics belong to the Lua kernel are refused with `P012` at
//! their source; nothing is ever approximated or stubbed.

mod data;
mod decide;
mod each;
mod exports;
mod expr;
mod foreign;
mod foreign_abi;
mod foreign_call;
mod foreign_conv;
mod generator;
mod items;
mod lang;
mod ops;
mod pattern;
mod runtime;
mod stmt;

pub(crate) use generator::GenTarget;

use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use flick_backend_support::{Known, reach};
use flick_ir::{Constructor, Expr as IrExpr, ItemKind, Program, Span, TypeDecl};

use super::ast::{BinOp, Block, Expr, ExprKind, Field, LastKind, Name, Stmt, StmtKind, UnOp};
use super::cost::bridge;
use super::names::{KERNEL, MODULE, NAMESPACE, Namer};
use super::sync_analysis::SyncAnalysis;
use super::{Refusal, Target};
use crate::kernel::{self, Table};
use crate::observations::LuaObservations;
use crate::opt;
use crate::opt::lower_scalar::OptLowerState;
use crate::profiles::{Dialect, HostProfile};

/// Where the value of an expression goes.
#[derive(Debug, Clone)]
pub(crate) enum Dest {
    /// Returned from the function: the expression is in tail position.
    Return,
    /// Assigned to a local declared before.
    Into(Name),
    /// Nowhere: the expression runs for its effects.
    Drop,
}

/// Lowers the items of a program, one top-level definition at a time.
pub(crate) struct Lowering<'p> {
    program: &'p Program,
    target: &'p str,
    dialect: &'static Dialect,
    pub(crate) release: bool,
    known: Known<'p>,
    /// Every top-level value, foreign function or service by module and name.
    items: BTreeMap<(&'p str, &'p str), &'p ItemKind>,
    /// Every constructor by module and name.
    constructors: BTreeMap<(&'p str, &'p str), &'p Constructor>,
    /// Every type declaration by module and name.
    types: BTreeMap<(&'p str, &'p str), &'p TypeDecl>,
    /// The package of each module, which its constructors' tags name.
    packages: BTreeMap<&'p str, Option<&'p str>>,
    /// The first name of each global path a foreign function binds, which
    /// no local may shadow.
    hosts: BTreeSet<&'p str>,
    /// Chunk-level captured local aliases permitted ONLY for explicitly
    /// annotated `lookup snapshot` / release `lookup stable` bindings.
    stable_aliases: BTreeMap<(&'p str, &'p str), Name>,
    /// What the Lua kernel implements.
    kernel: Table<'static>,
    /// Whole-program synchronous/control analysis for proved-sync lowering.
    sync: SyncAnalysis,
    /// The built-in modules, whose JS globals of the kernel are the Lua
    /// kernel's.
    builtin: &'p BTreeSet<&'p str>,
    /// The module of the item being lowered.
    pub(crate) module: &'p str,
    /// Release optimization, scalarization, tail-loop, and hoisting state.
    pub(crate) opt: OptLowerState,
    pub(crate) names: Namer,
    /// The locals a `Stmt::Var` declared: reads of them are not stable.
    pub(crate) vars: BTreeSet<String>,
    /// The dictionaries in scope, as `Dict::Given` names them.
    givens: Vec<(String, Name)>,
    /// The block being built.
    pub(crate) block: Block,
    /// How many functions the code being lowered is inside.
    pub(crate) functions: usize,
    refusals: Vec<Refusal>,
}

impl<'p> Lowering<'p> {
    pub(crate) fn new(
        program: &'p Program,
        target: &Target<'p>,
        builtin: &'p BTreeSet<&'p str>,
    ) -> Lowering<'p> {
        let sync = SyncAnalysis::analyze_reached(program, &kernel::table(), None);
        Self::with_sync(program, target, builtin, sync)
    }

    pub(crate) fn with_sync(
        program: &'p Program,
        target: &Target<'p>,
        builtin: &'p BTreeSet<&'p str>,
        sync: SyncAnalysis,
    ) -> Lowering<'p> {
        Self::with_sync_and_plan(program, target, builtin, sync, None, None)
    }

    pub(crate) fn with_sync_and_plan(
        program: &'p Program,
        target: &Target<'p>,
        builtin: &'p BTreeSet<&'p str>,
        sync: SyncAnalysis,
        profile: Option<&'static HostProfile>,
        precomputed_plan: Option<opt::LuaOptPlan>,
    ) -> Lowering<'p> {
        let mut items = BTreeMap::new();
        let mut constructors = BTreeMap::new();
        let mut types = BTreeMap::new();
        let mut packages = BTreeMap::new();
        let mut hosts = BTreeSet::new();
        for module in &program.modules {
            let m = module.name.as_str();
            packages.insert(m, module.package.as_deref());
            for decl in &module.types {
                types.insert((m, decl.name.as_str()), decl);
            }
            for item in &module.items {
                match &item.kind {
                    ItemKind::Value { name, .. } | ItemKind::Service { name, .. } => {
                        items.insert((m, name.as_str()), &item.kind);
                    }
                    ItemKind::Foreign(f) => {
                        items.insert((m, f.name.as_str()), &item.kind);
                        if f.catch.is_some() && LuaObservations::parse(f).is_caller_sensitive() {
                            hosts.insert("pcall");
                        }
                        match &f.binding {
                            flick_ir::Binding::Global { name } if !f.adapter.has_word("this") => {
                                hosts.insert(name.split('.').next().unwrap_or(name));
                            }
                            flick_ir::Binding::Module { from, .. }
                                if !from.starts_with("flick:") =>
                            {
                                hosts.insert("require");
                            }
                            _ => {}
                        }
                    }
                    ItemKind::Constructor(c) => {
                        constructors.insert((m, c.name.as_str()), c);
                    }
                    ItemKind::Destructure { .. } | ItemKind::Instance { .. } => {}
                }
            }
        }
        let kernel = kernel::table();
        let plan = if let Some(plan) = precomputed_plan {
            plan
        } else if target.release {
            bridge::analyze_for_target(program, builtin, target.dialect, profile)
        } else {
            opt::LuaOptPlan::default()
        };
        Lowering {
            program,
            target: target.name,
            dialect: target.dialect,
            release: target.release,
            known: Known::of(&program.lang),
            items,
            constructors,
            types,
            packages,
            hosts,
            stable_aliases: BTreeMap::new(),
            kernel,
            sync,
            builtin,
            module: "",
            opt: OptLowerState {
                plan,
                ..OptLowerState::default()
            },
            names: Namer::new(),
            vars: BTreeSet::new(),
            givens: Vec::new(),
            block: Block::default(),
            functions: 0,
            refusals: Vec::new(),
        }
    }

    /// Emits chunk-level captured local aliases (`local _alias = Host.fn`) ONLY
    /// for explicitly annotated `lookup snapshot` / release `lookup stable`
    /// bindings reached by `order` in `module`. Dynamic and unannotated host
    /// bindings are never captured.
    pub(crate) fn module_aliases(
        &mut self,
        module: usize,
        order: &[usize],
        span: Span,
    ) -> Vec<Stmt> {
        self.stable_aliases.clear();
        let m = &self.program.modules[module];
        let mut needed: BTreeSet<(String, String)> = BTreeSet::new();
        for &i in order {
            let item = &m.items[i];
            if let ItemKind::Foreign(f) = &item.kind {
                needed.insert((m.name.clone(), f.name.clone()));
            }
            let mut used = Vec::new();
            reach::uses(item, &mut used);
            for (um, un) in used {
                needed.insert((um, un));
            }
        }
        let mut namer = Namer::new();
        for host in &self.hosts {
            namer.reserve(host);
        }
        let mut stmts = Vec::new();
        for (&key, &kind) in &self.items {
            let ItemKind::Foreign(f) = kind else {
                continue;
            };
            if !needed.contains(&(key.0.to_owned(), key.1.to_owned())) {
                continue;
            }
            let obs = LuaObservations::parse(f);
            if !obs.permits_captured_alias(f, self.release) {
                continue;
            }
            let flick_ir::Binding::Global { name } = &f.binding else {
                continue;
            };
            let path: Vec<&str> = name.split('.').collect();
            if !path.iter().all(|s| super::names::is_identifier(s))
                || [MODULE, NAMESPACE, KERNEL, "_"].contains(&path[0])
            {
                continue;
            }
            let alias = namer.fresh(&format!("alias_{}", f.name));
            let mut expr = Expr::name(&Name::new(path[0].to_owned()), span);
            for seg in &path[1..] {
                expr = expr.field(seg);
            }
            stmts.push(Stmt::new(StmtKind::Local(alias.clone(), Some(expr)), span));
            self.stable_aliases.insert(key, alias);
        }
        stmts
    }

    /// The active release optimization plan computed for this lowering pass.
    pub(crate) fn opt_plan(&self) -> &opt::LuaOptPlan {
        &self.opt.plan
    }

    /// Disables `#837` local scalarization and loop closure hoisting for one
    /// `(module, item)` after `#838` detects local/register limit pressure.
    pub(crate) fn disable_item_scalarization(&mut self, module: &str, item: &str) {
        self.opt
            .plan
            .scalarize
            .locals
            .retain(|(m, i, _), _| !(m == module && i == item));
        self.opt
            .plan
            .scalarize
            .hoisted_closures
            .retain(|(m, i, _)| !(m == module && i == item));
    }

    /// The statements that define item `item` of module `module`.
    pub(crate) fn item(&mut self, module: usize, item: usize) -> Vec<Stmt> {
        let program = self.program;
        let m = &program.modules[module];
        self.module = &m.name;
        self.names = Namer::new();
        for host in &self.hosts {
            self.names.reserve(host);
        }
        for alias in self.stable_aliases.values() {
            self.names.reserve(alias.as_str());
        }
        let item_name = match &m.items[item].kind {
            ItemKind::Value { name, .. } => name.clone(),
            _ => String::new(),
        };
        self.vars.clear();
        self.givens.clear();
        self.opt.reset_item(item_name);
        self.functions = 0;
        let stmts = self.within(|g| g.item_kind(&m.items[item].kind, m.items[item].span));
        stmts.stmts
    }

    /// What was refused so far, in the order found, each once.
    pub(crate) fn refusals(&self) -> &[Refusal] {
        &self.refusals
    }

    /// Refuses what the target cannot run, at `span`; the placeholder the
    /// lowering goes on with, so that one run reports every refusal.
    pub(crate) fn refuse(&mut self, span: Span, message: String) -> Expr {
        if !self
            .refusals
            .iter()
            .any(|r| r.span == span && r.message == message)
        {
            self.refusals.push(Refusal { message, span });
        }
        Expr::new(ExprKind::Nil, span)
    }

    /// Refuses `what`, which the target does not have yet because of `why`.
    pub(crate) fn unsupported(&mut self, span: Span, what: &str, why: &str) -> Expr {
        let message = format!(
            "{what} is not available on the {} target yet: {why}",
            self.target
        );
        self.refuse(span, message)
    }

    /// The statements `f` lowers, in a block of their own.
    pub(crate) fn within(&mut self, f: impl FnOnce(&mut Self)) -> Block {
        let saved = mem::take(&mut self.block);
        f(self);
        mem::replace(&mut self.block, saved)
    }

    /// The statements and value `f` lowers, in a block of their own.
    fn within_value(&mut self, f: impl FnOnce(&mut Self) -> Expr) -> (Block, Expr) {
        let saved = mem::take(&mut self.block);
        let value = f(self);
        (mem::replace(&mut self.block, saved), value)
    }

    /// A function body: what `f` lowers inside one more function.
    fn function_body(&mut self, f: impl FnOnce(&mut Self)) -> Block {
        let saved = (
            self.opt.tail_loop.take(),
            self.opt.mr_return.take(),
            self.opt.scalar_dest.take(),
            self.opt.gen_target.take(),
        );
        self.functions += 1;
        let body = self.within(f);
        self.functions -= 1;
        (
            self.opt.tail_loop,
            self.opt.mr_return,
            self.opt.scalar_dest,
            self.opt.gen_target,
        ) = saved;
        body
    }

    pub(crate) fn push(&mut self, kind: StmtKind, span: Span) {
        self.block.push(Stmt::new(kind, span));
    }

    /// The statements of `block`, and what ends it, in the current block.
    fn inline(&mut self, block: Block) {
        self.block.append(block);
    }

    /// A local holding `value`.
    pub(crate) fn local(&mut self, hint: &str, value: Expr) -> Name {
        let name = self.names.fresh(hint);
        let span = value.span;
        self.push(StmtKind::Local(name.clone(), Some(value)), span);
        name
    }

    /// `value` as a name the code can read again: itself when it is a
    /// local that does not change, otherwise a new local holding it.
    pub(crate) fn subject(&mut self, value: Expr) -> Name {
        match &value.kind {
            ExprKind::Name(name) if !self.vars.contains(name.as_str()) => name.clone(),
            _ => self.local("v", value),
        }
    }

    /// Whether evaluating `e` later gives what evaluating it now does: it
    /// reads no mutable variable, no host global, no potentially metamethod-
    /// observable table index (`__index`) or operator (`__eq`/`__lt`/etc.),
    /// and calls nothing.
    fn stable(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Nil
            | ExprKind::Bool(_)
            | ExprKind::Number(_)
            | ExprKind::Str(_)
            | ExprKind::Function(_) => true,
            ExprKind::Name(name) => {
                !self.vars.contains(name.as_str()) && !self.hosts.contains(name.as_str())
            }
            ExprKind::Index(object, key) => {
                is_internal_table(object) && self.stable(object) && self.stable(key)
            }
            ExprKind::Binary(BinOp::And | BinOp::Or, l, r) => self.stable(l) && self.stable(r),
            ExprKind::Unary(UnOp::Not, inner) => self.stable(inner),
            ExprKind::Table(fields) => fields.iter().all(|f| match f {
                Field::Item(v) => self.stable(v),
                Field::Pair(k, v) => self.stable(k) && self.stable(v),
            }),
            ExprKind::Binary(..)
            | ExprKind::Unary(..)
            | ExprKind::Call(..)
            | ExprKind::Method(..)
            | ExprKind::Spread(_)
            | ExprKind::Raw(_) => false,
        }
    }

    /// `exprs`, evaluated in order: an operand whose code needs statements
    /// moves the operands before it into locals first.
    pub(crate) fn ordered(&mut self, exprs: &[&IrExpr]) -> Vec<Expr> {
        let mut out: Vec<Expr> = Vec::with_capacity(exprs.len());
        for e in exprs {
            let mark = self.block.stmts.len();
            let value = self.expr(e);
            if self.block.stmts.len() > mark {
                let mut spills = Vec::new();
                for prev in &mut out {
                    if !self.stable(prev) {
                        let name = self.names.fresh("t");
                        let span = prev.span;
                        let held = mem::replace(prev, Expr::name(&name, span));
                        spills.push(Stmt::new(StmtKind::Local(name, Some(held)), span));
                    }
                }
                self.block.stmts.splice(mark..mark, spills);
            }
            out.push(value);
        }
        out
    }

    /// Delivers `value` to `dest`.
    fn deliver(&mut self, value: Expr, dest: &Dest) {
        let span = value.span;
        match dest {
            Dest::Return => self.block.end(LastKind::Return(value), span),
            Dest::Into(name) => {
                if let Some((sentinel, slots)) = self.opt.scalar_dest.clone()
                    && sentinel == *name
                {
                    self.deliver_scalar_from_value(value, &slots);
                } else {
                    self.push(StmtKind::Assign(Expr::name(name, span), value), span);
                }
            }
            Dest::Drop => self.drop_value(value),
        }
    }

    /// Runs `value` for its effects: a call as a statement, a value that
    /// calls nothing not at all, anything else in a local of its own scope.
    fn drop_value(&mut self, value: Expr) {
        let span = value.span;
        if matches!(value.kind, ExprKind::Call(..)) {
            self.push(StmtKind::Call(value), span);
        } else if !self.stable(&value) {
            let name = Namer::unused();
            let mut block = Block::default();
            block.push(Stmt::new(StmtKind::Local(name, Some(value)), span));
            self.push(StmtKind::Do(block), span);
        }
    }

    /// The table of `module`'s top-level values.
    pub(crate) fn table(&self, module: &str, span: Span) -> Expr {
        if module == self.module {
            Expr::name(&Name::new(MODULE.to_owned()), span)
        } else {
            Expr::name(&Name::new(NAMESPACE.to_owned()), span).index(Expr::str(module, span))
        }
    }

    /// Unit, as a value.
    fn unit(span: Span) -> Expr {
        Expr::new(ExprKind::Bool(true), span)
    }
}

/// True when `e` indexes only Flick's own private tables (`M`, `ns`, `K`),
/// which never carry host `__index` metamethods.
fn is_internal_table(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Name(n) => matches!(n.as_str(), MODULE | NAMESPACE | KERNEL),
        ExprKind::Index(obj, _) => is_internal_table(obj),
        _ => false,
    }
}
