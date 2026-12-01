//! Reviewed host-binding observations for `flick/lua`:
//! snapshot/dynamic lookup, metamethod observability, callback reentrancy,
//! caller/security context (`caller sensitive` / `caller intrinsic` /
//! `caller restricted_snippet`), combat lockdown policy, approved secret
//! sinks/results, profile/version provenance, and fail-closed validation of
//! unknown required metadata.

pub(crate) mod schema;
mod validate;

use flick_ir::{AdapterArg, Binding, Foreign};
pub(crate) use schema::{CallerContext, CombatPolicy, LookupMode, MetamethodMode, ReentrancyMode};

use crate::value_abi;
pub(crate) use validate::{validate_foreign, validate_intrinsic_uses};

/// Parsed observation contract of one `Foreign` item on `flick/lua`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LuaObservations {
    pub lookup: LookupMode,
    pub metamethod: MetamethodMode,
    pub metamethod_explicit_observable: bool,
    pub reentrancy: ReentrancyMode,
    pub caller: CallerContext,
    pub combat: CombatPolicy,
    pub secret_result: bool,
    pub secret_sink: bool,
    pub secret_args: Vec<usize>,
    pub requires: Vec<(String, flick_ir::Span)>,
    pub provenance: Option<(String, flick_ir::Span)>,
}

impl LuaObservations {
    pub(crate) fn parse(foreign: &Foreign) -> Self {
        let mut out = Self {
            lookup: LookupMode::Dynamic,
            metamethod: MetamethodMode::Observable,
            metamethod_explicit_observable: false,
            reentrancy: ReentrancyMode::Reentrant,
            caller: CallerContext::Normal,
            combat: CombatPolicy::None,
            secret_result: false,
            secret_sink: false,
            secret_args: Vec::new(),
            requires: Vec::new(),
            provenance: None,
        };
        for word in &foreign.adapter.words {
            match word.name.as_str() {
                "lookup" => match word.args.as_slice() {
                    [AdapterArg::Word(w)] if w == "dynamic" => out.lookup = LookupMode::Dynamic,
                    [AdapterArg::Word(w)] if w == "snapshot" => out.lookup = LookupMode::Snapshot,
                    [AdapterArg::Word(w)] if w == "stable" => out.lookup = LookupMode::Stable,
                    _ => {}
                },
                "metamethod" => match word.args.as_slice() {
                    [AdapterArg::Word(w)] if w == "observable" => {
                        out.metamethod = MetamethodMode::Observable;
                        out.metamethod_explicit_observable = true;
                    }
                    [AdapterArg::Word(w)] if w == "raw" => {
                        out.metamethod = MetamethodMode::None;
                    }
                    _ => {}
                },
                "reentrancy" => match word.args.as_slice() {
                    [AdapterArg::Word(w)] if w == "reentrant" => {
                        out.reentrancy = ReentrancyMode::Reentrant;
                    }
                    [AdapterArg::Word(w)] if w == "non_reentrant" => {
                        out.reentrancy = ReentrancyMode::None;
                    }
                    _ => {}
                },
                "caller" => match word.args.as_slice() {
                    [AdapterArg::Word(w)] if w == "sensitive" => {
                        out.caller = CallerContext::Sensitive;
                    }
                    [AdapterArg::Word(w)] if w == "intrinsic" => {
                        out.caller = CallerContext::Intrinsic;
                    }
                    [AdapterArg::Word(w)] if w == "restricted_snippet" => {
                        out.caller = CallerContext::RestrictedSnippet;
                    }
                    _ => {}
                },
                "combat" => match word.args.as_slice() {
                    [AdapterArg::Word(w)] if w == "runtime_check" => {
                        out.combat = CombatPolicy::RuntimeCheck;
                    }
                    [AdapterArg::Word(w)] if w == "protected" => {
                        out.combat = CombatPolicy::Protected;
                    }
                    [AdapterArg::Word(w)] if w == "static_capability" => {
                        out.combat = CombatPolicy::StaticCapability;
                    }
                    _ => {}
                },
                "secret_result" => out.secret_result = true,
                "secret_sink" => out.secret_sink = true,
                "secret_arg" => {
                    if let [AdapterArg::Int(i)] = word.args.as_slice()
                        && let Ok(idx) = usize::try_from(*i)
                    {
                        out.secret_args.push(idx);
                    }
                }
                "requires" => {
                    if let [AdapterArg::String(req)] = word.args.as_slice() {
                        out.requires.push((req.clone(), word.span));
                    }
                }
                "provenance" => {
                    if let [AdapterArg::String(prov)] = word.args.as_slice() {
                        out.provenance = Some((prov.clone(), word.span));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// True ONLY when Lua lowering is permitted to capture a chunk-level local
    /// alias for a global host binding (never for dynamic, caller-sensitive,
    /// combat-guarded, or explicitly metamethod-observable bindings).
    pub(crate) fn permits_captured_alias(&self, foreign: &Foreign, release: bool) -> bool {
        if !matches!(foreign.binding, Binding::Global { .. })
            || value_abi::is_method_call(&foreign.adapter)
        {
            return false;
        }
        if self.caller != CallerContext::Normal
            || self.combat != CombatPolicy::None
            || self.metamethod_explicit_observable
        {
            return false;
        }
        match self.lookup {
            LookupMode::Dynamic => false,
            LookupMode::Snapshot => true,
            LookupMode::Stable => release,
        }
    }

    /// True when the binding must preserve exact calling frame / error-taint barriers.
    pub(crate) const fn is_caller_sensitive(&self) -> bool {
        matches!(
            self.caller,
            CallerContext::Sensitive | CallerContext::Intrinsic
        )
    }

    /// True when parameter `index` is explicitly approved to receive a secret value.
    pub(crate) fn accepts_secret_arg(&self, index: usize) -> bool {
        self.secret_sink || self.secret_args.contains(&index)
    }

    /// True when release optimization must not inline, hoist, CSE, or drop across calls.
    pub(crate) fn blocks_optimization(&self, foreign: &Foreign) -> bool {
        if let Binding::Module { from, .. } = &foreign.binding
            && from.starts_with("flick:")
        {
            return false;
        }
        self.lookup == LookupMode::Dynamic
            || self.metamethod == MetamethodMode::Observable
            || self.caller != CallerContext::Normal
            || self.combat != CombatPolicy::None
            || self.secret_result
            || self.secret_sink
            || !self.secret_args.is_empty()
            || !self.requires.is_empty()
    }
}
