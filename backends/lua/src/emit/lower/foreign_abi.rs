//! Type classification for `flick.lua-ffi@0.1.0`.
//!
//! Maps IR types onto the versioned Lua value ABI while refusing structural
//! records, user-defined ADTs, and unsupported primitive widths at ordinary
//! foreign boundaries.

use std::fmt::Write as _;

use flick_ir::{EnumLit, IrType, Lang, Rep, TypeRef};

use super::Lowering;
use crate::value_abi;

const MAX_ABI_DEPTH: usize = 32;

/// A Flick type classified under `flick.lua-ffi@0.1.0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AbiType {
    Unit,
    Never,
    Bool,
    Int,
    Int8,
    Int16,
    UInt8,
    UInt16,
    UInt32,
    Float,
    Float32,
    Str,
    Bytes,
    Opaque,
    Option(Box<AbiType>),
    Result(Box<AbiType>, Box<AbiType>),
    Tuple(Vec<AbiType>),
    List(Box<AbiType>),
    Callback {
        params: Vec<AbiType>,
        result: Box<AbiType>,
    },
}

impl AbiType {
    /// Deterministic structural key for weak-cached callback identity (`K.wrap_cb`).
    pub(super) fn key(&self) -> String {
        let mut out = String::new();
        self.write_key(&mut out);
        out
    }

    fn write_key(&self, out: &mut String) {
        match self {
            AbiType::Unit => out.push_str("unit"),
            AbiType::Never => out.push_str("never"),
            AbiType::Bool => out.push_str("bool"),
            AbiType::Int => out.push_str("i32"),
            AbiType::Int8 => out.push_str("i8"),
            AbiType::Int16 => out.push_str("i16"),
            AbiType::UInt8 => out.push_str("u8"),
            AbiType::UInt16 => out.push_str("u16"),
            AbiType::UInt32 => out.push_str("u32"),
            AbiType::Float => out.push_str("f64"),
            AbiType::Float32 => out.push_str("f32"),
            AbiType::Str => out.push_str("str"),
            AbiType::Bytes => out.push_str("bytes"),
            AbiType::Opaque => out.push_str("any"),
            AbiType::Option(inner) => {
                out.push_str("opt<");
                inner.write_key(out);
                out.push('>');
            }
            AbiType::Result(err, ok) => {
                out.push_str("res<");
                err.write_key(out);
                out.push(',');
                ok.write_key(out);
                out.push('>');
            }
            AbiType::Tuple(items) => {
                out.push('(');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_key(out);
                }
                out.push(')');
            }
            AbiType::List(elem) => {
                out.push_str("list<");
                elem.write_key(out);
                out.push('>');
            }
            AbiType::Callback { params, result } => {
                out.push_str("cb(");
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    p.write_key(out);
                }
                let _ = write!(out, ")->");
                result.write_key(out);
            }
        }
    }

    /// Whether a callback of `params` takes zero Lua arguments (`Unit -> r`).
    pub(super) fn is_zero_arg_params(params: &[AbiType]) -> bool {
        matches!(params, [AbiType::Unit])
    }
}

/// Substitutes `params[i]` -> `args[i]` inside an `IrType`.
fn subst_ir_type(ty: &IrType, params: &[String], args: &[TypeRef]) -> IrType {
    match ty {
        IrType::Var(name) => params
            .iter()
            .position(|p| p == name)
            .and_then(|i| args.get(i))
            .map_or_else(|| ty.clone(), |r| (**r).clone()),
        IrType::Named {
            module,
            name,
            args: inner,
        } => IrType::Named {
            module: module.clone(),
            name: name.clone(),
            args: inner
                .iter()
                .map(|a| TypeRef::new(subst_ir_type(a, params, args)))
                .collect(),
        },
        IrType::App { head, args: inner } => IrType::App {
            head: TypeRef::new(subst_ir_type(head, params, args)),
            args: inner
                .iter()
                .map(|a| TypeRef::new(subst_ir_type(a, params, args)))
                .collect(),
        },
        IrType::Fun {
            param,
            stage,
            result,
        } => IrType::Fun {
            param: TypeRef::new(subst_ir_type(param, params, args)),
            stage: *stage,
            result: TypeRef::new(subst_ir_type(result, params, args)),
        },
        IrType::Tuple(items) => IrType::Tuple(
            items
                .iter()
                .map(|i| TypeRef::new(subst_ir_type(i, params, args)))
                .collect(),
        ),
        IrType::Record { fields, tail } => IrType::Record {
            fields: fields
                .iter()
                .map(|(k, v)| (k.clone(), TypeRef::new(subst_ir_type(v, params, args))))
                .collect(),
            tail: tail.clone(),
        },
        IrType::Forall {
            vars,
            constraints,
            body,
        } => IrType::Forall {
            vars: vars.clone(),
            constraints: constraints.clone(),
            body: TypeRef::new(subst_ir_type(body, params, args)),
        },
        IrType::Exists {
            binder,
            contract,
            body,
        } => IrType::Exists {
            binder: binder.clone(),
            contract: TypeRef::new(subst_ir_type(contract, params, args)),
            body: TypeRef::new(subst_ir_type(body, params, args)),
        },
    }
}

impl Lowering<'_> {
    /// Classifies `ty` against `flick.lua-ffi@0.1.0`, returning the backend's
    /// refusal reason for records, user ADTs, and unsupported primitive widths.
    pub(super) fn classify_abi(&self, ty: &IrType) -> Result<AbiType, &'static str> {
        self.classify_abi_depth(ty, 0)
    }

    fn classify_abi_depth(&self, ty: &IrType, depth: usize) -> Result<AbiType, &'static str> {
        if depth >= MAX_ABI_DEPTH {
            return Ok(AbiType::Opaque);
        }
        match ty {
            IrType::Fun { .. } => {
                let (stages, result) = ty.fun_stages();
                let mut params = Vec::with_capacity(stages.len());
                for (p, _) in stages {
                    params.push(self.classify_abi_depth(p, depth + 1)?);
                }
                let result = self.classify_abi_depth(result, depth + 1)?;
                Ok(AbiType::Callback {
                    params,
                    result: Box::new(result),
                })
            }
            IrType::Tuple(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.classify_abi_depth(item, depth + 1)?);
                }
                Ok(AbiType::Tuple(out))
            }
            IrType::Record { .. } => Err(value_abi::unsupported_reason("record")),
            IrType::Exists { .. } => Err(value_abi::FALLBACK_REASON),
            IrType::Forall { body, .. } => self.classify_abi_depth(body, depth + 1),
            IrType::Var(_) | IrType::App { .. } => Ok(AbiType::Opaque),
            IrType::Named { module, name, args } => {
                self.classify_named_abi(module, name, args, depth)
            }
        }
    }

    fn classify_named_abi(
        &self,
        module: &str,
        name: &str,
        args: &[TypeRef],
        depth: usize,
    ) -> Result<AbiType, &'static str> {
        if let Some(res) = self.classify_lang_abi(module, name, args, depth) {
            return res;
        }
        self.classify_user_type_abi(module, name, args, depth)
    }

    fn classify_lang_abi(
        &self,
        module: &str,
        name: &str,
        args: &[TypeRef],
        depth: usize,
    ) -> Option<Result<AbiType, &'static str>> {
        let is = |lang| self.known.is(lang, module, name);
        let primitives = [
            (Lang::Unit, AbiType::Unit),
            (Lang::Never, AbiType::Never),
            (Lang::Bool, AbiType::Bool),
            (Lang::Int, AbiType::Int),
            (Lang::Int8, AbiType::Int8),
            (Lang::Int16, AbiType::Int16),
            (Lang::UInt8, AbiType::UInt8),
            (Lang::UInt16, AbiType::UInt16),
            (Lang::UInt32, AbiType::UInt32),
            (Lang::Float, AbiType::Float),
            (Lang::Float32, AbiType::Float32),
            (Lang::String, AbiType::Str),
            (Lang::Bytes, AbiType::Bytes),
        ];
        for (lang, abi) in primitives {
            if is(lang) {
                return Some(Ok(abi));
            }
        }
        if is(Lang::Option)
            && let [inner] = args
        {
            return Some(
                self.classify_abi_depth(inner, depth + 1)
                    .map(|a| AbiType::Option(Box::new(a))),
            );
        }
        if is(Lang::Result)
            && let [err, ok] = args
        {
            return Some(self.classify_abi_depth(err, depth + 1).and_then(|e| {
                self.classify_abi_depth(ok, depth + 1)
                    .map(|o| AbiType::Result(Box::new(e), Box::new(o)))
            }));
        }
        if is(Lang::List)
            && let [elem] = args
        {
            return Some(
                self.classify_abi_depth(elem, depth + 1)
                    .map(|a| AbiType::List(Box::new(a))),
            );
        }
        if is(Lang::FuncRef)
            && let [fun] = args
        {
            return Some(self.classify_abi_depth(fun, depth + 1));
        }
        for (lang, key) in [
            (Lang::BigInt, "bigint"),
            (Lang::Int64, "int64"),
            (Lang::UInt64, "uint64"),
            (Lang::JsValue, "js_value"),
            (Lang::Unknown, "unknown"),
        ] {
            if is(lang) {
                return Some(Err(value_abi::unsupported_reason(key)));
            }
        }
        None
    }

    fn classify_user_type_abi(
        &self,
        module: &str,
        name: &str,
        args: &[TypeRef],
        depth: usize,
    ) -> Result<AbiType, &'static str> {
        if let Some(decl) = self.types.get(&(module, name)).copied() {
            if decl.error {
                return Err(value_abi::unsupported_reason("adt"));
            }
            if let Some(alias) = &decl.alias {
                let expanded = subst_ir_type(alias, &decl.params, args);
                return self.classify_abi_depth(&expanded, depth + 1);
            }
            if decl.constructors.is_empty() {
                return Ok(AbiType::Opaque);
            }
            if decl.constructors.len() == 1
                && decl.constructors[0].rep == Rep::Unboxed
                && let [field] = decl.constructors[0].fields.as_slice()
            {
                let expanded = subst_ir_type(field, &decl.params, args);
                return self.classify_abi_depth(&expanded, depth + 1);
            }
            if decl
                .constructors
                .iter()
                .all(|c| matches!(c.rep, Rep::Literal(EnumLit::String(_))))
            {
                return Ok(AbiType::Str);
            }
            if decl
                .constructors
                .iter()
                .all(|c| matches!(c.rep, Rep::Literal(EnumLit::Int(_))))
            {
                return Ok(AbiType::Int);
            }
            return Err(value_abi::unsupported_reason("adt"));
        }
        let ctors: Vec<_> = self
            .constructors
            .values()
            .copied()
            .filter(|c| c.module == module && c.ty == name)
            .collect();
        if ctors.is_empty() {
            return Ok(AbiType::Opaque);
        }
        if ctors.len() == 1
            && ctors[0].rep == Rep::Unboxed
            && let [field] = ctors[0].fields.as_slice()
        {
            return self.classify_abi_depth(field, depth + 1);
        }
        if ctors
            .iter()
            .all(|c| matches!(c.rep, Rep::Literal(EnumLit::String(_))))
        {
            return Ok(AbiType::Str);
        }
        if ctors
            .iter()
            .all(|c| matches!(c.rep, Rep::Literal(EnumLit::Int(_))))
        {
            return Ok(AbiType::Int);
        }
        Err(value_abi::unsupported_reason("adt"))
    }
}
