//! Lua source from the IR, in three steps:
//!
//! 1. [`lower`] builds a structured Lua program ([`ast`]) from the pure core
//!    of the IR, refusing what the target cannot compute exactly;
//! 2. [`limits`] counts what each generated function needs of the dialect's
//!    VM, refusing what it would not load;
//! 3. [`print`] writes deterministic text and the Flick span of each line.
//!
//! Every refusal is `P012` at the Flick source of what is refused; in a
//! built-in module, at the project's expression that reached it.

mod artifacts;
pub(crate) mod ast;
mod build;
pub(crate) mod cache;
pub(crate) mod cost;
pub(crate) mod limits;
pub(crate) mod liveness;
pub(crate) mod love_bundle;
pub(crate) mod love_zip;
pub(crate) mod lower;
pub(crate) mod names;
pub(crate) mod outline;
pub(crate) mod print;
pub(crate) mod sync_analysis;
pub(crate) mod wow;

use flick_backend::{Diagnostic, Span as SourceSpan};
use flick_ir::Span;

use crate::profiles::Dialect;
use crate::refusal;
pub(crate) use artifacts::{
    KERNEL_CHUNKS, TEST_ENTRY, artifact, artifact_id, kernel_path, kernel_prologue, prologue,
};
#[cfg(test)]
pub(crate) use artifacts::{kernel_paths, kernel_sources};
pub(crate) use build::build_with_plan;
#[cfg(test)]
pub(crate) use build::build_with_report;

/// What the target cannot run or load, at its Flick source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub message: String,
    pub span: Span,
}

impl Refusal {
    /// The `P012` diagnostic of the refusal, at its span.
    pub(crate) fn diagnostic(self) -> Diagnostic {
        let span = SourceSpan {
            file: self.span.file.index(),
            start: self.span.start,
            end: self.span.end,
        };
        refusal(self.message, Some(span), vec![])
    }
}

/// The target code is generated for: its name in messages (`lua/love`),
/// the dialect its environment selects, and whether release lowering is active.
pub(crate) struct Target<'a> {
    pub name: &'a str,
    pub dialect: &'static Dialect,
    pub release: bool,
}

#[cfg(test)]
mod tests;
