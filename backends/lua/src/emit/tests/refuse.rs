//! What the emitter refuses, at the Flick source of each: effects,
//! non-pure stages, kernel bindings and the operators whose exact
//! semantics are the kernel's. Nothing is approximated.

use flick_backend::Severity;
use flick_ir::{
    Adapter, Arith, BinOp, Binding, Dict, ExprKind, Foreign, ForeignMode, InstanceInfo, Item,
    ItemKind, Lit, Num, Param, Pat, Stage,
};

use super::{
    app, arm, at, emit, ex, float, global, int, lambda, local, method, refusals, sp, value,
};

fn message_at(found: &[(String, (u32, u32))], text: &str, span: (u32, u32)) {
    assert!(
        found.iter().any(|(m, s)| m.contains(text) && *s == span),
        "no refusal containing {text:?} at {span:?}: {found:#?}"
    );
}

#[test]
fn a_generator_is_refused_where_it_is() {
    let generator = at(
        ExprKind::Generate {
            body: Box::new(int(1)),
            strict: false,
            sync: false,
            limit: None,
        },
        10,
        20,
    );
    let items = || vec![value("main", lambda(&["_"], generator.clone()))];
    let found = refusals("lua51", items());
    assert_eq!(found.len(), 1, "{found:#?}");
    message_at(
        &found,
        "a generator (`for` in a list or a sequence) is not available on the lua/love target yet",
        (10, 20),
    );
    let refused = emit("lua51", items()).expect_err("refused");
    let diagnostic = refused[0].clone().diagnostic();
    assert_eq!(diagnostic.code, "P012");
    assert_eq!(diagnostic.severity, Severity::Error);
    let span = diagnostic.span.expect("a span");
    assert_eq!((span.file, span.start, span.end), (0, 10, 20));
}

#[test]
fn non_pure_stages_and_performs_lower_directly() {
    let runtime = at(
        ExprKind::Lambda {
            params: vec![Param {
                stage: Stage::Runtime,
                ..super::param("x")
            }],
            body: Box::new(local("x")),
        },
        3,
        9,
    );
    let call = at(
        ExprKind::App {
            func: Box::new(local("f")),
            arg: Box::new(int(1)),
            stage: Stage::Sync,
            arg_first: false,
        },
        11,
        14,
    );
    let perform = at(
        ExprKind::Perform {
            effect: "Log".into(),
            op: "log".into(),
            stages: vec![Stage::Runtime],
        },
        20,
        30,
    );
    let code = emit(
        "lua51",
        vec![
            value("f", runtime),
            value("g", lambda(&["f"], call)),
            value("p", lambda(&["_"], perform)),
        ],
    )
    .expect("lowered")
    .code;
    assert!(code.contains("M.f = function(x)"), "{code}");
    assert!(code.contains("return f(1)"), "{code}");
    assert!(
        code.contains("K.rt_perform_fn(K.rt_service(\"Log\"), \"log\", 1)"),
        "{code}"
    );
}

#[test]
fn every_refusal_of_a_run_is_reported_in_order() {
    // an order of values of no type the kernel compares
    let order = |op, start, end| {
        at(
            ExprKind::Binary(op, Box::new(local("p")), Box::new(local("q"))),
            start,
            end,
        )
    };
    let tuple = ex(ExprKind::Tuple(vec![
        order(BinOp::Lt, 1, 5),
        order(BinOp::Le, 6, 9),
        order(BinOp::Gt, 10, 12),
    ]));
    let found = refusals("lua51", vec![value("main", lambda(&["p", "q"], tuple))]);
    let spans: Vec<(u32, u32)> = found.iter().map(|(_, s)| *s).collect();
    assert_eq!(spans, vec![(1, 5), (6, 9), (10, 12)], "{found:#?}");
    message_at(&found, "the operator `<`", (1, 5));
    message_at(&found, "the operator `<=`", (6, 9));
    message_at(&found, "the operator `>`", (10, 12));
    assert!(
        found
            .iter()
            .all(|(m, _)| m.contains("the Lua kernel does not compute it exactly yet"))
    );
}

#[test]
fn a_kernel_binding_is_refused_at_its_use() {
    let foreign = Item {
        kind: ItemKind::Foreign(Foreign {
            name: "now".into(),
            source_name: None,
            mode: ForeignMode::Sync,
            binding: Binding::Module {
                from: "flick:Clock".into(),
                name: "now".into(),
            },
            stages: vec![false],
            dicts: 0,
            arity: 0,
            adapter: Adapter::default(),
            catch: None,
            type_params: vec![],
            ty: None,
        }),
        span: sp(40, 50),
    };
    let use_ = at(
        ExprKind::Global {
            module: "App".into(),
            name: "now".into(),
            type_args: vec![],
        },
        30,
        33,
    );
    let found = refusals("lua51", vec![value("main", use_), foreign]);
    message_at(
        &found,
        "`App.now` is not available on the lua/love target yet: the Lua kernel does not \
         implement it",
        (30, 33),
    );
    message_at(&found, "the foreign function `App.now`", (40, 50));
}

#[test]
fn a_negative_zero_is_never_a_lua51_constant() {
    let zero = || vec![value("z", at(ExprKind::Lit(Lit::Float(-0.0)), 2, 6))];
    // Lua 5.1 keeps one constant for `0` and `-0`: the kernel's `-0` instead
    let printed = emit("lua51", zero()).expect("lowered on Lua 5.1");
    assert_eq!(printed.code, "M.z = K.negzero\n");
    let printed = emit("luajit", zero()).expect("lowered on LuaJIT");
    assert_eq!(printed.code, "M.z = -0\n");
    // as is what Lua 5.1 would fold into one, and only that
    let product = |r: f64| {
        let mul = BinOp::Arith(Arith::Mul, Num::Float);
        vec![value(
            "p",
            ex(ExprKind::Binary(
                mul,
                Box::new(float(0.0)),
                Box::new(float(r)),
            )),
        )]
    };
    assert_eq!(
        emit("lua51", product(-1.0)).expect("lowered").code,
        "M.p = K.negzero\n"
    );
    assert_eq!(
        emit("lua51", product(1.0)).expect("lowered").code,
        "M.p = 0 * 1\n"
    );
    assert_eq!(
        emit("luajit", product(-1.0)).expect("lowered").code,
        "M.p = -0\n"
    );
}

#[test]
fn wide_literals_and_float_patterns_are_the_kernels() {
    let wide = at(ExprKind::Lit(Lit::Int64(-16_777_217)), 1, 3);
    let pattern = at(
        ExprKind::Match(
            Box::new(local("x")),
            vec![
                arm(Pat::Lit(Lit::Float(1.5)), int(1)),
                arm(Pat::Wild, int(2)),
            ],
        ),
        5,
        9,
    );
    let code = emit(
        "lua51",
        vec![value("w", wide), value("p", lambda(&["x"], pattern))],
    )
    .expect("lowered")
    .code;
    // a `BigInt` value of limbs of 24 bits, and SameValueZero on a float
    assert!(code.contains("M.w = K.big(-1, 1, 1)"), "{code}");
    assert!(code.contains("K.equals(x, 1.5)"), "{code}");
    let pow = at(
        ExprKind::Binary(
            BinOp::Arith(Arith::Pow, Num::Float32),
            Box::new(float(1.0)),
            Box::new(local("y")),
        ),
        4,
        8,
    );
    let code = emit("lua51", vec![value("e", lambda(&["y"], pow))])
        .expect("lowered")
        .code;
    assert!(code.contains("return K.pow_f32(1, y)"), "{code}");
}

#[test]
fn a_derived_instance_without_methods_needs_the_runtime() {
    let info = InstanceInfo {
        module: "App".into(),
        name: "Eq Foo".into(),
        class: ("Prelude".into(), "Eq".into()),
        span: (0, 0),
        context: vec![],
        supers: vec![],
        derived: Some((vec![], None)),
        defaults: vec![],
        generic: None,
        enumerates: None,
    };
    let item = Item {
        kind: ItemKind::Instance {
            info: Box::new(info),
            methods: vec![],
        },
        span: sp(7, 19),
    };
    let found = refusals("lua51", vec![item]);
    message_at(&found, "the derived instance `Eq Foo`", (7, 19));
}

#[test]
fn malformed_ir_is_refused_not_emitted() {
    let missing = method(Dict::Given("Show a".into()), "show");
    let exit = ex(ExprKind::LoopExit {
        id: "l".into(),
        value: None,
    });
    let generator = at(
        ExprKind::Generate {
            body: Box::new(int(1)),
            strict: true,
            sync: false,
            limit: None,
        },
        3,
        4,
    );
    let found = refusals(
        "lua51",
        vec![
            value("m", app(missing, int(1))),
            value("x", exit),
            value("g", generator),
            value("q", global("App", "m")),
        ],
    );
    assert!(
        found
            .iter()
            .any(|(m, _)| m.contains("no dictionary `Show a`"))
    );
    assert!(found.iter().any(|(m, _)| m.contains("a loop exit outside")));
    message_at(&found, "a generator", (3, 4));
    assert!(found.iter().all(|(m, _)| !m.is_empty()));
    assert_eq!(found.len(), 3, "{found:#?}");
}
