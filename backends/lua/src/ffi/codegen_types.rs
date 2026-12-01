//! Flick type-rendering, arrow-signature formatting, and literal-enum admission
//! helpers for `lua:ffi` code generation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::codegen_lower::BlockedReason;
use super::surface::{
    CorrelatedOk, EnumDef, EnumLiteral, LuaType, ReturnShape, is_flick_keyword, pascal_case,
};

pub(super) struct TypeLowerCtx {
    pub(super) strict: bool,
    pub(super) handles: BTreeSet<String>,
    pub(super) inline_enums: BTreeMap<String, Vec<String>>,
    pub(super) type_vars: BTreeSet<String>,
    pub(super) uses_lua_value: bool,
    pub(super) has_callback: bool,
}

impl TypeLowerCtx {
    pub(super) fn render_type(&mut self, ty: &LuaType) -> Result<String, BlockedReason> {
        match ty {
            LuaType::Unit => Ok("Unit".into()),
            LuaType::Never => Ok("Never".into()),
            LuaType::Bool => Ok("Bool".into()),
            LuaType::Int => Ok("Int".into()),
            LuaType::Float => Ok("Float".into()),
            LuaType::Str => Ok("String".into()),
            LuaType::Bytes => Ok("Bytes".into()),
            LuaType::Any => {
                if self.strict {
                    Err(BlockedReason::unsupported(
                        "`strict = true` refuses untyped Lua `any`/`unknown`",
                    ))
                } else {
                    self.uses_lua_value = true;
                    Ok("LuaValue".into())
                }
            }
            LuaType::TypeParam(name) => {
                let tv = type_var_name(name);
                self.type_vars.insert(tv.clone());
                Ok(tv)
            }
            LuaType::Optional(inner) => {
                let r = self.render_type(inner)?;
                Ok(format!("Option {}", wrap_type_arg(&r)))
            }
            LuaType::List(elem) => {
                let r = self.render_type(elem)?;
                Ok(format!("List {}", wrap_type_arg(&r)))
            }
            LuaType::Tuple(items) => {
                let mut rendered = Vec::with_capacity(items.len());
                for item in items {
                    rendered.push(self.render_type(item)?);
                }
                Ok(format!("({})", rendered.join(", ")))
            }
            LuaType::Callback {
                params,
                result,
                region_param,
            } => {
                self.has_callback = true;
                let mut rp = Vec::with_capacity(params.len());
                for p in params {
                    rp.push(self.render_type(p)?);
                }
                let rr = self.render_type(result)?;
                let arrow = format_arrow_signature(&rp, "sync", "", &rr, &BTreeSet::new());
                if let Some(reg) = region_param {
                    Ok(format!("(forall {reg}. {arrow})"))
                } else {
                    Ok(format!("({arrow})"))
                }
            }
            LuaType::Handle { name, region } => {
                self.handles.insert(name.clone());
                match region {
                    Some(r) => Ok(format!("{name} {r}")),
                    None => Ok(name.clone()),
                }
            }
            LuaType::StringUnion { alias, literals } => {
                let Some(ename) = alias else {
                    return Err(BlockedReason::unsupported(format!(
                        "anonymous string literal union `{}` requires a named `type` / `---@alias`",
                        literals.join(" | ")
                    )));
                };
                let pascal = pascal_case(ename, "Lua");
                self.inline_enums.insert(pascal.clone(), literals.clone());
                Ok(pascal)
            }
            LuaType::Unsupported(why) => Err(BlockedReason::unsupported(why.clone())),
        }
    }
}

pub(super) fn render_return_shape(
    shape: &ReturnShape,
    ctx: &mut TypeLowerCtx,
) -> Result<(String, Option<String>), BlockedReason> {
    match shape {
        ReturnShape::Void => Ok(("Unit".into(), None)),
        ReturnShape::Single(LuaType::Optional(inner)) => {
            let inner_str = ctx.render_type(inner)?;
            Ok((
                format!("Option {}", wrap_type_arg(&inner_str)),
                Some("nullable".into()),
            ))
        }
        ReturnShape::Single(ty) => Ok((ctx.render_type(ty)?, None)),
        ReturnShape::Multi(items) => {
            let mut rendered = Vec::with_capacity(items.len());
            for item in items {
                rendered.push(ctx.render_type(item)?);
            }
            Ok((
                format!("({})", rendered.join(", ")),
                Some("returns multi".into()),
            ))
        }
        ReturnShape::CorrelatedNilErr { ok, err } => {
            let err_str = ctx.render_type(err)?;
            let ok_str = render_correlated_ok(ok, ctx)?;
            Ok((
                format!(
                    "Result {} {}",
                    wrap_type_arg(&err_str),
                    wrap_type_arg(&ok_str)
                ),
                Some("returns nil_err".into()),
            ))
        }
        ReturnShape::CorrelatedOkErr { ok, err } => {
            let err_str = ctx.render_type(err)?;
            let ok_str = render_correlated_ok(ok, ctx)?;
            Ok((
                format!(
                    "Result {} {}",
                    wrap_type_arg(&err_str),
                    wrap_type_arg(&ok_str)
                ),
                Some("returns ok_err".into()),
            ))
        }
    }
}

fn render_correlated_ok(
    ok: &CorrelatedOk,
    ctx: &mut TypeLowerCtx,
) -> Result<String, BlockedReason> {
    match ok {
        CorrelatedOk::Unit => Ok("Unit".into()),
        CorrelatedOk::Single(ty) => ctx.render_type(ty),
        CorrelatedOk::Tuple(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(ctx.render_type(item)?);
            }
            Ok(format!("({})", out.join(", ")))
        }
    }
}

pub(super) fn admit_inline_enums(
    inline: &BTreeMap<String, Vec<String>>,
    surface_enums: &BTreeMap<String, EnumDef>,
    policy_enums: &BTreeMap<String, BTreeMap<String, String>>,
    out: &mut BTreeMap<String, EnumDef>,
) -> Result<(), BlockedReason> {
    for (ename, lits) in inline {
        if let Some(existing) = surface_enums.get(ename) {
            out.insert(ename.clone(), existing.clone());
            continue;
        }
        let overrides = policy_enums.get(ename);
        let mut variants = Vec::new();
        let mut seen = BTreeSet::new();
        for lit in lits {
            let ctor = overrides
                .and_then(|m| m.get(lit))
                .cloned()
                .unwrap_or_else(|| pascal_case(lit, ""));
            if ctor.is_empty() || !ctor.starts_with(|c: char| c.is_ascii_uppercase()) {
                return Err(BlockedReason::policy(format!(
                    "literal `{lit}` of enum `{ename}` needs a constructor name in `[enums.{ename}]`"
                )));
            }
            if !seen.insert(ctor.clone()) {
                return Err(BlockedReason::policy(format!(
                    "duplicate constructor `{ctor}` in enum `{ename}`; disambiguate in `[enums.{ename}]`"
                )));
            }
            variants.push((ctor, EnumLiteral::Str(lit.clone())));
        }
        out.insert(
            ename.clone(),
            EnumDef {
                name: ename.clone(),
                variants,
            },
        );
    }
    Ok(())
}

pub(super) fn format_arrow_signature(
    params: &[String],
    mode: &str,
    error_ty: &str,
    result: &str,
    type_vars: &BTreeSet<String>,
) -> String {
    let effective_params: Vec<&str> = if params.is_empty() {
        vec!["Unit"]
    } else {
        params.iter().map(String::as_str).collect()
    };
    let last_idx = effective_params.len() - 1;
    let mut out = String::new();
    for &p in &effective_params[..last_idx] {
        let _ = write!(out, "{} -> ", wrap_arrow_lhs(p));
    }
    let arrow = match (mode, error_ty) {
        ("pure", _) => " -> ".to_owned(),
        ("async", "") => " ->{Async} ".to_owned(),
        ("async", e) => format!(" ->{{Async; {e}}} "),
        (_, "") => " ->{} ".to_owned(),
        (_, e) => format!(" ->{{; {e}}} "),
    };
    let _ = write!(
        out,
        "{}{arrow}{result}",
        wrap_arrow_lhs(effective_params[last_idx])
    );
    if type_vars.is_empty() {
        out
    } else {
        let vars: Vec<&str> = type_vars.iter().map(String::as_str).collect();
        format!("forall {}. {out}", vars.join(" "))
    }
}

pub(super) fn wrap_type_arg(rendered: &str) -> String {
    if rendered.contains(' ') && !(rendered.starts_with('(') && rendered.ends_with(')')) {
        format!("({rendered})")
    } else {
        rendered.to_owned()
    }
}

pub(super) fn wrap_arrow_lhs(rendered: &str) -> String {
    if rendered.contains("->") && !(rendered.starts_with('(') && rendered.ends_with(')')) {
        format!("({rendered})")
    } else {
        rendered.to_owned()
    }
}

pub(super) fn type_var_name(raw: &str) -> String {
    let mut v = raw.to_ascii_lowercase();
    if is_flick_keyword(&v) {
        v.push('_');
    }
    v
}

pub(super) fn mentions_word(haystack: &str, word: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|tok| tok == word)
}
