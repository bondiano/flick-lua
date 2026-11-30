//! Unit tests for Lua cost model, lexical liveness / safe local-slot reuse,
//! guarded outlining, multi-chunk module partitioning, optimization reports,
//! and deterministic cache invalidation (#838).

use flick_backend::{ModuleInput, ModuleRole, Profile};
use flick_ir::BinOp as IrBinOp;

use super::super::ast::{
    BinOp, Block, Expr, ExprKind as Lua, Field, Function, Last, LastKind, Name, Stmt, StmtKind,
};
use super::super::cache::{CacheKey, CacheKeyInputs, OptimizationCache};
use super::super::cost::{
    CostDelta, CostEngine, DecisionGuards, DecisionKind, DecisionOutcome, DeclineReason,
    FunctionCost, OptimizationReport, ProfileBudget,
};
use super::super::limits::check;
use super::super::liveness::reuse_local_slots;
use super::super::outline::{GuardDecline, OutlineGuards, outline_chunk, partition_module_chunks};
use super::super::{Target, build_with_report, print};
use super::{binary, block, boolean, lambda, let_, local, program, sp, value};
use crate::profiles::{DIALECTS, Dialect};
use crate::reach;
use crate::tests::{NoInputs, build_request};

fn dialect(tag: &str) -> &'static Dialect {
    DIALECTS.iter().find(|d| d.tag == tag).expect("a dialect")
}

fn name(text: &str) -> Name {
    Name::new(text.to_owned())
}

fn stmt(kind: StmtKind) -> Stmt {
    Stmt::new(kind, sp(0, 0))
}

fn lua(kind: Lua) -> Expr {
    Expr::new(kind, sp(0, 0))
}

#[test]
fn safe_slot_reuse_rescues_over_200_sequential_locals_and_preserves_closures() {
    let mut seq = vec![
        stmt(StmtKind::Local(
            name("cap_a"),
            Some(lua(Lua::Number("1".into()))),
        )),
        stmt(StmtKind::Local(
            name("f1"),
            Some(lua(Lua::Function(Box::new(Function {
                params: vec![],
                body: Block {
                    stmts: vec![],
                    last: Some(Last {
                        kind: LastKind::Return(Expr::name(&name("cap_a"), sp(0, 0))),
                        span: sp(0, 0),
                    }),
                },
                span: sp(0, 0),
            })))),
        )),
        stmt(StmtKind::Local(
            name("cap_b"),
            Some(lua(Lua::Number("2".into()))),
        )),
        stmt(StmtKind::Local(
            name("f2"),
            Some(lua(Lua::Function(Box::new(Function {
                params: vec![],
                body: Block {
                    stmts: vec![],
                    last: Some(Last {
                        kind: LastKind::Return(Expr::name(&name("cap_b"), sp(0, 0))),
                        span: sp(0, 0),
                    }),
                },
                span: sp(0, 0),
            })))),
        )),
        stmt(StmtKind::Local(
            name("t0"),
            Some(lua(Lua::Number("10".into()))),
        )),
    ];
    for i in 1..230 {
        let prev = Expr::name(&name(&format!("t{}", i - 1)), sp(0, 0));
        let next = Expr::binary(BinOp::Add, prev, lua(Lua::Number("1".into())), sp(0, 0));
        seq.push(stmt(StmtKind::Local(name(&format!("t{i}")), Some(next))));
    }
    let mut blk = Block {
        stmts: seq,
        last: Some(Last {
            kind: LastKind::Return(Expr::name(&name("t229"), sp(0, 0))),
            span: sp(0, 0),
        }),
    };
    assert!(!check(&blk, sp(0, 0), dialect("lua51")).is_empty());
    let summary = reuse_local_slots(&mut blk, 16);
    assert!(summary.slots_reused >= 200, "{summary:?}");
    assert_eq!(summary.preserved_captures, 2, "{summary:?}");
    assert_eq!(check(&blk, sp(0, 0), dialect("lua51")), vec![]);
    let code = print::chunk(&blk).code;
    assert!(!code.contains("\ncap_a ="), "{code}");
    assert!(!code.contains("\ncap_b ="), "{code}");
    assert!(code.contains("local cap_a = 1"), "{code}");
    assert!(code.contains("local cap_b = 2"), "{code}");
}

#[test]
fn outlining_respects_caller_sensitive_finalizer_and_captured_mutable_guards() {
    let make_body = |extra: Stmt| {
        let mut body_stmts = Vec::new();
        for i in 0..185 {
            body_stmts.push(stmt(StmtKind::Local(
                name(&format!("v{i}")),
                Some(lua(Lua::Number(format!("{i}")))),
            )));
            if i == 10 {
                body_stmts.push(extra.clone());
            }
        }
        let body = Block {
            stmts: body_stmts,
            last: Some(Last {
                kind: LastKind::Return(Expr::name(&name("mut_x"), sp(0, 0))),
                span: sp(0, 0),
            }),
        };
        let func = Function {
            params: vec![name("mut_x")],
            body,
            span: sp(0, 0),
        };
        Block {
            stmts: vec![stmt(StmtKind::Assign(
                Expr::name(&name("M"), sp(0, 0)).field("big"),
                lua(Lua::Function(Box::new(func))),
            ))],
            last: None,
        }
    };

    let mut guards = OutlineGuards::default();
    guards.blocked_globals.insert("pcall".into());

    let pcall_stmt = stmt(StmtKind::Call(
        Expr::name(&name("pcall"), sp(0, 0)).call(vec![lua(Lua::Number("1".into()))]),
    ));
    let mut b1 = make_body(pcall_stmt);
    let out1 = outline_chunk(&mut b1, dialect("lua51"), &guards);
    assert!(
        out1.declines
            .iter()
            .any(|(_, r)| *r == GuardDecline::CallerSensitiveGuard),
        "{out1:?}"
    );

    let defer_stmt = stmt(StmtKind::Call(
        Expr::name(&name("K"), sp(0, 0))
            .field("defer")
            .call(vec![lua(Lua::Number("1".into()))]),
    ));
    let mut b2 = make_body(defer_stmt);
    let out2 = outline_chunk(&mut b2, dialect("lua51"), &guards);
    assert!(
        out2.declines
            .iter()
            .any(|(_, r)| *r == GuardDecline::StageOrFinalizerGuard),
        "{out2:?}"
    );

    let mut_stmt = stmt(StmtKind::Assign(
        Expr::name(&name("mut_x"), sp(0, 0)),
        lua(Lua::Number("9".into())),
    ));
    let mut b3 = make_body(mut_stmt);
    let out3 = outline_chunk(&mut b3, dialect("lua51"), &guards);
    assert!(
        out3.declines
            .iter()
            .any(|(_, r)| *r == GuardDecline::CapturedMutableGuard),
        "{out3:?}"
    );
    assert!(out3.helpers_created > 0, "pure slices should still outline");
}

#[test]
fn chunk_partitioning_splits_oversized_luajit_module_and_skips_preambles() {
    let make_table_item = |item_name: &str, base: usize| {
        let fields = (0..40_000)
            .map(|i| Field::Item(lua(Lua::Number(format!("{}.5", base + i)))))
            .collect();
        vec![stmt(StmtKind::Assign(
            Expr::name(&name("M"), sp(0, 0)).field(item_name),
            lua(Lua::Table(fields)),
        ))]
    };
    let groups = vec![make_table_item("a", 0), make_table_item("b", 40_000)];
    let part = partition_module_chunks(
        "App",
        "App.lua",
        sp(0, 0),
        &[],
        &[],
        groups.clone(),
        dialect("luajit"),
    );
    assert_eq!(part.split_count, 1);
    assert_eq!(part.chunks.len(), 2);
    assert_eq!(part.chunks[0].0, "App.lua");
    assert_eq!(part.chunks[1].0, "App__part2.lua");
    for (_, blk) in &part.chunks {
        assert_eq!(check(blk, sp(0, 0), dialect("luajit")), vec![]);
    }

    let pre = vec![stmt(StmtKind::Raw("local helper = 1".into()))];
    let declined = partition_module_chunks(
        "App",
        "App.lua",
        sp(0, 0),
        &pre,
        &[],
        groups,
        dialect("luajit"),
    );
    assert_eq!(declined.split_count, 0);
    assert_eq!(declined.decline, Some(GuardDecline::PreambleGuard));
}

#[test]
fn cost_engine_enforces_vm_limits_and_recursion() {
    let budget = ProfileBudget::for_target(dialect("luajit"), None);
    let mut eng = CostEngine::new(budget);
    let base = FunctionCost {
        peak_locals: 195,
        peak_registers: 210,
        estimated_instructions: 40,
        estimated_bytes: 200,
        ..FunctionCost::default()
    };

    assert!(matches!(
        eng.evaluate(
            DecisionKind::InlineCall,
            "App.hot",
            Some("App.helper"),
            &base,
            CostDelta {
                locals: 10,
                ..CostDelta::default()
            },
            DecisionGuards::NONE,
            50,
            false,
        ),
        DecisionOutcome::Declined(DeclineReason::VmLocalLimit {
            projected: 205,
            limit: 200
        })
    ));

    assert!(eng.enter_callee("App.rec"));
    assert!(matches!(
        eng.evaluate(
            DecisionKind::SpecializeDict,
            "App.rec",
            Some("App.rec"),
            &base,
            CostDelta {
                specializations: 1,
                ..CostDelta::default()
            },
            DecisionGuards::NONE,
            80,
            false,
        ),
        DecisionOutcome::Declined(DeclineReason::RecursionGuard { .. })
    ));
    eng.leave_callee("App.rec");
}

#[test]
fn cost_engine_enforces_bounded_trials_and_reports() {
    let mut budget = ProfileBudget::for_target(dialect("luajit"), None);
    budget.max_trials = 2;
    budget.max_specializations = 1;
    let mut eng = CostEngine::new(budget);
    let small = FunctionCost {
        peak_locals: 20,
        peak_registers: 30,
        estimated_instructions: 16,
        estimated_bytes: 80,
        ..FunctionCost::default()
    };
    assert!(matches!(
        eng.evaluate(
            DecisionKind::SpecializeDict,
            "App.sum",
            None,
            &small,
            CostDelta {
                specializations: 1,
                instructions: 8,
                bytes: 20,
                ..CostDelta::default()
            },
            DecisionGuards::NONE,
            100,
            false,
        ),
        DecisionOutcome::Accepted { .. }
    ));
    assert!(matches!(
        eng.evaluate(
            DecisionKind::SpecializeDict,
            "App.sum2",
            None,
            &small,
            CostDelta {
                specializations: 1,
                ..CostDelta::default()
            },
            DecisionGuards::NONE,
            100,
            false,
        ),
        DecisionOutcome::Declined(DeclineReason::SpecializationBudgetExhausted {
            used: 1,
            limit: 1
        })
    ));
    assert!(matches!(
        eng.evaluate(
            DecisionKind::ScalarizeProjection,
            "App.p",
            None,
            &small,
            CostDelta::default(),
            DecisionGuards::NONE,
            100,
            false,
        ),
        DecisionOutcome::Declined(DeclineReason::TrialBudgetExhausted { used: 2, limit: 2 })
    ));

    let report = OptimizationReport {
        module: "App".into(),
        profile: "love-11.5".into(),
        dialect: "luajit-2.1".into(),
        cache_key: "abc".into(),
        decisions: eng.decisions,
        compile_work_units: eng.compile_work_units,
        emitted_bytes: 220,
        emitted_chunks: 1,
        ..OptimizationReport::default()
    };
    let json = report.to_json();
    assert!(json.contains("\"spec-budget (1/1)\""), "{json}");
    assert!(json.contains("\"fallback_retained\":true"), "{json}");
    assert!(!report.to_summary_lines().is_empty());
}

#[test]
fn cache_key_invalidates_on_snapshot_dict_imported_body_and_numeric_policy() {
    let base = CacheKeyInputs {
        module: "App".into(),
        ir_body_digest: "body-v1".into(),
        imported_bodies_digest: "imp-v1".into(),
        resolved_evidence_digest: "dict-v1".into(),
        backend_version: "flick/lua@0.1.0".into(),
        ir_version: "0.19.0".into(),
        kernel_version: "kern-v1".into(),
        abi_version: "abi-v1".into(),
        dialect: "lua-5.1".into(),
        host_profile: "wow-retail".into(),
        host_api_snapshot_digest: "snap-retail".into(),
        build_profile: "release".into(),
        numeric_policy: "ieee754:neg0=false:ffi64=false:jit=false".into(),
        relevant_options: vec![("option.dialect".into(), "lua51".into())],
    };
    let k_base = CacheKey::compute(&base);
    assert_eq!(k_base, CacheKey::compute(&base));

    let mut snap = base.clone();
    snap.host_api_snapshot_digest = "snap-forever".into();
    assert_ne!(k_base, CacheKey::compute(&snap));

    let mut dict = base.clone();
    dict.resolved_evidence_digest = "dict-v2".into();
    assert_ne!(k_base, CacheKey::compute(&dict));

    let mut imp = base.clone();
    imp.imported_bodies_digest = "imp-v2".into();
    assert_ne!(k_base, CacheKey::compute(&imp));

    let mut num = base.clone();
    num.numeric_policy = "ieee754:neg0=true:ffi64=true:jit=true".into();
    assert_ne!(k_base, CacheKey::compute(&num));

    let mut cache = OptimizationCache::new(4, 2);
    assert!(cache.should_retry(&k_base));
    assert!(cache.record_failure(&k_base));
    assert_eq!(cache.failure_count(&k_base), 1);
    assert!(!cache.record_failure(&k_base));
    assert!(!cache.should_retry(&k_base));
}

#[test]
fn release_build_with_report_rescues_230_sequential_lets() {
    let mut let_stmts = vec![let_("x0", boolean(true))];
    for i in 1..230 {
        let_stmts.push(let_(
            &format!("x{i}"),
            binary(IrBinOp::And, local(&format!("x{}", i - 1)), boolean(true)),
        ));
    }
    let prog = program(vec![value(
        "main",
        lambda(&["_"], block(let_stmts, local("x229"))),
    )]);
    let mut req = build_request(
        "love",
        &["lua", "lua51"],
        &prog,
        vec![
            ModuleInput {
                name: "Prelude".into(),
                role: ModuleRole::Builtin,
                package: None,
                output: "Prelude.lua".into(),
                interface: None,
            },
            ModuleInput {
                name: "App".into(),
                role: ModuleRole::Own,
                package: None,
                output: "App.lua".into(),
                interface: None,
            },
        ],
    );
    req.target.profile = Profile::Release;
    let reached = reach::walk(&prog, &req, &mut |_, _| {});
    let target = Target {
        name: "lua/love",
        dialect: dialect("lua51"),
        release: true,
    };
    let (artifacts, reports) =
        build_with_report(&prog, &req, &reached, &target, None, &mut NoInputs)
            .expect("release slot reuse should rescue 230 sequential lets");
    assert!(artifacts.iter().any(|a| a.path == "App.lua"));
    let app_report = reports
        .iter()
        .find(|r| r.module == "App")
        .expect("App report");
    assert!(app_report.peak_locals_before > 200, "{app_report:?}");
    assert!(app_report.peak_locals_after <= 200, "{app_report:?}");
    assert!(!app_report.decisions.is_empty(), "{app_report:?}");
}
