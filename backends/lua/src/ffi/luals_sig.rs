//! Function-stub signature, parameter, return, and overload builders for static
//! `LuaLS` annotations.

use std::collections::BTreeMap;

use super::surface::{
    CallTarget, FfiError, LuaParam, LuaSignature, LuaSymbol, LuaType, RetentionPolicy, ReturnShape,
    SymbolObservations, flick_ident, pascal_case,
};
use super::type_expr::{
    TypeScope, apply_correlated_return_convention, matching_close, split_top_level, wrap_optional,
};

#[derive(Default)]
pub(super) struct PendingBlock {
    pub(super) doc_lines: Vec<String>,
    pub(super) generics: Vec<String>,
    pub(super) params: Vec<(String, bool, String)>,
    pub(super) returns: Vec<String>,
    pub(super) overloads: Vec<String>,
    pub(super) is_async: bool,
    pub(super) pure_call: bool,
    pub(super) retention: Option<RetentionPolicy>,
    pub(super) returns_conv: Option<String>,
    pub(super) class_bind: Option<String>,
}

impl PendingBlock {
    pub(super) fn to_observations(&self) -> SymbolObservations {
        SymbolObservations {
            yields: self.is_async,
            pure_call: self.pure_call,
            retention: self.retention,
            ..SymbolObservations::default()
        }
    }

    pub(super) fn take_doc(&self) -> Option<String> {
        (!self.doc_lines.is_empty()).then(|| self.doc_lines.join(" "))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_luals_symbol(
    path: &str,
    stmt: &str,
    pkg: &str,
    meta_mod: Option<&str>,
    returned_local: Option<&str>,
    table_classes: &BTreeMap<String, String>,
    pending: &PendingBlock,
    scope: &TypeScope,
    revision: Option<&str>,
) -> Result<LuaSymbol, FfiError> {
    let Some(open_idx) = stmt.find('(') else {
        return Err(FfiError::new(format!("malformed function stub `{stmt}`")).at(path, 0, 0));
    };
    let head = stmt[..open_idx].trim();
    let Some(close_idx) = matching_close(&stmt[open_idx..], '(', ')') else {
        return Err(FfiError::new(format!("unclosed `(` in `{head}`")).at(path, 0, 0));
    };
    let stub_params_raw = &stmt[open_idx + 1..open_idx + close_idx];

    let fn_scope = scope.with_type_params(&pending.generics);
    let (mut params, variadic) = resolve_luals_params(stub_params_raw, &pending.params, &fn_scope);

    let mut ret = resolve_luals_returns(&pending.returns, &fn_scope);
    if let Some(conv) = &pending.returns_conv {
        ret = apply_correlated_return_convention(ret, conv);
    }

    let (symbol, flick_name, target) = if let Some((prefix, method)) = head.split_once(':') {
        let prefix = prefix.trim();
        let method = method.trim();
        let class_name = table_classes
            .get(prefix)
            .cloned()
            .unwrap_or_else(|| pascal_case(meta_mod.unwrap_or(prefix), "Lua"));
        params.insert(
            0,
            LuaParam {
                name: "self".into(),
                ty: LuaType::Handle {
                    name: class_name.clone(),
                    region: None,
                },
                optional: false,
            },
        );
        let sym = format!("{class_name}:{method}");
        let fname = flick_ident(method);
        (
            sym,
            fname,
            CallTarget::Method {
                class: class_name,
                method: method.to_owned(),
            },
        )
    } else if let Some((table_var, export)) = head.split_once('.')
        && returned_local.is_some_and(|ret_loc| ret_loc == table_var.trim())
    {
        let mod_name = meta_mod.unwrap_or(pkg);
        let export = export.trim();
        let sym = format!("{mod_name}.{export}");
        (
            sym,
            flick_ident(export),
            CallTarget::Module {
                module: mod_name.to_owned(),
                export: export.to_owned(),
            },
        )
    } else {
        let short = head
            .strip_prefix(pkg)
            .and_then(|r| r.strip_prefix('.'))
            .unwrap_or(head);
        (
            head.to_owned(),
            flick_ident(short),
            CallTarget::Global(head.to_owned()),
        )
    };

    let mut sigs = vec![LuaSignature {
        type_params: pending.generics.clone(),
        params,
        variadic,
        ret,
    }];
    append_overload_signatures(&pending.overloads, &target, &fn_scope, &mut sigs);

    Ok(LuaSymbol {
        symbol,
        flick_name,
        target,
        signatures: sigs,
        observations: pending.to_observations(),
        fingerprint: String::new(),
        doc: pending.take_doc(),
    }
    .with_computed_fingerprint(revision))
}

fn append_overload_signatures(
    overloads: &[String],
    target: &CallTarget,
    fn_scope: &TypeScope,
    sigs: &mut Vec<LuaSignature>,
) {
    for ov in overloads {
        let LuaType::Callback {
            params: ov_params,
            result: result_ty,
            ..
        } = fn_scope.parse_type(ov)
        else {
            continue;
        };
        let mut full_params = Vec::new();
        if let CallTarget::Method { class, .. } = target {
            full_params.push(LuaParam {
                name: "self".into(),
                ty: LuaType::Handle {
                    name: class.clone(),
                    region: None,
                },
                optional: false,
            });
        }
        for (idx, pty) in ov_params.into_iter().enumerate() {
            let optional = matches!(pty, LuaType::Optional(_));
            full_params.push(LuaParam {
                name: format!("arg{idx}"),
                ty: pty,
                optional,
            });
        }
        let return_shape = if *result_ty == LuaType::Unit {
            ReturnShape::Void
        } else {
            ReturnShape::Single(*result_ty)
        };
        sigs.push(LuaSignature {
            type_params: Vec::new(),
            params: full_params,
            variadic: None,
            ret: return_shape,
        });
    }
}

fn resolve_luals_params(
    stub_raw: &str,
    annotated: &[(String, bool, String)],
    scope: &TypeScope,
) -> (Vec<LuaParam>, Option<LuaType>) {
    let stub_names: Vec<&str> = stub_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "self")
        .collect();
    let mut params = Vec::new();
    let mut variadic = None;

    if stub_names.is_empty() {
        for (name, opt, ty_str) in annotated {
            if name == "..." {
                variadic = Some(scope.parse_type(ty_str));
                continue;
            }
            let parsed = scope.parse_type(ty_str);
            let final_ty = if *opt { wrap_optional(parsed) } else { parsed };
            let optional = matches!(final_ty, LuaType::Optional(_));
            params.push(LuaParam {
                name: name.clone(),
                ty: final_ty,
                optional,
            });
        }
    } else {
        for name in stub_names {
            if name == "..." {
                let var_ty = annotated
                    .iter()
                    .find(|(n, _, _)| n == "...")
                    .map_or(LuaType::Any, |(_, _, t)| scope.parse_type(t));
                variadic = Some(var_ty);
                continue;
            }
            if let Some((_, opt, ty_str)) = annotated.iter().find(|(n, _, _)| n == name) {
                let parsed = scope.parse_type(ty_str);
                let final_ty = if *opt { wrap_optional(parsed) } else { parsed };
                let optional = matches!(final_ty, LuaType::Optional(_));
                params.push(LuaParam {
                    name: name.to_owned(),
                    ty: final_ty,
                    optional,
                });
            } else {
                params.push(LuaParam {
                    name: name.to_owned(),
                    ty: LuaType::Any,
                    optional: false,
                });
            }
        }
    }
    (params, variadic)
}

fn resolve_luals_returns(returns: &[String], scope: &TypeScope) -> ReturnShape {
    match returns {
        [] => ReturnShape::Void,
        [only] => {
            let ty = scope.parse_type(only);
            if ty == LuaType::Unit {
                ReturnShape::Void
            } else {
                ReturnShape::Single(ty)
            }
        }
        many => {
            let items: Vec<LuaType> = many.iter().map(|r| scope.parse_type(r)).collect();
            ReturnShape::Multi(items)
        }
    }
}

pub(super) fn split_luals_return_line(rest: &str) -> Vec<String> {
    let without_comment = rest.split('#').next().unwrap_or(rest).trim();
    if without_comment.is_empty() {
        return Vec::new();
    }
    split_top_level(without_comment, ',')
        .into_iter()
        .map(|part| extract_luals_type_prefix(part.trim()))
        .filter(|s| !s.is_empty())
        .collect()
}

/// Extracts the leading type expression from `<TypeExpr> [optional_name_and_doc]`.
pub(super) fn extract_luals_type_prefix(s: &str) -> String {
    let trimmed = s.split('#').next().unwrap_or(s).trim();
    let bytes = trimmed.as_bytes();
    let mut depth_paren = 0usize;
    let mut depth_angle = 0usize;
    let mut depth_brace = 0usize;
    let mut quote = None;
    let mut i = 0;

    while i < bytes.len() {
        let ch = trimmed[i..].chars().next().expect("char");
        let len = ch.len_utf8();
        if let Some(q) = quote {
            if ch == '\\' {
                i += len + 1;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += len;
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '<' => depth_angle += 1,
            '>' if i == 0 || bytes[i - 1] != b'-' => depth_angle = depth_angle.saturating_sub(1),
            '{' => depth_brace += 1,
            '}' => depth_brace = depth_brace.saturating_sub(1),
            c if c.is_whitespace() && depth_paren == 0 && depth_angle == 0 && depth_brace == 0 => {
                let after = trimmed[i..].trim_start();
                if after.starts_with('|') || after.starts_with("->") {
                    i += len;
                    continue;
                }
                return trimmed[..i].trim().to_owned();
            }
            _ => {}
        }
        i += len;
    }
    trimmed.to_owned()
}

pub(super) fn split_first_word(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim();
    let idx = trimmed.find(char::is_whitespace)?;
    Some((&trimmed[..idx], trimmed[idx..].trim_start()))
}
