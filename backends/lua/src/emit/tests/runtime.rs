//! Tests for runtime IR lowering, transitive `SyncAnalysis` proved-sync
//! classification, handler emission (`rt_handle_sync` vs `rt_handle_control`),
//! cold tasks, owner evidence, `ForeignMode::Sync` + `catch`, and module-scoped
//! kernel bindings.

use flick_ir::{
    Adapter, Binding, Expr, ExprKind, Foreign, ForeignMode, Handled, Handler, IrType, Item,
    ItemKind, Lift, Lit, OpArm, OpClass, Pat, Stage, TypeRef,
};

use super::{app, arm, ex, global, int, lambda, local, lua, program, sp, string, value};
use crate::check;
use crate::emit::sync_analysis::SyncAnalysis;
use crate::kernel;
use crate::tests::{expr as texpr, function, request};

fn named(name: &str) -> TypeRef {
    TypeRef::new(IrType::Named {
        module: "Prelude".into(),
        name: name.into(),
        args: vec![],
    })
}

fn arrow(param: TypeRef, stage: Stage, result: TypeRef) -> TypeRef {
    TypeRef::new(IrType::Fun {
        param,
        stage,
        result,
    })
}

fn perform(effect: &str, op: &str, stages: Vec<Stage>) -> Expr {
    ex(ExprKind::Perform {
        effect: effect.into(),
        op: op.into(),
        stages,
    })
}

fn rt_app(func: Expr, arg: Expr) -> Expr {
    ex(ExprKind::App {
        func: Box::new(func),
        arg: Box::new(arg),
        stage: Stage::Runtime,
        arg_first: false,
    })
}

#[test]
fn proved_sync_handlers_lower_to_rt_handle_sync_without_coroutines() {
    let body = rt_app(
        perform("App.Log", "write", vec![Stage::Runtime]),
        string("hi"),
    );
    let op = OpArm {
        name: "write".into(),
        class: OpClass::Tail,
        dicts: 0,
        arity: 1,
        covers: true,
        function: lambda(&["msg"], local("msg")),
    };
    let handler = Handler {
        effects: vec![Handled {
            effect: "App.Log".into(),
            operations: vec![op],
        }],
        body,
        ret: Some(lambda(&["v"], local("v"))),
        errors: vec![arm(Pat::Lit(Lit::Int(1)), int(99))],
    };
    let code = lua(vec![
        Item {
            kind: ItemKind::Service {
                name: "Log".into(),
                key: "App.Log".into(),
            },
            span: sp(0, 1),
        },
        value(
            "run",
            lambda(&["_"], ex(ExprKind::Handle(Box::new(handler)))),
        ),
    ]);
    assert!(code.contains("M.Log = K.rt_service(\"App.Log\")"), "{code}");
    assert!(code.contains("K.rt_handle_sync("), "{code}");
    assert!(!code.contains("K.rt_handle_control("), "{code}");
    assert!(
        code.contains("K.rt_perform(K.rt_service(\"App.Log\"), \"write\", nil, {\"hi\"})"),
        "{code}"
    );
    assert!(code.contains("K.rt_unmatched"), "{code}");
}

#[test]
fn control_handlers_lower_to_rt_handle_control_and_mark_transitive_callers() {
    let body = rt_app(perform("App.Yield", "ask", vec![Stage::Runtime]), int(1));
    let op = OpArm {
        name: "ask".into(),
        class: OpClass::Control,
        dicts: 0,
        arity: 1,
        covers: true,
        function: lambda(&["x", "resume"], rt_app(local("resume"), local("x"))),
    };
    let handler = Handler {
        effects: vec![Handled {
            effect: "App.Yield".into(),
            operations: vec![op],
        }],
        body: rt_app(global("App", "helper"), int(2)),
        ret: None,
        errors: vec![],
    };
    let items = vec![
        value("helper", lambda(&["_"], body)),
        value(
            "run",
            lambda(&["_"], ex(ExprKind::Handle(Box::new(handler.clone())))),
        ),
    ];
    let prog = program(items.clone());
    let analysis = SyncAnalysis::analyze(&prog, &kernel::table());
    assert!(analysis.item_behavior("App", "helper").may_control());
    assert!(!analysis.item_behavior("App", "helper").is_proved_sync());
    assert!(analysis.item_behavior("App", "helper").observes_env());
    assert!(!analysis.is_proved_sync_handler(&handler));

    let code = lua(items);
    assert!(code.contains("K.rt_handle_control("), "{code}");
    assert!(code.contains("class = \"control\""), "{code}");
}

#[test]
fn cold_task_await_owner_evidence_and_lift_lower_cleanly() {
    let task_expr = ex(ExprKind::Task(Box::new(int(7))));
    let awaited = ex(ExprKind::Await(Box::new(local("t"))));
    let ev = ex(ExprKind::WithOwnerEvidence(
        Box::new(ex(ExprKind::ReadOwnerEvidence)),
        Box::new(ex(ExprKind::Within("o".into(), Box::new(awaited)))),
    ));
    let lifted = ex(ExprKind::Lift(
        Box::new(lambda(&["x"], local("x"))),
        Lift::Stage {
            from: Stage::Pure,
            to: Stage::Runtime,
            result: None,
        },
    ));
    let code = lua(vec![
        value("cold", task_expr),
        value("run", lambda(&["o", "t"], ev)),
        value("lifted", lifted),
    ]);
    assert!(code.contains("K.rt_task(function()"), "{code}");
    assert!(code.contains("K.rt_read_owner_ev()"), "{code}");
    assert!(code.contains("K.rt_with_owner_ev("), "{code}");
    assert!(code.contains("K.rt_within(o, function()"), "{code}");
    assert!(code.contains("K.rt_await(t)"), "{code}");
    assert!(code.contains("M.lifted = function(x)"), "{code}");
}

#[test]
fn foreign_sync_with_catch_and_module_scoped_kernel_bindings_lower() {
    let sync_call = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "risky".into(),
            source_name: None,
            mode: ForeignMode::Sync,
            binding: Binding::Global {
                name: "host_risky".into(),
            },
            stages: vec![true],
            dicts: 0,
            arity: 1,
            adapter: Adapter::default(),
            catch: Some(lambda(&["msg"], local("msg"))),
            type_params: vec![],
            ty: Some(arrow(named("String"), Stage::Sync, named("Int"))),
        }),
        span: sp(0, 1),
    };
    let exit_ok = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "is_ok".into(),
            source_name: None,
            mode: ForeignMode::Pure,
            binding: Binding::Module {
                from: "flick:Exit".into(),
                name: "flickIsSuccess".into(),
            },
            stages: vec![false],
            dicts: 0,
            arity: 1,
            adapter: Adapter::default(),
            catch: None,
            type_params: vec![],
            ty: Some(arrow(named("Int"), Stage::Pure, named("Bool"))),
        }),
        span: sp(0, 1),
    };
    let cause_empty = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "empty_cause".into(),
            source_name: None,
            mode: ForeignMode::Pure,
            binding: Binding::Module {
                from: "flick:Cause".into(),
                name: "flickEmpty".into(),
            },
            stages: vec![],
            dicts: 0,
            arity: 0,
            adapter: Adapter::default(),
            catch: None,
            type_params: vec![],
            ty: Some(named("Int")),
        }),
        span: sp(0, 1),
    };
    let code = lua(vec![
        sync_call,
        exit_ok,
        cause_empty,
        value("use_risky", rt_app(global("App", "risky"), string("go"))),
        value("use_exit", app(global("App", "is_ok"), local("x"))),
    ]);
    assert!(code.contains("K.rt_pcall_catch(function()"), "{code}");
    assert!(code.contains("K.wrap32((host_risky(\"go\")))"), "{code}");
    assert!(code.contains("K.Exit.flickIsSuccess(x)"), "{code}");
    assert!(
        code.contains("M.empty_cause = K.Cause.flickEmpty"),
        "{code}"
    );
}

#[test]
fn wow_allows_proved_sync_await_but_refuses_suspending_await() {
    // Proved-sync cold task awaited on WoW succeeds.
    let sync_task = texpr(
        ExprKind::Task(Box::new(texpr(ExprKind::Lit(flick_ir::Lit::Int(1)), 0, 1))),
        0,
        2,
    );
    let sync_req = request(
        "wow-retail",
        &["lua", "lua51"],
        vec![function(
            "main",
            texpr(ExprKind::Await(Box::new(sync_task)), 4, 12),
        )],
    );
    assert!(
        check::check(&sync_req).is_ok(),
        "proved-sync await should pass on WoW"
    );

    // Task calling `flick:Effect/sleep` awaited on WoW is refused.
    let sleep_item = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "sleep".into(),
            source_name: None,
            mode: ForeignMode::Effect,
            binding: Binding::Module {
                from: "flick:Effect".into(),
                name: "sleep".into(),
            },
            stages: vec![true],
            dicts: 0,
            arity: 1,
            adapter: Adapter::default(),
            catch: None,
            type_params: vec![],
            ty: None,
        }),
        span: sp(0, 1),
    };
    let sleep_call = texpr(
        ExprKind::App {
            func: Box::new(texpr(
                ExprKind::Global {
                    module: "App".into(),
                    name: "sleep".into(),
                    type_args: vec![],
                },
                5,
                10,
            )),
            arg: Box::new(texpr(ExprKind::Lit(flick_ir::Lit::Int(1)), 11, 12)),
            stage: Stage::Runtime,
            arg_first: false,
        },
        5,
        12,
    );
    let async_task = texpr(ExprKind::Task(Box::new(sleep_call)), 2, 14);
    let async_req = request(
        "wow-retail",
        &["lua", "lua51"],
        vec![
            sleep_item,
            function("main", texpr(ExprKind::Await(Box::new(async_task)), 16, 28)),
        ],
    );
    let errs = check::check(&async_req).expect_err("suspending await must be refused on WoW");
    assert!(
        errs.iter()
            .any(|d| d.message.contains("asynchronous suspension (`await`)")),
        "{errs:#?}"
    );
}
