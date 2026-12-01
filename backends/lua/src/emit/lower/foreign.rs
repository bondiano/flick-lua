//! Resolution of foreign declarations to Lua host call plans (`HostFn`).
//!
//! Call emission lives in [`super::foreign_call`]; ABI classification and
//! conversion live in [`super::foreign_abi`] and [`super::foreign_conv`].

use std::iter;

use flick_ir::{AdapterArg, Binding, Expr as IrExpr, Foreign, ForeignMode};

use super::super::ast::Name;
use super::super::names::{KERNEL, MODULE, NAMESPACE, is_identifier};
use super::Lowering;
use super::foreign_abi::AbiType;
use crate::observations::LuaObservations;
use crate::value_abi;

/// The specifier of the JS globals of the kernel in `kernel.txt`.
const GLOBAL: &str = "global";

/// Where a foreign call resolves its host target.
pub(super) enum TargetKind<'f> {
    /// A Lua kernel function `K.<name>` taking Flick values directly.
    Kernel(Vec<&'f str>),
    /// A global path `a.b.c`.
    Global(Vec<&'f str>),
    /// A colon method call `recv:method(...)` (`this` on a global method name).
    Method(&'f str),
    /// A `require(from)` export path.
    Module { from: &'f str, path: Vec<&'f str> },
    /// An inline Lua host expression (`from inline "…"`).
    Inline(&'f str),
}

/// How the host call's return value(s) convert to a Flick value.
pub(super) enum ResultKind {
    /// Kernel function returning a Flick value directly.
    Kernel,
    /// `Unit` or `Never`: call as statement, return Flick `()`.
    Statement,
    /// `nullable`: host `nil` -> `None`, any non-nil (including `false`) -> `Some`.
    Nullable(AbiType),
    /// Multi-return tuple captured with `K.pack(...)` (`select('#', ...)`).
    MultiTuple(Vec<AbiType>),
    /// `returns nil_err`: `(val…, err)` -> `Result err ok`.
    NilErr { err: AbiType, ok: AbiType },
    /// `returns ok_err`: `(ok, val_or_err)` -> `Result err ok`.
    OkErr { err: AbiType, ok: AbiType },
    /// Single return value converted via `flick.lua-ffi@0.1.0`.
    Single(AbiType),
}

/// How a host function or value is lowered.
pub(super) struct HostFn<'f> {
    pub(super) target: TargetKind<'f>,
    /// The host arguments it takes; `arity 0` takes none.
    pub(super) arity: usize,
    /// The Flick parameters a call takes (`0` for a foreign value, `1` for `arity 0`).
    pub(super) taken: usize,
    /// The dictionaries a kernel call takes before its arguments.
    pub(super) dicts: usize,
    /// Parameter ABI types for the first `arity` arguments (empty for kernel calls).
    pub(super) params: Vec<AbiType>,
    /// Parameter indices marked `optional i` (pass `None` as Lua `nil`).
    pub(super) optional: Vec<usize>,
    /// Whether parameter 0 is the Lua `self` receiver (`this`).
    pub(super) this: bool,
    /// Whether the last parameter is spread via `variadic`.
    pub(super) variadic: bool,
    /// Optional `catch` error mapper for `ForeignMode::Sync` calls.
    pub(super) catch: Option<&'f IrExpr>,
    /// Reviewed host-binding observations for lowering and barrier preservation.
    pub(super) obs: LuaObservations,
    /// Chunk-level captured local alias, present ONLY for `lookup snapshot` or
    /// release `lookup stable` bindings (never for dynamic/sensitive globals).
    pub(super) alias: Option<Name>,
    pub(super) result: ResultKind,
}

impl Lowering<'_> {
    fn resolve_target(binding: &Binding, this: bool) -> Result<TargetKind<'_>, &'static str> {
        match binding {
            Binding::Global { name } if this => {
                if !is_identifier(name) {
                    return Err("`this` on a global Lua binding takes a single method identifier");
                }
                Ok(TargetKind::Method(name))
            }
            Binding::Global { name } => {
                let path: Vec<&str> = name.split('.').collect();
                if !path.iter().all(|s| is_identifier(s))
                    || [MODULE, NAMESPACE, KERNEL, "_"].contains(&path[0])
                {
                    return Err("its global path is not one generated Lua can name");
                }
                Ok(TargetKind::Global(path))
            }
            Binding::Module { from, name } => {
                let path = if name.is_empty() || name == "default" {
                    Vec::new()
                } else {
                    name.split('.').collect()
                };
                Ok(TargetKind::Module { from, path })
            }
            Binding::Inline(inline) => Ok(TargetKind::Inline(inline.code.as_str())),
        }
    }

    fn resolve_result(
        result_abi: AbiType,
        returns_word: Option<&str>,
        nullable: bool,
    ) -> Result<ResultKind, &'static str> {
        match returns_word {
            Some("nil_err") => match result_abi {
                AbiType::Result(err, ok) => Ok(ResultKind::NilErr { err: *err, ok: *ok }),
                _ => Err("`returns nil_err` requires a `Result e a` return type"),
            },
            Some("ok_err") => match result_abi {
                AbiType::Result(err, ok) => Ok(ResultKind::OkErr { err: *err, ok: *ok }),
                _ => Err("`returns ok_err` requires a `Result e a` return type"),
            },
            Some("multi") => match result_abi {
                AbiType::Tuple(items) => Ok(ResultKind::MultiTuple(items)),
                _ => Err("`returns multi` requires a tuple return type"),
            },
            Some(_) => Err("unknown `returns` convention"),
            None if nullable => match result_abi {
                AbiType::Option(inner) => Ok(ResultKind::Nullable(*inner)),
                _ => Err("`nullable` requires an `Option a` return type"),
            },
            None => Ok(match result_abi {
                AbiType::Unit | AbiType::Never => ResultKind::Statement,
                AbiType::Tuple(items) => ResultKind::MultiTuple(items),
                other => ResultKind::Single(other),
            }),
        }
    }

    /// How the foreign function or value `f` is called, or why it cannot be.
    pub(super) fn host_function<'f>(
        &self,
        module: &str,
        f: &'f Foreign,
    ) -> Result<HostFn<'f>, &'static str> {
        if let Binding::Global { name } = &f.binding
            && self.builtin.contains(module)
            && self.kernel.row(GLOBAL, name).is_some()
        {
            return self.kernel_function(f, GLOBAL, name);
        }
        if let Binding::Module { from, name } = &f.binding
            && from.starts_with("flick:")
        {
            return self.kernel_function(f, from, name);
        }
        let yielding_coroutine = f.mode == ForeignMode::Async && f.adapter.has_word("yields");
        if !matches!(f.mode, ForeignMode::Pure | ForeignMode::Sync) && !yielding_coroutine {
            return Err(
                "asynchronous or host-effect foreign calls are not implemented on the Lua target yet",
            );
        }
        if f.dicts > 0 || !f.adapter.owned.is_empty() {
            return Err(
                "dictionaries or `owned` on host foreign calls are not implemented on the Lua target yet",
            );
        }
        let this = value_abi::is_method_call(&f.adapter);
        let variadic = f.adapter.has_word("variadic");
        let returns_word = f
            .adapter
            .word("returns")
            .and_then(|w| match w.args.as_slice() {
                [AdapterArg::Word(k)] => Some(k.as_str()),
                _ => None,
            });
        let target = Self::resolve_target(&f.binding, this)?;
        let Some(ty) = f.ty.as_deref() else {
            return Err("its type is not known in IR");
        };
        let (stage_params, ir_result) = ty.fun_stages();
        let taken = f.taken();
        if stage_params.len() != taken {
            return Err("foreign parameter count does not match its IR type");
        }
        if this && f.arity == 0 {
            return Err("`this` requires at least one parameter for the Lua receiver");
        }
        if variadic && f.arity == 0 {
            return Err("`variadic` requires at least one parameter (`List a`)");
        }
        let mut params = Vec::with_capacity(f.arity);
        for (i, (param, _)) in stage_params[..f.arity].iter().enumerate() {
            let abi = self.classify_abi(param)?;
            if f.adapter.optional.contains(&i) && !matches!(abi, AbiType::Option(_)) {
                return Err("`optional` parameter must have type `Option a`");
            }
            params.push(abi);
        }
        if variadic && !matches!(params.last(), Some(AbiType::List(_))) {
            return Err("`variadic` requires the last foreign parameter to have type `List a`");
        }
        let result_abi = self.classify_abi(ir_result)?;
        let result = Self::resolve_result(result_abi, returns_word, f.adapter.result.nullable)?;
        let obs = LuaObservations::parse(f);
        let alias = self.stable_aliases.get(&(module, f.name.as_str())).cloned();
        Ok(HostFn {
            target,
            arity: f.arity,
            taken,
            dicts: 0,
            params,
            optional: f.adapter.optional.clone(),
            this,
            variadic,
            catch: f.catch.as_ref(),
            obs,
            alias,
            result,
        })
    }

    /// How a binding of Flick's own kernel is called: `K.<export>` (or
    /// `K.<Mod>.<export>` for module-scoped specifiers like `flick:Exit`)
    /// with every Flick argument at once, in the values generated code holds.
    fn kernel_function<'f>(
        &self,
        f: &'f Foreign,
        from: &'f str,
        name: &'f str,
    ) -> Result<HostFn<'f>, &'static str> {
        if !self.kernel.row(from, name).is_some_and(|r| r.implemented) {
            return Err("the Lua kernel does not implement it");
        }
        if f.mode == ForeignMode::Async {
            return Err("asynchronous kernel bindings are not implemented on the Lua target yet");
        }
        let params = (f.ty.as_deref()).map(|ty| ty.fun_stages().0);
        let taken = params.as_ref().map_or(0, Vec::len);
        let mod_name = from
            .strip_prefix("flick:")
            .filter(|m| !matches!(*m, "rt" | "String"));
        let path: Vec<&'f str> = iter::once(KERNEL)
            .chain(mod_name)
            .chain(name.split('.'))
            .collect();
        Ok(HostFn {
            target: TargetKind::Kernel(path),
            arity: f.dicts + taken,
            taken,
            dicts: f.dicts,
            params: Vec::new(),
            optional: Vec::new(),
            this: false,
            variadic: false,
            catch: None,
            obs: LuaObservations::parse(f),
            alias: None,
            result: ResultKind::Kernel,
        })
    }
}
