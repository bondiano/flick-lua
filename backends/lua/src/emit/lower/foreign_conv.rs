//! Value conversion and callback-wrapping codegen for `flick.lua-ffi@0.1.0`.
//!
//! Converts Flick values to/from host Lua values across FFI calls, callbacks,
//! multi-return slots, and `@export` wrappers while keeping `Option`/`Result`
//! nil-safe, copying `List`/tuples, and preserving weak-cached callback identity.

use flick_ir::Span;

use super::super::ast::{
    Block, Expr, ExprKind, Field, Function, LastKind, Name, Results, StmtKind,
};
use super::super::names::KERNEL;
use super::Lowering;
use super::foreign_abi::AbiType;
use super::ops::kernel_call;

impl Lowering<'_> {
    /// Converts a Flick value expression `value` into a Lua host value for `ty`.
    pub(super) fn convert_to_host(&mut self, value: Expr, ty: &AbiType, span: Span) -> Expr {
        match ty {
            AbiType::Unit
            | AbiType::Never
            | AbiType::Bool
            | AbiType::Int
            | AbiType::Int8
            | AbiType::Int16
            | AbiType::UInt8
            | AbiType::UInt16
            | AbiType::UInt32
            | AbiType::Float
            | AbiType::Float32
            | AbiType::Str
            | AbiType::Bytes
            | AbiType::Opaque => value,
            AbiType::List(elem) => {
                let elem_fn = self.host_out_converter(elem, span);
                let args = match elem_fn {
                    Some(f) => vec![value, f],
                    None => vec![value],
                };
                kernel_call("copy_list", args, span)
            }
            AbiType::Tuple(items) => {
                let convs = self.tuple_conv_table(items, true, span);
                kernel_call(
                    "copy_tuple",
                    vec![value, Expr::number(items.len(), span), convs],
                    span,
                )
            }
            AbiType::Option(inner) => match self.host_out_converter(inner, span) {
                Some(f) => kernel_call("map_option", vec![value, f], span),
                None => value,
            },
            AbiType::Result(err, ok) => {
                let ef = self.host_out_converter(err, span);
                let of = self.host_out_converter(ok, span);
                if ef.is_none() && of.is_none() {
                    value
                } else {
                    let ef = ef.unwrap_or_else(|| Expr::new(ExprKind::Nil, span));
                    let of = of.unwrap_or_else(|| Expr::new(ExprKind::Nil, span));
                    kernel_call("map_result", vec![value, ef, of], span)
                }
            }
            AbiType::Callback { params, result } => {
                self.wrap_flick_callback(value, params, result, span)
            }
        }
    }

    /// A Lua function expression `(v) -> host_v` for `ty`, or `None` if identity.
    pub(super) fn host_out_converter(&mut self, ty: &AbiType, span: Span) -> Option<Expr> {
        match ty {
            AbiType::Unit
            | AbiType::Never
            | AbiType::Bool
            | AbiType::Int
            | AbiType::Int8
            | AbiType::Int16
            | AbiType::UInt8
            | AbiType::UInt16
            | AbiType::UInt32
            | AbiType::Float
            | AbiType::Float32
            | AbiType::Str
            | AbiType::Bytes
            | AbiType::Opaque => None,
            AbiType::Option(inner) if self.host_out_converter(inner, span).is_none() => None,
            AbiType::Result(err, ok)
                if self.host_out_converter(err, span).is_none()
                    && self.host_out_converter(ok, span).is_none() =>
            {
                None
            }
            _ => {
                let v = self.names.fresh("v");
                let body = self.function_body(|g| {
                    let converted = g.convert_to_host(Expr::name(&v, span), ty, span);
                    g.block.end(LastKind::Return(converted), span);
                });
                Some(Expr::new(
                    ExprKind::Function(Box::new(Function {
                        params: vec![v],
                        body,
                        span,
                    })),
                    span,
                ))
            }
        }
    }

    /// Converts a Lua host value expression `value` into a Flick value for `ty`.
    pub(super) fn convert_from_host(&mut self, value: Expr, ty: &AbiType, span: Span) -> Expr {
        match ty {
            AbiType::Bool | AbiType::Float | AbiType::Bytes | AbiType::Opaque | AbiType::Never => {
                value
            }
            AbiType::Unit => Self::unit(span),
            AbiType::Int => kernel_call("wrap32", vec![value], span),
            AbiType::Int8 => kernel_call("i8", vec![value], span),
            AbiType::Int16 => kernel_call("i16", vec![value], span),
            AbiType::UInt8 => kernel_call("u8", vec![value], span),
            AbiType::UInt16 => kernel_call("u16", vec![value], span),
            AbiType::UInt32 => kernel_call("u32", vec![value], span),
            AbiType::Float32 => kernel_call("fround", vec![value], span),
            AbiType::Str => kernel_call("from_host", vec![value], span),
            AbiType::List(elem) => {
                let elem_fn = self.host_in_converter(elem, span);
                let args = match elem_fn {
                    Some(f) => vec![value, f],
                    None => vec![value],
                };
                kernel_call("copy_list", args, span)
            }
            AbiType::Tuple(items) => {
                let convs = self.tuple_conv_table(items, false, span);
                kernel_call(
                    "copy_tuple",
                    vec![value, Expr::number(items.len(), span), convs],
                    span,
                )
            }
            AbiType::Option(inner) => match self.host_in_converter(inner, span) {
                Some(f) => kernel_call("map_option", vec![value, f], span),
                None => value,
            },
            AbiType::Result(err, ok) => {
                let ef = self.host_in_converter(err, span);
                let of = self.host_in_converter(ok, span);
                if ef.is_none() && of.is_none() {
                    value
                } else {
                    let ef = ef.unwrap_or_else(|| Expr::new(ExprKind::Nil, span));
                    let of = of.unwrap_or_else(|| Expr::new(ExprKind::Nil, span));
                    kernel_call("map_result", vec![value, ef, of], span)
                }
            }
            AbiType::Callback { params, result } => {
                self.wrap_host_callback(value, params, result, span)
            }
        }
    }

    /// A Lua function expression `(v) -> flick_v` for `ty`, or `None` if identity.
    pub(super) fn host_in_converter(&mut self, ty: &AbiType, span: Span) -> Option<Expr> {
        let k = |field: &str| Expr::name(&Name::new(KERNEL.into()), span).field(field);
        match ty {
            AbiType::Bool | AbiType::Float | AbiType::Bytes | AbiType::Opaque | AbiType::Never => {
                None
            }
            AbiType::Int => Some(k("wrap32")),
            AbiType::Int8 => Some(k("i8")),
            AbiType::Int16 => Some(k("i16")),
            AbiType::UInt8 => Some(k("u8")),
            AbiType::UInt16 => Some(k("u16")),
            AbiType::UInt32 => Some(k("u32")),
            AbiType::Float32 => Some(k("fround")),
            AbiType::Str => Some(k("from_host")),
            AbiType::Option(inner) if self.host_in_converter(inner, span).is_none() => None,
            AbiType::Result(err, ok)
                if self.host_in_converter(err, span).is_none()
                    && self.host_in_converter(ok, span).is_none() =>
            {
                None
            }
            _ => {
                let v = self.names.fresh("v");
                let body = self.function_body(|g| {
                    let converted = g.convert_from_host(Expr::name(&v, span), ty, span);
                    g.block.end(LastKind::Return(converted), span);
                });
                Some(Expr::new(
                    ExprKind::Function(Box::new(Function {
                        params: vec![v],
                        body,
                        span,
                    })),
                    span,
                ))
            }
        }
    }

    fn tuple_conv_table(&mut self, items: &[AbiType], to_host: bool, span: Span) -> Expr {
        let fields = items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let conv = if to_host {
                    self.host_out_converter(item, span)
                } else {
                    self.host_in_converter(item, span)
                }?;
                Some(Field::Pair(Expr::number(i + 1, span), conv))
            })
            .collect();
        Expr::new(ExprKind::Table(fields), span)
    }

    /// Adapts a Flick function/closure/partial application `fn_expr` into a
    /// host-callable uncurried Lua function, preserving captures, staged
    /// evaluation, and weak-cached callback identity (`K.wrap_cb`).
    pub(super) fn wrap_flick_callback(
        &mut self,
        fn_expr: Expr,
        params: &[AbiType],
        result: &AbiType,
        span: Span,
    ) -> Expr {
        let key = AbiType::Callback {
            params: params.to_vec(),
            result: Box::new(result.clone()),
        }
        .key();
        let cb = self.names.fresh("cb");
        let adapter = self.build_uncurried_wrapper(&cb, params, result, span);
        let mut make_body = Block::default();
        make_body.end(LastKind::Return(adapter), span);
        let make = Expr::new(
            ExprKind::Function(Box::new(Function {
                params: vec![cb],
                body: make_body,
                span,
            })),
            span,
        );
        kernel_call("wrap_cb", vec![Expr::str(&key, span), fn_expr, make], span)
    }

    /// Builds `function(a1, ...) ... end` calling curried Flick value `target`
    /// stage-by-stage and adapting arguments/result via `flick.lua-ffi@0.1.0`.
    pub(super) fn build_uncurried_wrapper(
        &mut self,
        target: &Name,
        params: &[AbiType],
        result: &AbiType,
        span: Span,
    ) -> Expr {
        let zero_arg = AbiType::is_zero_arg_params(params);
        let lua_params: Vec<Name> = if zero_arg {
            vec![]
        } else {
            params.iter().map(|_| self.names.fresh("a")).collect()
        };
        let body = self.function_body(|g| {
            let mut call = Expr::name(target, span);
            if zero_arg {
                call = call.call(vec![Self::unit(span)]);
            } else {
                for (p_name, p_ty) in lua_params.iter().zip(params) {
                    let arg = g.convert_from_host(Expr::name(p_name, span), p_ty, span);
                    call = call.call(vec![arg]);
                }
            }
            if matches!(result, AbiType::Unit | AbiType::Never) {
                g.push(StmtKind::Call(call), span);
                g.block.end(LastKind::ReturnNone, span);
            } else {
                let out = g.convert_to_host(call, result, span);
                g.block.end(LastKind::Return(out), span);
            }
        });
        Expr::new(
            ExprKind::Function(Box::new(Function {
                params: lua_params,
                body,
                span,
            })),
            span,
        )
    }

    /// Adapts a host Lua function `host_fn` into a curried Flick function.
    fn wrap_host_callback(
        &mut self,
        host_fn: Expr,
        params: &[AbiType],
        result: &AbiType,
        span: Span,
    ) -> Expr {
        let h = self.local("host_cb", host_fn);
        let zero_arg = AbiType::is_zero_arg_params(params);
        let flick_params: Vec<Name> = params.iter().map(|_| self.names.fresh("x")).collect();
        let body = self.function_body(|g| {
            let call_args = if zero_arg {
                vec![]
            } else {
                flick_params
                    .iter()
                    .zip(params)
                    .map(|(p, ty)| g.convert_to_host(Expr::name(p, span), ty, span))
                    .collect()
            };
            let call = Expr::new(
                ExprKind::Call(Box::new(Expr::name(&h, span)), call_args, Results::Any),
                span,
            );
            if matches!(result, AbiType::Unit | AbiType::Never) {
                g.push(StmtKind::Call(call), span);
                g.block.end(LastKind::Return(Self::unit(span)), span);
            } else {
                let out = g.convert_from_host(call, result, span);
                g.block.end(LastKind::Return(out), span);
            }
        });
        let mut f = Function {
            params: vec![flick_params[flick_params.len() - 1].clone()],
            body,
            span,
        };
        for p in flick_params[..flick_params.len() - 1].iter().rev() {
            let mut outer = Block::default();
            outer.end(
                LastKind::Return(Expr::new(ExprKind::Function(Box::new(f)), span)),
                span,
            );
            f = Function {
                params: vec![p.clone()],
                body: outer,
                span,
            };
        }
        Expr::new(ExprKind::Function(Box::new(f)), span)
    }

    /// Converts one slot of a multi-return `packed` table to Flick type `ty`.
    /// An `Option` slot treats host `nil` as `None` while preserving `false`
    /// and nested `Option` values.
    pub(super) fn convert_multi_slot(&mut self, slot_expr: Expr, ty: &AbiType, span: Span) -> Expr {
        match ty {
            AbiType::Option(inner) => {
                let conv = self.host_in_converter(inner, span);
                let args = match conv {
                    Some(f) => vec![slot_expr, f],
                    None => vec![slot_expr],
                };
                kernel_call("from_nullable", args, span)
            }
            AbiType::Unit => Self::unit(span),
            _ => self.convert_from_host(slot_expr, ty, span),
        }
    }
}
