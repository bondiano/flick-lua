//! Cross-lane integration tests proving `#836` (shared optimization & direct
//! workers), `#837` (escape-bounded scalarization & `live_local_delta`), and
//! `#838` (Lua cost model, VM-limit protection, explanation reports, and
//! deterministic optimization cache) cooperate end-to-end.

use std::collections::BTreeMap;

use flick_backend::{ModuleInput, ModuleRole, Profile};
use flick_ir::{
    Arith, BinOp, Dict, Exported, Exports, ExprKind, Initialization, InstanceInfo, Item, ItemKind,
    Module, Num,
};

use super::super::cache::OptimizationCache;
use super::super::cost::DecisionKind;
use super::super::{Target, build_with_plan};
use super::{
    app, binary, block, boolean, ex, global, if_, int, lambda, let_, local, method, program, sp,
    value,
};
use crate::optimize;
use crate::profiles::{DIALECTS, Dialect};
use crate::reach;
use crate::tests::{NoInputs, build_request};

const ADD: BinOp = BinOp::Arith(Arith::Add, Num::Int);

fn dialect(tag: &str) -> &'static Dialect {
    DIALECTS.iter().find(|d| d.tag == tag).expect("a dialect")
}

fn record(fields: &[(&str, flick_ir::Expr)]) -> flick_ir::Expr {
    ex(ExprKind::Record(
        fields
            .iter()
            .map(|(k, v)| ((*k).into(), v.clone()))
            .collect(),
    ))
}

fn field(base: flick_ir::Expr, label: &str) -> flick_ir::Expr {
    ex(ExprKind::Field(Box::new(base), label.into()))
}

fn release_request(
    platform: &str,
    tags: &[&str],
    prog: &flick_ir::Program,
) -> flick_backend::BuildRequest {
    let mods = prog
        .modules
        .iter()
        .map(|m| ModuleInput {
            name: m.name.clone(),
            role: if m.name == "Prelude" {
                ModuleRole::Builtin
            } else {
                ModuleRole::Own
            },
            package: None,
            output: format!("{}.lua", m.name),
            interface: None,
        })
        .collect();
    let mut req = build_request(platform, tags, prog, mods);
    req.target.profile = Profile::Release;
    req
}

fn cooperation_program() -> flick_ir::Program {
    // 1. #836 direct uncurried worker: `add2 a b = a + b`
    let add2 = value(
        "add2",
        lambda(&["a", "b"], binary(ADD, local("a"), local("b"))),
    );

    // 2. #837 non-escaping local record from a conditional in a small function -> scalarizes cleanly.
    let small = value(
        "small",
        lambda(
            &["n"],
            block(
                vec![let_(
                    "rec",
                    if_(
                        binary(BinOp::Gt, local("n"), int(0)),
                        record(&[
                            ("x", local("n")),
                            ("y", binary(ADD, local("n"), int(1))),
                            ("z", int(2)),
                        ]),
                        record(&[("x", int(0)), ("y", int(2)), ("z", int(3))]),
                    ),
                )],
                app(
                    app(global("App", "add2"), field(local("rec"), "x")),
                    binary(ADD, field(local("rec"), "y"), field(local("rec"), "z")),
                ),
            ),
        ),
    );

    // 3. Function near Lua 5.1's 200-local limit (165 genuinely live locals > soft_locals=160)
    //    plus a 4-field non-escaping record -> #838 profile budget caps local delta to 0,
    //    so #837 backs off scalarization with `escape:local-pressure-cap`, while #838 slot
    //    reuse/outlining keeps the emitted chunk well under 200 locals.
    let mut crowded_stmts = Vec::with_capacity(166);
    for i in 0..165 {
        crowded_stmts.push(flick_ir::Stmt::Var {
            name: format!("v{i}"),
            value: binary(ADD, local("n"), int(i)),
            ty: None,
        });
    }
    crowded_stmts.push(let_(
        "big_rec",
        if_(
            binary(BinOp::Gt, ex(ExprKind::Var("v164".into())), int(0)),
            record(&[
                ("a", ex(ExprKind::Var("v164".into()))),
                ("b", int(10)),
                ("c", int(20)),
                ("d", int(30)),
            ]),
            record(&[("a", int(1)), ("b", int(2)), ("c", int(3)), ("d", int(4))]),
        ),
    ));
    let mut crowded_ret = binary(
        ADD,
        binary(
            ADD,
            field(local("big_rec"), "a"),
            field(local("big_rec"), "b"),
        ),
        binary(
            ADD,
            field(local("big_rec"), "c"),
            field(local("big_rec"), "d"),
        ),
    );
    for i in 0..165 {
        crowded_ret = binary(ADD, crowded_ret, ex(ExprKind::Var(format!("v{i}"))));
    }
    let crowded = value("crowded", lambda(&["n"], block(crowded_stmts, crowded_ret)));

    let main = value(
        "main",
        lambda(
            &["n"],
            binary(
                ADD,
                app(global("App", "small"), local("n")),
                app(global("App", "crowded"), local("n")),
            ),
        ),
    );

    let mut prog = program(vec![add2, small, crowded, main]);
    for name in ["add2", "small", "crowded", "main"] {
        prog.modules[1].exports.values.push(Exported {
            name: name.into(),
            sync: None,
            projection: None,
        });
    }
    prog
}

#[test]
fn cross_lane_836_837_838_cooperation_backs_off_near_local_limit_and_reports() {
    let mut prog = cooperation_program();
    let req = release_request("love", &["lua", "lua51"], &prog);
    let mut reached = reach::walk(&prog, &req, &mut |_, _| {});
    let mut opt_cache = OptimizationCache::default();
    let (ir_opt, _) = optimize::optimize_with_cache(&mut prog, &req, &reached, &mut opt_cache);
    reached = reach::walk(&prog, &req, &mut |_, _| {});

    let target = Target {
        name: "lua/love",
        dialect: dialect("lua51"),
        release: true,
    };
    let (artifacts, reports) = build_with_plan(
        &prog,
        &req,
        &reached,
        &target,
        None,
        Some(&ir_opt),
        None,
        true,
        &mut NoInputs,
    )
    .expect("integrated #836+#837+#838 release build must succeed");

    let app_lua = artifacts
        .iter()
        .find(|a| a.path == "App.lua")
        .expect("App.lua emitted");
    let code = String::from_utf8_lossy(&app_lua.bytes);

    let app_report = reports
        .iter()
        .find(|r| r.module == "App")
        .expect("App optimization report");
    assert!(app_report.peak_locals_after <= 200, "{app_report:?}");

    // #836 direct worker reported in #838 report.
    assert!(
        app_report.decisions.iter().any(|d| {
            d.kind == DecisionKind::InlineCall
                && d.site == "App.add2"
                && d.accepted
                && d.reason.contains("direct-worker")
        }),
        "expected #836 direct-worker decision in report: {:?}",
        app_report.decisions
    );

    // #837 accepted scalarization in `small` reported in #838 report.
    assert!(
        app_report.decisions.iter().any(|d| {
            d.kind == DecisionKind::ScalarizeProjection && d.site == "App.small::rec" && d.accepted
        }),
        "expected accepted #837 scalarization for App.small::rec: {:?}",
        app_report.decisions
    );

    // #837 backed off in `crowded` due to #838 local pressure cap!
    assert!(
        app_report.decisions.iter().any(|d| {
            d.kind == DecisionKind::ScalarizeProjection
                && d.site == "App.crowded::big_rec"
                && !d.accepted
                && d.reason.contains("local-pressure-cap")
                && d.fallback_retained
        }),
        "expected local-pressure-cap backoff for App.crowded::big_rec: {:?}",
        app_report.decisions
    );

    // Emitted Lua confirms `crowded` kept canonical table while `small` scalarized to plain locals.
    assert!(
        code.contains("big_rec.a") && code.contains("{a ="),
        "crowded should keep canonical record table: {code}"
    );
    assert!(
        code.contains("local rec_x") && !code.contains("{x ="),
        "small should scalarize `rec` into plain Lua locals: {code}"
    );
    let json = app_report.to_json();
    assert!(json.contains("local-pressure-cap"), "{json}");
    assert!(!app_report.to_summary_lines().is_empty());
}

fn show_instance(body: flick_ir::Expr) -> Item {
    Item {
        kind: ItemKind::Instance {
            info: Box::new(InstanceInfo {
                module: "Helper".into(),
                name: "Helper$ShowInt".into(),
                class: ("Prelude".into(), "Show".into()),
                span: (0, 0),
                context: vec![],
                supers: vec![],
                derived: None,
                defaults: vec![],
                generic: None,
                enumerates: None,
            }),
            methods: vec![("show".into(), lambda(&["x"], body))],
        },
        span: sp(0, 0),
    }
}

#[test]
fn optimization_cache_wraps_ir_pass_and_invalidates_on_contract_changes() {
    let helper_mod = Module {
        name: "Helper".into(),
        items: vec![value("factor", int(2)), show_instance(local("x"))],
        types: vec![],
        preambles: vec![],
        labels: BTreeMap::new(),
        initialization: Initialization::default(),
        records: BTreeMap::new(),
        package: None,
        exports: Exports::default(),
    };
    let inst_dict = Dict::Instance {
        module: "Helper".into(),
        name: "Helper$ShowInt".into(),
        args: vec![],
    };
    let mut base_prog = program(vec![value(
        "main",
        lambda(
            &["n"],
            app(
                method(inst_dict, "show"),
                binary(ADD, global("Helper", "factor"), local("n")),
            ),
        ),
    )]);
    base_prog.modules.insert(1, helper_mod);

    let mut cache = OptimizationCache::default();

    // Run 1: cold miss populates cache.
    let mut p1 = base_prog.clone();
    let req1 = release_request("wow-retail", &["lua", "lua51"], &p1);
    let r1 = reach::walk(&p1, &req1, &mut |_, _| {});
    let (_, hits1) = optimize::optimize_with_cache(&mut p1, &req1, &r1, &mut cache);
    assert_eq!(hits1, 0);

    // Run 2: identical inputs -> warm cache hit for both own modules (`Helper` and `App`).
    let mut p2 = base_prog.clone();
    let r2 = reach::walk(&p2, &req1, &mut |_, _| {});
    let (_, hits2) = optimize::optimize_with_cache(&mut p2, &req1, &r2, &mut cache);
    assert_eq!(hits2, 2);
    assert_eq!(p1.modules[2].items, p2.modules[2].items);

    // Run 3: host API snapshot changes (`wow-retail` -> `wow-forever`) -> cache invalidates.
    let mut p3 = base_prog.clone();
    let req_forever = release_request("wow-forever", &["lua", "lua51"], &p3);
    let r3 = reach::walk(&p3, &req_forever, &mut |_, _| {});
    let (_, hits3) = optimize::optimize_with_cache(&mut p3, &req_forever, &r3, &mut cache);
    assert_eq!(hits3, 0);

    // Run 4: imported body (`Helper.factor`) changes -> `App` & `Helper` both invalidate.
    let mut p4 = base_prog.clone();
    p4.modules[1].items[0] = value("factor", int(99));
    let r4 = reach::walk(&p4, &req1, &mut |_, _| {});
    let (_, hits4) = optimize::optimize_with_cache(&mut p4, &req1, &r4, &mut cache);
    assert_eq!(hits4, 0);

    // Run 5: resolved dictionary/instance evidence changes -> cache invalidates.
    let mut p5 = base_prog.clone();
    p5.modules[1].items[1] = show_instance(boolean(true));
    let r5 = reach::walk(&p5, &req1, &mut |_, _| {});
    let (_, hits5) = optimize::optimize_with_cache(&mut p5, &req1, &r5, &mut cache);
    assert_eq!(hits5, 0);

    // Run 6: numeric policy (`ffi` + `luajit`) changes -> cache invalidates.
    let mut p6 = base_prog.clone();
    let req_ffi = release_request("love", &["lua", "luajit", "ffi"], &p6);
    let r6 = reach::walk(&p6, &req_ffi, &mut |_, _| {});
    let (_, hits6) = optimize::optimize_with_cache(&mut p6, &req_ffi, &r6, &mut cache);
    assert_eq!(hits6, 0);
}
