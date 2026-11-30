//! Direct uncurried worker, direct instance method, and self-tail-loop
//! analysis for `flick/lua` release codegen (#836).
//!
//! - Top-level and local multi-argument functions whose stages before the last
//!   are `Stage::Pure` (and that do not cross sensitive FFI barriers) get an
//!   uncurried worker (`M.f__w(a, b)` / `local function f__w(a, b)`).
//! - Partial-application prefix evaluation and first-stage failure/divergence
//!   are strictly preserved: staged lambdas (`fun x -> let _ = check x; fun y -> ...`)
//!   have top-level `params.len() == 1` and are NEVER merged across statements.
//! - Direct instance methods (`M.<inst>__m_<method>`) are emitted ONLY from
//!   resolved static `Dict::Instance` evidence; dynamic (`Dict::Given`), local,
//!   opened, field, super, and structural dictionaries keep runtime dispatch.

use std::collections::{BTreeMap, BTreeSet};

use flick_backend_support::names::instance;
use flick_backend_support::tail::{self, Calls};
use flick_ir::{Expr, ExprKind, ItemKind, Module, Param, Pat, Program, Stage, Stmt};

/// Worker plan for a top-level multi-argument function in a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerInfo {
    /// Number of uncurried parameters (`>= 2`).
    pub arity: usize,
    /// Field name on the module table `M` (e.g. `add__w`).
    pub worker_field: String,
    /// Whether the curried entry `M.<name>` must still be emitted (exported,
    /// partially applied, or referenced as a first-class value).
    pub needs_curried: bool,
    /// Whether the worker body can be lowered as a flat `while true do` loop
    /// over its self-tail-calls.
    pub self_tail_loop: bool,
}

/// Direct method plan for a resolved canonical instance method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectMethodInfo {
    /// Field name on the instance's module table `M` for the curried method
    /// (or dictionary-taking function when `has_context` is true).
    pub direct_field: String,
    /// Optional uncurried worker field when `has_context == false` and the
    /// method is a pure-prefix lambda of arity `>= 2`.
    pub worker_field: Option<String>,
    /// Uncurried arity when `worker_field.is_some()`.
    pub worker_arity: usize,
    /// Whether the enclosing instance has context dictionaries.
    pub has_context: bool,
}

/// Worker & direct-method tables across a whole program.
#[derive(Debug, Clone, Default)]
pub struct WorkerPlan {
    /// `(module, value_name) -> WorkerInfo`
    pub workers: BTreeMap<(String, String), WorkerInfo>,
    /// `(module, instance_name, method_name) -> DirectMethodInfo`
    pub direct_methods: BTreeMap<(String, String, String), DirectMethodInfo>,
    /// 1-arg top-level self-tail-recursive functions eligible for flat tail loop.
    pub unary_tail_loops: BTreeSet<(String, String)>,
}

/// Stable Lua-safe field name for a top-level direct worker.
pub(crate) fn worker_field_name(name: &str) -> String {
    format!("{name}__w")
}

/// Stable Lua-safe field name for a direct instance method.
pub(crate) fn direct_method_field_name(inst: &str, method: &str) -> String {
    let stem = instance(inst).replace('$', "_");
    format!("__dm_{stem}__{method}")
}

/// Analyzes every module in `program` to compute eligible direct uncurried
/// workers, direct instance methods, and self-tail-loop targets.
pub(crate) fn analyze_workers(
    program: &Program,
    sensitive_values: &BTreeSet<(String, String)>,
    sensitive_foreigns: &BTreeSet<(String, String)>,
) -> WorkerPlan {
    // Count how each `(module, name)` is called across the ENTIRE program so
    // cross-module saturated calls and first-class/partial references are exact.
    let mut call_arities: BTreeMap<(String, String), BTreeMap<usize, usize>> = BTreeMap::new();
    for module in &program.modules {
        for item in &module.items {
            item.each_body(&mut |e| count_global_calls(e, &mut call_arities));
        }
    }

    let mut plan = WorkerPlan::default();
    for module in &program.modules {
        let exported: BTreeSet<&str> = module
            .exports
            .values
            .iter()
            .map(|e| e.name.as_str())
            .chain(module.exports.host.iter().map(|h| h.name.as_str()))
            .collect();

        for item in &module.items {
            match &item.kind {
                ItemKind::Value {
                    name, dicts, body, ..
                } if dicts.is_empty() => {
                    let key = (module.name.clone(), name.clone());
                    if sensitive_values.contains(&key) {
                        continue;
                    }
                    let ExprKind::Lambda {
                        params,
                        body: inner,
                    } = &body.kind
                    else {
                        continue;
                    };
                    if !pure_prefix(params) {
                        continue;
                    }
                    let self_loop = is_self_tail_loop(&module.name, name, params, inner);
                    if params.len() == 1 {
                        if self_loop {
                            plan.unary_tail_loops.insert(key);
                        }
                        continue;
                    }
                    let arity = params.len();
                    let by_arity = call_arities.get(&key);
                    let total_refs: usize = by_arity.map_or(0, |m| m.values().sum());
                    let full_calls: usize =
                        by_arity.and_then(|m| m.get(&arity)).copied().unwrap_or(0);
                    let is_exported = exported.contains(name.as_str());
                    if full_calls == 0 && !is_exported {
                        continue;
                    }
                    // Always keep curried form if exported, or if any non-saturated
                    // reference exists, or if this module has zero calls (entry/test root).
                    let needs_curried = is_exported || total_refs > full_calls || total_refs == 0;
                    plan.workers.insert(
                        key,
                        WorkerInfo {
                            arity,
                            worker_field: worker_field_name(name),
                            needs_curried,
                            self_tail_loop: self_loop,
                        },
                    );
                }
                ItemKind::Instance { info, methods } => {
                    if !instance_supports_direct(
                        module,
                        info,
                        methods,
                        sensitive_foreigns,
                        sensitive_values,
                    ) {
                        continue;
                    }
                    let has_context = !info.context.is_empty();
                    for (method, body) in methods {
                        let direct_field = direct_method_field_name(&info.name, method);
                        let (worker_field, worker_arity) = if !has_context
                            && let ExprKind::Lambda { params, .. } = &body.kind
                            && params.len() >= 2
                            && pure_prefix(params)
                        {
                            (Some(worker_field_name(&direct_field)), params.len())
                        } else {
                            (None, 0)
                        };
                        plan.direct_methods.insert(
                            (module.name.clone(), info.name.clone(), method.clone()),
                            DirectMethodInfo {
                                direct_field,
                                worker_field,
                                worker_arity,
                                has_context,
                            },
                        );
                    }
                }
                _ => {}
            }
        }
    }
    plan
}

/// True when all stages strictly before the last parameter are `Stage::Pure`.
pub(crate) fn pure_prefix(params: &[Param]) -> bool {
    !params.is_empty()
        && params[..params.len() - 1]
            .iter()
            .all(|p| p.stage == Stage::Pure)
}

/// True when an instance may safely expose direct method constants without
/// changing dictionary-construction side effects or crossing sensitive FFI.
fn instance_supports_direct(
    _module: &Module,
    info: &flick_ir::InstanceInfo,
    methods: &[(String, Expr)],
    sensitive_foreigns: &BTreeSet<(String, String)>,
    sensitive_values: &BTreeSet<(String, String)>,
) -> bool {
    if methods.is_empty() {
        return false;
    }
    let context_safe = info.context.is_empty()
        || (info.defaults.is_empty()
            && methods
                .iter()
                .all(|(_, m)| matches!(m.kind, ExprKind::Lambda { .. })));
    if !context_safe {
        return false;
    }
    methods
        .iter()
        .all(|(_, body)| !expr_references_sensitive(body, sensitive_foreigns, sensitive_values))
}

fn expr_references_sensitive(
    e: &Expr,
    sensitive_foreigns: &BTreeSet<(String, String)>,
    sensitive_values: &BTreeSet<(String, String)>,
) -> bool {
    if let ExprKind::Global { module, name, .. } = &e.kind {
        let key = (module.clone(), name.clone());
        if sensitive_foreigns.contains(&key) || sensitive_values.contains(&key) {
            return true;
        }
    }
    if matches!(e.kind, ExprKind::Handle(_)) {
        return true;
    }
    let mut found = false;
    e.each_child(&mut |c| {
        found |= expr_references_sensitive(c, sensitive_foreigns, sensitive_values);
    });
    found
}

/// Counts every left-to-right application spine of a `Global` across `e`.
fn count_global_calls(e: &Expr, out: &mut BTreeMap<(String, String), BTreeMap<usize, usize>>) {
    let mut head = e;
    let mut n = 0;
    while let ExprKind::App {
        func,
        arg_first: false,
        ..
    } = &head.kind
    {
        head = func;
        n += 1;
    }
    if let ExprKind::Global { module, name, .. } = &head.kind {
        *out.entry((module.clone(), name.clone()))
            .or_default()
            .entry(n)
            .or_default() += 1;
        let mut node = e;
        while let ExprKind::App { func, arg, .. } = &node.kind {
            count_global_calls(arg, out);
            node = func;
        }
        return;
    }
    e.each_child(&mut |c| count_global_calls(c, out));
}

/// Checks whether a top-level function is self-tail-recursive with simple
/// `Pat::Bind` parameters that are NEVER captured by any nested closure.
pub(crate) fn is_self_tail_loop(module: &str, name: &str, params: &[Param], body: &Expr) -> bool {
    if !tail::jumpable(params, Calls::Pure) {
        return false;
    }
    if !params.iter().all(|p| matches!(p.pat, Pat::Bind(_))) {
        return false;
    }
    let members = [(tail::target(module, name), params.len())];
    if !tail::has_tail_call(body, &members, Calls::Pure) {
        return false;
    }
    !captures_any_param(body, params)
}

/// Checks whether a local `Stmt::Fun` is self-tail-recursive with `Pat::Bind`
/// parameters not captured by any nested closure.
pub(crate) fn is_local_self_tail_loop(name: &str, params: &[Param], body: &Expr) -> bool {
    if !tail::jumpable(params, Calls::Pure) {
        return false;
    }
    if !params.iter().all(|p| matches!(p.pat, Pat::Bind(_))) {
        return false;
    }
    let target = tail::Target {
        callee: tail::Callee::Local(name.to_owned()),
        dicts: Vec::new(),
    };
    let members = [(target, params.len())];
    if !tail::has_tail_call(body, &members, Calls::Pure) {
        return false;
    }
    !captures_any_param(body, params)
}

/// True when any `Lambda`, `Task`, `Within`, or `Handle` inside `body`
/// references any parameter bound by `params` (mutating loop params in place
/// would then corrupt captured closures!).
pub(crate) fn captures_any_param(body: &Expr, params: &[Param]) -> bool {
    let param_names: BTreeSet<&str> = params
        .iter()
        .filter_map(|p| match &p.pat {
            Pat::Bind(n) => Some(n.as_str()),
            _ => None,
        })
        .collect();
    if param_names.is_empty() {
        return false;
    }
    has_closure_capturing(body, &param_names)
}

fn has_closure_capturing(e: &Expr, names: &BTreeSet<&str>) -> bool {
    match &e.kind {
        ExprKind::Lambda { body, .. }
        | ExprKind::Task(body)
        | ExprKind::Within(_, body)
        | ExprKind::Abstract(_, body) => expr_mentions_any(body, names),
        ExprKind::Handle(_) => true,
        _ => {
            let mut found = false;
            e.each_child(&mut |c| found |= has_closure_capturing(c, names));
            found
        }
    }
}

fn expr_mentions_any(e: &Expr, names: &BTreeSet<&str>) -> bool {
    if let ExprKind::Local(n) | ExprKind::Var(n) = &e.kind
        && names.contains(n.as_str())
    {
        return true;
    }
    if let ExprKind::Block(stmts, res) = &e.kind {
        for stmt in stmts {
            match stmt {
                Stmt::Let { value, .. }
                | Stmt::Var { value, .. }
                | Stmt::Assign(_, value)
                | Stmt::Expr(value)
                | Stmt::Fun { value, .. } => {
                    if expr_mentions_any(value, names) {
                        return true;
                    }
                }
            }
        }
        return expr_mentions_any(res, names);
    }
    let mut found = false;
    e.each_child(&mut |c| found |= expr_mentions_any(c, names));
    found
}
