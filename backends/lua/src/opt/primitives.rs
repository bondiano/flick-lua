//! Lua target-valid primitive folding boundary (#836 / #831).
//!
//! Filters `flick_backend_support::opt::eval::ReviewedPrimitives` strictly
//! against `backends/lua/kernel.txt` and `LuaObservations`, ensuring:
//! - only reviewed pure `flick:` kernel primitives that Lua actually implements
//!   and that never suspend (`String.length`, `String.slice`, `List.length`,
//!   `List.get`) can fold at compile time;
//! - unimplemented bindings (`Int.parse`, `String.starts_with`, etc.) and any
//!   host-observable foreign binding always decline cleanly;
//! - UTF-16 code-unit lengths/slicing, WTF-8 surrogate handling, 32-bit exact
//!   wrapping `Int`, and IEEE 754 `Float` (`-0.0`, `NaN`, 53-bit `EXACT`) match
//!   the Lua kernel (#831) bit-for-bit.

use flick_backend_support::Known;
use flick_backend_support::opt::eval::{NativePrimitive, ReviewedPrimitives};
use flick_ir::{Foreign, Module};

use crate::kernel::{self, Table};
use crate::observations::LuaObservations;

/// Builds the Lua target-validated `ReviewedPrimitives` table from `modules`.
pub(crate) fn lua_primitives(
    modules: &[Module],
    is_builtin: &dyn Fn(&str) -> bool,
    known: &Known<'_>,
) -> ReviewedPrimitives {
    let kernel_table = kernel::table();
    ReviewedPrimitives::build(modules, is_builtin, known, &|_module, foreign, prim| {
        lua_target_allows(&kernel_table, foreign, prim)
    })
}

/// True ONLY when `foreign` binds a canonical `flick:` kernel primitive that
/// `backends/lua/kernel.txt` marks `implemented` (non-suspending) and whose
/// observation contract does not block optimization.
pub(crate) fn lua_target_allows(
    kernel_table: &Table<'_>,
    foreign: &Foreign,
    prim: NativePrimitive,
) -> bool {
    let Some((from, export)) = foreign.binding.module_export() else {
        return false;
    };
    let (expected_from, expected_export) = prim.binding();
    if from != expected_from || export != expected_export {
        return false;
    }
    if LuaObservations::parse(foreign).blocks_optimization(foreign) {
        return false;
    }
    kernel_table
        .row(from, export)
        .is_some_and(|row| row.implemented && !row.suspends)
}
