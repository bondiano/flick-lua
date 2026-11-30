//! Host-named `@export "name"` wrapper generation (`_flick/exports.lua`).
//!
//! Exposes each validated `@export "name"` on `ns.exports.<name>` as an
//! uncurried Lua function adapted through `flick.lua-ffi@0.1.0`, preserving
//! staged evaluation, partial-application captures, and value-ABI boundaries.

use flick_ir::{ItemKind, Span, Stage};

use super::super::ast::{Expr, ExprKind, Name, Stmt, StmtKind};
use super::super::names::{NAMESPACE, Namer};
use super::Lowering;
use super::foreign_abi::AbiType;
use crate::exports::ValidExport;

impl Lowering<'_> {
    /// Emits `ns.exports = {}` and one host-callable wrapper per `@export "name"`.
    pub(crate) fn exports(&mut self, entries: &[ValidExport<'_>], span: Span) -> Vec<Stmt> {
        self.module = "";
        self.names = Namer::new();
        let mut stmts = Vec::new();
        let ns = Name::new(NAMESPACE.to_owned());
        let exports_local = self.names.fresh("E");
        stmts.push(Stmt::new(
            StmtKind::Local(
                exports_local.clone(),
                Some(Expr::new(ExprKind::Table(vec![]), span)),
            ),
            span,
        ));
        stmts.push(Stmt::new(
            StmtKind::Assign(
                Expr::name(&ns, span).field("exports"),
                Expr::name(&exports_local, span),
            ),
            span,
        ));

        for entry in entries {
            let item = self.items.get(&(entry.module, entry.symbol)).copied();
            let ty = match item {
                Some(ItemKind::Value { ty, .. }) => ty.as_deref(),
                Some(ItemKind::Foreign(f)) => f.ty.as_deref(),
                _ => None,
            };
            let Some(ty) = ty else {
                let what = format!(
                    "`@export \"{}\"` on `{}.{}`",
                    entry.export_name, entry.module, entry.symbol
                );
                self.unsupported(entry.span, &what, "its type is not known in IR");
                continue;
            };
            let (stages, result_ty) = ty.fun_stages();
            if stages.iter().any(|(_, s)| *s == Stage::Runtime)
                && self
                    .sync
                    .item_behavior(entry.module, entry.symbol)
                    .may_suspend()
            {
                let what = format!(
                    "`@export \"{}\"` on `{}.{}`",
                    entry.export_name, entry.module, entry.symbol
                );
                self.unsupported(
                    entry.span,
                    &what,
                    "suspending host exports cannot cross a synchronous Lua host callback",
                );
                continue;
            }
            let mut param_abis = Vec::with_capacity(stages.len());
            let mut bad = None;
            for (p, _) in &stages {
                match self.classify_abi(p) {
                    Ok(abi) => param_abis.push(abi),
                    Err(why) => {
                        bad = Some(why);
                        break;
                    }
                }
            }
            let result_abi = match bad {
                Some(why) => Err(why),
                None => self.classify_abi(result_ty),
            };
            let result_abi = match result_abi {
                Ok(abi) => abi,
                Err(why) => {
                    let what = format!(
                        "`@export \"{}\"` on `{}.{}`",
                        entry.export_name, entry.module, entry.symbol
                    );
                    self.unsupported(entry.span, &what, why);
                    continue;
                }
            };

            let target_expr = Expr::name(&ns, entry.span)
                .index(Expr::str(entry.module, entry.span))
                .field(entry.symbol);
            let wrapped = if param_abis.is_empty() {
                // Exported non-function value: convert directly across Lua value ABI.
                self.convert_to_host(target_expr, &result_abi, entry.span)
            } else {
                let target_name = self.names.fresh("fn");
                stmts.push(Stmt::new(
                    StmtKind::Local(target_name.clone(), Some(target_expr)),
                    entry.span,
                ));
                if matches!(result_abi, AbiType::Callback { .. }) || !param_abis.is_empty() {
                    self.build_uncurried_wrapper(&target_name, &param_abis, &result_abi, entry.span)
                } else {
                    Expr::name(&target_name, entry.span)
                }
            };
            let slot = Expr::name(&exports_local, entry.span).field(entry.export_name);
            stmts.push(Stmt::new(StmtKind::Assign(slot, wrapped), entry.span));
        }
        stmts
    }
}
