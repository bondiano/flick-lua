//! Type-expression AST parser shared by the static Luau (`.d.luau`) and
//! `LuaLS` (`---@param` / `---@return` / `---@alias`) importers.

use std::collections::{BTreeMap, BTreeSet};

use super::surface::{
    CorrelatedOk, EnumDef, EnumLiteral, LuaParam, LuaType, NominalType, ReturnShape, pascal_case,
};
pub(crate) use super::type_lex::{
    is_valid_type_ref, matching_close, split_generic_app, split_optional_label, split_top_level,
    split_top_level_arrow, split_top_level_colon, strip_param_label, trim_wrapping_parens,
    unquote_string_literal,
};

/// Context of declared aliases, enums, nominal classes, and active generic type parameters.
#[derive(Debug, Clone, Default)]
pub(crate) struct TypeScope {
    pub aliases: BTreeMap<String, String>,
    pub enums: BTreeMap<String, EnumDef>,
    pub handles: BTreeMap<String, NominalType>,
    pub type_params: BTreeSet<String>,
}

impl TypeScope {
    pub(crate) fn with_type_params(&self, params: &[String]) -> Self {
        let mut next = self.clone();
        for p in params {
            next.type_params.insert(p.clone());
        }
        next
    }

    /// Parses a Luau or `LuaLS` type expression into [`LuaType`].
    pub(crate) fn parse_type(&self, raw: &str) -> LuaType {
        self.parse_type_depth(raw, 0, None)
    }

    pub(crate) fn parse_aliased_type(&self, raw: &str, alias_name: &str) -> LuaType {
        self.parse_type_depth(raw, 0, Some(alias_name))
    }

    fn parse_type_depth(&self, raw: &str, depth: usize, alias: Option<&str>) -> LuaType {
        if depth > 16 {
            return LuaType::Unsupported("recursive type alias cycle".into());
        }
        let s = trim_wrapping_parens(raw.trim());
        if s.is_empty() || s == "()" || s == "void" {
            return LuaType::Unit;
        }

        let union_parts = split_top_level(s, '|');
        if union_parts.len() > 1 {
            return self.parse_union(&union_parts, depth, alias);
        }

        let inter_parts = split_top_level(s, '&');
        if inter_parts.len() > 1 {
            return LuaType::Unsupported(format!("intersection type `{s}`"));
        }

        if let Some((lhs, rhs)) = split_top_level_arrow(s) {
            return self.parse_arrow_fn(lhs, rhs, depth);
        }

        if let Some(rest) = s.strip_prefix("fun")
            && rest.trim_start().starts_with('(')
        {
            return self.parse_luals_fun(rest.trim_start(), depth);
        }

        if let Some(inner) = s.strip_suffix('?')
            && !inner.is_empty()
        {
            let parsed = self.parse_type_depth(inner, depth + 1, None);
            return wrap_optional(parsed);
        }

        if let Some(elem) = s.strip_suffix("[]")
            && !elem.is_empty()
        {
            let parsed = self.parse_type_depth(elem, depth + 1, None);
            return match parsed {
                LuaType::Unsupported(why) => LuaType::Unsupported(why),
                other => LuaType::List(Box::new(other)),
            };
        }

        if let Some(inner) = s.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
            return self.parse_braced_table(inner.trim(), depth);
        }

        if raw.trim().starts_with('(') && raw.trim().ends_with(')') {
            let inner = &raw.trim()[1..raw.trim().len() - 1];
            let parts = split_top_level(inner, ',');
            if parts.len() > 1 {
                let elems: Vec<LuaType> = parts
                    .into_iter()
                    .map(|p| self.parse_type_depth(strip_param_label(p), depth + 1, None))
                    .collect();
                if let Some(LuaType::Unsupported(why)) =
                    elems.iter().find(|e| matches!(e, LuaType::Unsupported(_)))
                {
                    return LuaType::Unsupported(why.clone());
                }
                return LuaType::Tuple(elems);
            }
        }

        if let Some(lit) = unquote_string_literal(s) {
            return LuaType::StringUnion {
                alias: alias.map(str::to_owned),
                literals: vec![lit],
            };
        }

        if let Some((base, args_raw)) = split_generic_app(s) {
            return self.parse_generic_app(base.trim(), args_raw, depth);
        }

        self.parse_named(s, depth, alias)
    }

    fn parse_union(&self, parts: &[&str], depth: usize, alias: Option<&str>) -> LuaType {
        let mut has_nil = false;
        let mut non_nil: Vec<&str> = Vec::new();
        for part in parts {
            let t = part.trim();
            if t.is_empty() {
                continue;
            }
            if t == "nil" || t == "null" {
                has_nil = true;
            } else {
                non_nil.push(t);
            }
        }
        if non_nil.is_empty() {
            return LuaType::Unit;
        }
        if non_nil.len() == 1 {
            let inner = self.parse_type_depth(non_nil[0], depth + 1, alias);
            return if has_nil { wrap_optional(inner) } else { inner };
        }
        let mut literals = Vec::new();
        let mut all_strings = true;
        for item in &non_nil {
            if let Some(lit) = unquote_string_literal(item) {
                if !literals.contains(&lit) {
                    literals.push(lit);
                }
            } else {
                all_strings = false;
                break;
            }
        }
        if all_strings && !literals.is_empty() {
            let union = LuaType::StringUnion {
                alias: alias.map(str::to_owned),
                literals,
            };
            return if has_nil { wrap_optional(union) } else { union };
        }
        LuaType::Unsupported(format!(
            "untagged union `{}` cannot cross `flick.lua-ffi` without an explicit discriminator",
            non_nil.join(" | ")
        ))
    }

    fn parse_arrow_fn(&self, lhs: &str, rhs: &str, depth: usize) -> LuaType {
        let lhs_trim = lhs.trim();
        let params_inner = lhs_trim
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(lhs_trim);
        let params = if params_inner.trim().is_empty() {
            Vec::new()
        } else {
            split_top_level(params_inner, ',')
                .into_iter()
                .map(|p| self.parse_type_depth(strip_param_label(p), depth + 1, None))
                .collect()
        };
        if let Some(LuaType::Unsupported(why)) =
            params.iter().find(|p| matches!(p, LuaType::Unsupported(_)))
        {
            return LuaType::Unsupported(why.clone());
        }
        let ret = self.parse_type_depth(rhs.trim(), depth + 1, None);
        if let LuaType::Unsupported(why) = ret {
            return LuaType::Unsupported(why);
        }
        LuaType::Callback {
            params,
            result: Box::new(ret),
            region_param: None,
        }
    }

    fn parse_luals_fun(&self, rest: &str, depth: usize) -> LuaType {
        let Some(close_idx) = matching_close(rest, '(', ')') else {
            return LuaType::Unsupported(format!("malformed function type `fun{rest}`"));
        };
        let params_raw = &rest[1..close_idx];
        let after = rest[close_idx + 1..].trim();
        let ret_raw = after.strip_prefix(':').map_or("()", str::trim);
        self.parse_arrow_fn(&format!("({params_raw})"), ret_raw, depth)
    }

    fn parse_braced_table(&self, inner: &str, depth: usize) -> LuaType {
        if inner.is_empty() {
            return LuaType::Any;
        }
        let fields = split_top_level(inner, ',');
        if fields.len() == 1 {
            let f = fields[0].trim().trim_end_matches(';').trim();
            if let Some((k, v)) = split_top_level_colon(f) {
                let k = k.trim();
                if matches!(k, "[number]" | "[integer]" | "[int]") {
                    let elem = self.parse_type_depth(v.trim(), depth + 1, None);
                    return LuaType::List(Box::new(elem));
                }
                return LuaType::Unsupported(format!(
                    "structural table record `{{ {inner} }}` has no stable `flick.lua-ffi` representation; use an opaque class/handle"
                ));
            }
            let elem = self.parse_type_depth(f, depth + 1, None);
            return LuaType::List(Box::new(elem));
        }
        LuaType::Unsupported(format!(
            "structural table record `{{ {inner} }}` has no stable `flick.lua-ffi` representation; use an opaque class/handle"
        ))
    }

    fn parse_generic_app(&self, base: &str, args_raw: &str, depth: usize) -> LuaType {
        let args: Vec<&str> = split_top_level(args_raw, ',');
        match base {
            "Array" | "ReadonlyArray" if args.len() == 1 => {
                let elem = self.parse_type_depth(args[0], depth + 1, None);
                LuaType::List(Box::new(elem))
            }
            "table"
                if args.len() == 2 && matches!(args[0].trim(), "number" | "integer" | "int") =>
            {
                let elem = self.parse_type_depth(args[1], depth + 1, None);
                LuaType::List(Box::new(elem))
            }
            "table" | "Map" | "Dictionary" => LuaType::Unsupported(format!(
                "dictionary table `{base}<{args_raw}>` requires an explicit codec or opaque handle"
            )),
            other => LuaType::Handle {
                name: pascal_case(other, "Lua"),
                region: None,
            },
        }
    }

    fn parse_named(&self, s: &str, depth: usize, alias: Option<&str>) -> LuaType {
        if self.type_params.contains(s) {
            return LuaType::TypeParam(s.to_owned());
        }
        if self.enums.contains_key(s) {
            return LuaType::Handle {
                name: s.to_owned(),
                region: None,
            };
        }
        if let Some(expanded) = self.aliases.get(s) {
            let alias_name = alias.unwrap_or(s);
            return self.parse_type_depth(expanded, depth + 1, Some(alias_name));
        }
        match s {
            "nil" | "void" | "unit" | "Unit" => LuaType::Unit,
            "never" | "Never" => LuaType::Never,
            "boolean" | "bool" | "Bool" => LuaType::Bool,
            "integer" | "int" | "int32" | "Int" => LuaType::Int,
            "number" | "float" | "double" | "Float" => LuaType::Float,
            "string" | "String" => LuaType::Str,
            "buffer" | "bytes" | "Bytes" => LuaType::Bytes,
            "any" | "unknown" | "table" | "userdata" | "lightuserdata" | "thread" => LuaType::Any,
            "int64" | "uint64" | "bigint" | "Int64" | "UInt64" | "BigInt" => LuaType::Unsupported(
                format!("`{s}` exceeds portable Lua 5.1 IEEE 754 `number` precision"),
            ),
            other if is_valid_type_ref(other) => {
                let handle_name = self
                    .handles
                    .get(other)
                    .map_or_else(|| pascal_case(other, "Lua"), |h| h.name.clone());
                let region = self
                    .handles
                    .get(&handle_name)
                    .and_then(|h| h.region_scoped.then(|| "s".to_owned()));
                LuaType::Handle {
                    name: handle_name,
                    region,
                }
            }
            other => LuaType::Unsupported(format!("unsupported type syntax `{other}`")),
        }
    }

    /// Parses a Luau return pack (`()`, `T`, `(A, B)`, `(T?, string?)`) into [`ReturnShape`].
    pub(crate) fn parse_return_pack(&self, raw: &str) -> ReturnShape {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "()" || trimmed == "nil" || trimmed == "void" {
            return ReturnShape::Void;
        }
        if trimmed.starts_with('(') && matching_close(trimmed, '(', ')') == Some(trimmed.len() - 1)
        {
            let inner = trimmed[1..trimmed.len() - 1].trim();
            if inner.is_empty() {
                return ReturnShape::Void;
            }
            let parts = split_top_level(inner, ',');
            if parts.len() > 1 {
                let items: Vec<LuaType> = parts
                    .into_iter()
                    .map(|p| self.parse_type(strip_param_label(p)))
                    .collect();
                return ReturnShape::Multi(items);
            }
        }
        let top_comma = split_top_level(trimmed, ',');
        if top_comma.len() > 1 {
            let items: Vec<LuaType> = top_comma
                .into_iter()
                .map(|p| self.parse_type(strip_param_label(p)))
                .collect();
            return ReturnShape::Multi(items);
        }
        let ty = self.parse_type(trimmed);
        if ty == LuaType::Unit {
            ReturnShape::Void
        } else {
            ReturnShape::Single(ty)
        }
    }

    /// Parses Luau `RBXScriptSignal<...>` or `Signal<...>` event payload types.
    pub(crate) fn parse_signal_payload(&self, raw: &str) -> Option<Vec<LuaParam>> {
        let s = raw.trim();
        if s == "RBXScriptSignal" || s == "Signal" {
            return Some(Vec::new());
        }
        let (base, args_raw) = split_generic_app(s)?;
        if !matches!(base.trim(), "RBXScriptSignal" | "Signal") {
            return None;
        }
        let inner = trim_wrapping_parens(args_raw.trim());
        if inner.is_empty() {
            return Some(Vec::new());
        }
        let parts = split_top_level(inner, ',');
        let params = parts
            .into_iter()
            .enumerate()
            .map(|(i, p)| {
                let (name, ty_str) = split_optional_label(p, i);
                let ty = self.parse_type(ty_str);
                LuaParam {
                    name,
                    optional: matches!(ty, LuaType::Optional(_)),
                    ty,
                }
            })
            .collect();
        Some(params)
    }

    /// Registers an alias or literal-union enum from `type Name = ...` / `---@alias Name ...`.
    pub(crate) fn register_alias(&mut self, name: &str, rhs: &str) {
        let pascal = pascal_case(name, "Lua");
        let parsed = self.parse_aliased_type(rhs, &pascal);
        if let LuaType::StringUnion { literals, .. } = parsed {
            let mut variants = Vec::new();
            let mut seen = BTreeSet::new();
            let mut valid = true;
            for lit in literals {
                let ctor = pascal_case(&lit, "");
                if ctor.is_empty() || !seen.insert(ctor.clone()) {
                    valid = false;
                    break;
                }
                variants.push((ctor, EnumLiteral::Str(lit)));
            }
            if valid && !variants.is_empty() {
                self.enums.insert(
                    pascal.clone(),
                    EnumDef {
                        name: pascal,
                        variants,
                    },
                );
                if name != self.enums.keys().last().map_or("", String::as_str) {
                    self.aliases.insert(name.to_owned(), rhs.trim().to_owned());
                }
                return;
            }
        }
        self.aliases.insert(name.to_owned(), rhs.trim().to_owned());
    }
}

/// Converts a `ReturnShape::Multi` into a correlated `nil_err` or `ok_err` shape when requested.
pub(crate) fn apply_correlated_return_convention(
    shape: ReturnShape,
    convention: &str,
) -> ReturnShape {
    match (convention, shape) {
        ("nil_err", ReturnShape::Multi(mut items)) if items.len() >= 2 => {
            let err = unwrap_optional(items.pop().expect("len >= 2"));
            let ok_items: Vec<LuaType> = items.into_iter().map(unwrap_optional).collect();
            let ok = match ok_items.len() {
                0 => CorrelatedOk::Unit,
                1 => CorrelatedOk::Single(ok_items.into_iter().next().expect("1 item")),
                _ => CorrelatedOk::Tuple(ok_items),
            };
            ReturnShape::CorrelatedNilErr { ok, err }
        }
        ("ok_err", ReturnShape::Multi(mut items)) if items.len() >= 2 => {
            let _ok_flag = items.remove(0);
            if items.len() == 1 {
                match items.remove(0) {
                    LuaType::Optional(err_inner) => ReturnShape::CorrelatedOkErr {
                        ok: CorrelatedOk::Unit,
                        err: *err_inner,
                    },
                    both => ReturnShape::CorrelatedOkErr {
                        ok: CorrelatedOk::Single(both.clone()),
                        err: both,
                    },
                }
            } else {
                let err = unwrap_optional(items.pop().expect("err slot"));
                let ok_items: Vec<LuaType> = items.into_iter().map(unwrap_optional).collect();
                let ok = if ok_items.len() == 1 {
                    CorrelatedOk::Single(ok_items.into_iter().next().expect("1 item"))
                } else {
                    CorrelatedOk::Tuple(ok_items)
                };
                ReturnShape::CorrelatedOkErr { ok, err }
            }
        }
        (_, other) => other,
    }
}

pub(crate) fn wrap_optional(ty: LuaType) -> LuaType {
    match ty {
        LuaType::Optional(_) | LuaType::Unit => ty,
        LuaType::Unsupported(why) => LuaType::Unsupported(why),
        other => LuaType::Optional(Box::new(other)),
    }
}

pub(crate) fn unwrap_optional(ty: LuaType) -> LuaType {
    match ty {
        LuaType::Optional(inner) => *inner,
        other => other,
    }
}
