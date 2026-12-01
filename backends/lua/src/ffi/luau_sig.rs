//! Signature, doc-tag, and parameter-list parsing helpers for static `.d.luau`
//! declarations.

use super::surface::{
    BlockKind, CallTarget, EventStyle, FfiError, LuaParam, LuaSignature, LuaSymbol, LuaType,
    RetentionPolicy, ReturnShape, SymbolObservations, flick_ident,
};
use super::type_expr::{
    TypeScope, apply_correlated_return_convention, matching_close, split_generic_app,
    split_top_level, split_top_level_arrow, split_top_level_colon, wrap_optional,
};

#[derive(Default, Clone)]
pub(super) struct DocTags {
    doc_lines: Vec<String>,
    yields: bool,
    pure_call: bool,
    retention: Option<RetentionPolicy>,
    pub(super) returns_conv: Option<String>,
    pub(super) security: Option<String>,
}

impl DocTags {
    pub(super) fn absorb_comment(&mut self, comment: &str) -> Result<(), FfiError> {
        let body = comment.trim_start_matches('-').trim();
        if let Some(rest) = body.strip_prefix('@') {
            let mut parts = rest.split_whitespace();
            match parts.next().unwrap_or("") {
                "yields" | "async" => self.yields = true,
                "pure" => self.pure_call = true,
                "retention" => {
                    if let Some(val) = parts.next() {
                        self.retention = Some(RetentionPolicy::parse(val).map_err(FfiError::new)?);
                    }
                }
                "returns" => {
                    if let Some(val) = parts.next() {
                        self.returns_conv = Some(val.to_owned());
                    }
                }
                "security" => {
                    if let Some(val) = parts.next() {
                        self.security = Some(val.to_owned());
                    }
                }
                _ => {}
            }
        } else if !body.is_empty() {
            self.doc_lines.push(body.to_owned());
        }
        Ok(())
    }

    pub(super) fn take_doc(&self) -> Option<String> {
        (!self.doc_lines.is_empty()).then(|| self.doc_lines.join(" "))
    }

    pub(super) fn to_observations(&self) -> SymbolObservations {
        SymbolObservations {
            yields: self.yields,
            pure_call: self.pure_call,
            retention: self.retention,
            ..SymbolObservations::default()
        }
    }
}

pub(super) fn symbol_from_type_annotation(
    symbol: &str,
    ty_raw: &str,
    doc: &DocTags,
    scope: &TypeScope,
    revision: Option<&str>,
) -> LuaSymbol {
    if let Some(ev_params) = scope.parse_signal_payload(ty_raw) {
        let mut obs = doc.to_observations();
        if obs.retention.is_none() {
            obs.retention = Some(RetentionPolicy::Owner);
        }
        return LuaSymbol {
            symbol: symbol.to_owned(),
            flick_name: flick_ident(&format!("on_{symbol}")),
            target: CallTarget::Event {
                receiver: None,
                event_name: symbol.to_owned(),
                connect_style: EventStyle::RobloxSignal,
            },
            signatures: vec![LuaSignature {
                type_params: Vec::new(),
                params: ev_params,
                variadic: None,
                ret: ReturnShape::Void,
            }],
            observations: obs,
            fingerprint: String::new(),
            doc: doc.take_doc(),
        }
        .with_computed_fingerprint(revision);
    }

    let inter_parts = split_top_level(ty_raw, '&');
    let mut sigs = Vec::new();
    for part in &inter_parts {
        let trimmed = part.trim().trim_start_matches('(').trim_end_matches(')');
        let candidate = if split_top_level_arrow(part.trim()).is_some() {
            part.trim()
        } else {
            trimmed
        };
        if let Some((lhs, rhs)) = split_top_level_arrow(candidate) {
            sigs.push(parse_arrow_signature(
                lhs,
                rhs,
                &[],
                doc.returns_conv.as_deref(),
                scope,
            ));
        }
    }

    if !sigs.is_empty() {
        return LuaSymbol {
            symbol: symbol.to_owned(),
            flick_name: flick_ident(symbol),
            target: CallTarget::Global(symbol.to_owned()),
            signatures: sigs,
            observations: doc.to_observations(),
            fingerprint: String::new(),
            doc: doc.take_doc(),
        }
        .with_computed_fingerprint(revision);
    }

    LuaSymbol {
        symbol: symbol.to_owned(),
        flick_name: flick_ident(symbol),
        target: CallTarget::Blocked(
            BlockKind::Unsupported,
            format!("global value `{symbol}: {ty_raw}` is not a function; bind via a getter"),
        ),
        signatures: Vec::new(),
        observations: doc.to_observations(),
        fingerprint: String::new(),
        doc: doc.take_doc(),
    }
    .with_computed_fingerprint(revision)
}

pub(super) fn parse_luau_function(
    path: &str,
    class_name: Option<&str>,
    stmt: &str,
    doc: &DocTags,
    scope: &TypeScope,
    revision: Option<&str>,
) -> Result<LuaSymbol, FfiError> {
    let trimmed = stmt.trim();
    let (colon_syntax, rest) = match trimmed.strip_prefix(':') {
        Some(r) => (true, r.trim_start()),
        None => (false, trimmed),
    };
    let Some(open_paren) = rest.find('(') else {
        return Err(FfiError::new(format!("missing `(` in Luau function `{stmt}`")).at(path, 0, 0));
    };
    let head = rest[..open_paren].trim();
    let (raw_fn_name, type_params) = if let Some((base, tparams_raw)) = split_generic_app(head) {
        let tps: Vec<String> = split_top_level(tparams_raw, ',')
            .into_iter()
            .map(|p| p.split(':').next().unwrap_or(p).trim().to_owned())
            .filter(|p| !p.is_empty())
            .collect();
        (base.trim(), tps)
    } else {
        (head, Vec::new())
    };

    let fn_scope = scope.with_type_params(&type_params);
    let after_head = &rest[open_paren..];
    let Some(close_paren) = matching_close(after_head, '(', ')') else {
        return Err(
            FfiError::new(format!("unclosed `(` in Luau function `{raw_fn_name}`")).at(path, 0, 0),
        );
    };
    let params_raw = &after_head[1..close_paren];
    let after_params = after_head[close_paren + 1..].trim();
    let ret_raw = after_params.strip_prefix(':').map_or("()", str::trim);

    let (has_self, mut params, variadic) = parse_param_list(params_raw, &fn_scope);
    let is_method = class_name.is_some() && (colon_syntax || has_self);

    let (symbol, flick_name, target) = if let Some(cls) = class_name {
        if is_method {
            params.insert(
                0,
                LuaParam {
                    name: "self".into(),
                    ty: LuaType::Handle {
                        name: cls.to_owned(),
                        region: None,
                    },
                    optional: false,
                },
            );
            (
                format!("{cls}:{raw_fn_name}"),
                flick_ident(&format!("{cls}_{raw_fn_name}")),
                CallTarget::Method {
                    class: cls.to_owned(),
                    method: raw_fn_name.to_owned(),
                },
            )
        } else {
            let full = format!("{cls}.{raw_fn_name}");
            (full.clone(), flick_ident(&full), CallTarget::Global(full))
        }
    } else {
        (
            raw_fn_name.to_owned(),
            flick_ident(raw_fn_name),
            CallTarget::Global(raw_fn_name.to_owned()),
        )
    };

    let target = if let Some(sec) = &doc.security
        && sec != "None"
        && sec != "Public"
    {
        CallTarget::Blocked(
            BlockKind::Unsupported,
            format!("Luau security `{sec}` is restricted from standard scripts"),
        )
    } else {
        target
    };

    let mut out_shape = fn_scope.parse_return_pack(ret_raw);
    if let Some(conv) = &doc.returns_conv {
        out_shape = apply_correlated_return_convention(out_shape, conv);
    }

    Ok(LuaSymbol {
        symbol,
        flick_name,
        target,
        signatures: vec![LuaSignature {
            type_params,
            params,
            variadic,
            ret: out_shape,
        }],
        observations: doc.to_observations(),
        fingerprint: String::new(),
        doc: doc.take_doc(),
    }
    .with_computed_fingerprint(revision))
}

fn parse_arrow_signature(
    lhs: &str,
    rhs: &str,
    type_params: &[String],
    returns_conv: Option<&str>,
    scope: &TypeScope,
) -> LuaSignature {
    let trimmed = lhs.trim();
    let inner = trimmed
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(trimmed);
    let (_, params, variadic) = parse_param_list(inner, scope);
    let mut ret = scope.parse_return_pack(rhs);
    if let Some(conv) = returns_conv {
        ret = apply_correlated_return_convention(ret, conv);
    }
    LuaSignature {
        type_params: type_params.to_vec(),
        params,
        variadic,
        ret,
    }
}

fn parse_param_list(params_raw: &str, scope: &TypeScope) -> (bool, Vec<LuaParam>, Option<LuaType>) {
    let trimmed = params_raw.trim();
    if trimmed.is_empty() {
        return (false, Vec::new(), None);
    }
    let mut has_self = false;
    let mut params = Vec::new();
    let mut variadic = None;

    for (idx, part) in split_top_level(trimmed, ',').into_iter().enumerate() {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if idx == 0 && (p == "self" || p.starts_with("self:") || p.starts_with("self :")) {
            has_self = true;
            continue;
        }
        if let Some(rest_var) = p.strip_prefix("...") {
            let ty_str = rest_var.trim().strip_prefix(':').map_or("any", str::trim);
            variadic = Some(scope.parse_type(ty_str));
            continue;
        }
        if let Some((pname_raw, pty_raw)) = split_top_level_colon(p) {
            let pname_trim = pname_raw.trim();
            let opt_flag = pname_trim.ends_with('?');
            let pname = pname_trim.trim_end_matches('?').trim().to_owned();
            let parsed_ty = scope.parse_type(pty_raw.trim());
            let final_ty = if opt_flag {
                wrap_optional(parsed_ty)
            } else {
                parsed_ty
            };
            let optional = matches!(final_ty, LuaType::Optional(_));
            params.push(LuaParam {
                name: pname,
                ty: final_ty,
                optional,
            });
        } else {
            let ty = scope.parse_type(p);
            let optional = matches!(ty, LuaType::Optional(_));
            params.push(LuaParam {
                name: format!("arg{idx}"),
                ty,
                optional,
            });
        }
    }
    (has_self, params, variadic)
}

pub(super) fn strip_inline_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            return &line[..i];
        }
        i += 1;
    }
    line
}

pub(super) fn balanced_delims(s: &str) -> bool {
    let mut p = 0i32;
    let mut b = 0i32;
    let mut quote = None;
    for ch in s.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => p += 1,
            ')' => p -= 1,
            '{' => b += 1,
            '}' => b -= 1,
            _ => {}
        }
    }
    p <= 0 && b <= 0
}
