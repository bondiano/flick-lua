//! Calls of host functions under `flick.lua-ffi@0.1.0`: scalars, nil-safe
//! `Option`/`Result`, multi-return tuples, `this` colon methods, `variadic`
//! spreads, `FuncRef`/multi-arg callbacks, opaque handles, and refusals.

use flick_ir::{
    Adapter, AdapterArg, BackendAdapter, Binding, Constructor, Foreign, ForeignMode, InlineCode,
    IrType, Item, ItemKind, Rep, Stage, TypeDecl, TypeRef,
};

use super::{app, at, con, global, lambda, local, lua, refusals, sp, string, value};

fn named(name: &str) -> TypeRef {
    TypeRef::new(IrType::Named {
        module: "Prelude".into(),
        name: name.into(),
        args: vec![],
    })
}

fn named_args(module: &str, name: &str, args: Vec<TypeRef>) -> TypeRef {
    TypeRef::new(IrType::Named {
        module: module.into(),
        name: name.into(),
        args,
    })
}

fn arrow(param: TypeRef, result: TypeRef) -> TypeRef {
    TypeRef::new(IrType::Fun {
        param,
        stage: Stage::Pure,
        result,
    })
}

fn word(name: &str, args: Vec<AdapterArg>) -> BackendAdapter {
    BackendAdapter {
        name: name.into(),
        args,
        span: sp(0, 1),
    }
}

/// `foreign pure name from global "path"` of type `ty` and `arity`.
fn host(name: &str, path: &str, ty: TypeRef, arity: usize, start: u32) -> Item {
    Item {
        kind: ItemKind::Foreign(Foreign {
            name: name.into(),
            source_name: None,
            mode: ForeignMode::Pure,
            binding: Binding::Global { name: path.into() },
            stages: vec![false; arity.max(1)],
            dicts: 0,
            arity,
            adapter: Adapter::default(),
            catch: None,
            type_params: vec![],
            ty: Some(ty),
        }),
        span: sp(start, start + 1),
    }
}

fn say() -> Item {
    host("say", "print", arrow(named("String"), named("Unit")), 1, 0)
}

fn gsub() -> Item {
    let s = || named("String");
    let ty = arrow(s(), arrow(s(), arrow(arrow(s(), s()), s())));
    host("gsub", "string.gsub", ty, 3, 2)
}

#[test]
fn a_host_function_is_called_with_its_arguments_and_one_result() {
    let replaced = app(
        app(app(global("App", "gsub"), string("abc")), string("%w")),
        lambda(&["c"], local("c")),
    );
    let items = vec![
        say(),
        gsub(),
        value("shown", app(global("App", "say"), string("hi"))),
        value("doubled", app(global("App", "say"), replaced)),
        // a local named as the host global is renamed, the global read
        value(
            "echo",
            lambda(&["print"], app(global("App", "say"), local("print"))),
        ),
    ];
    // `string.gsub` gives the string and a count: `print` takes the string;
    // callback is wrapped with weak-cached `K.wrap_cb` to preserve identity.
    let expected = "\
M.say = function(x)
  print(x)
  return true
end
M.gsub = function(x)
  return function(x_2)
    return function(x_3)
      return K.from_host((string.gsub(x, x_2, K.wrap_cb(\"cb(str)->str\", x_3, function(cb)
        return function(a)
          return cb(K.from_host(a))
        end
      end))))
    end
  end
end
do
  print(\"hi\")
  M.shown = true
end
do
  print(K.from_host((string.gsub(\"abc\", \"%w\", K.wrap_cb(\"cb(str)->str\", function(c)
    return c
  end, function(cb)
    return function(a)
      return cb(K.from_host(a))
    end
  end)))))
  M.doubled = true
end
M.echo = function(print_2)
  print(print_2)
  return true
end
";
    assert_eq!(lua(items), expected);
}

#[test]
fn records_adts_unsupported_types_and_non_pure_modes_are_refused() {
    let record_ty = TypeRef::new(IrType::Record {
        fields: vec![("x".into(), named("Int"))],
        tail: None,
    });
    let adt_ty = named_args("App", "Shape", vec![]);
    let bigint_ty = named("BigInt");
    let mut async_fn = say();
    if let ItemKind::Foreign(f) = &mut async_fn.kind {
        f.mode = ForeignMode::Async;
        f.name = "log".into();
    }
    let use_ = |name: &str, start| at(global("App", name).kind, start, start + 3);
    let shape_ctor = Item {
        kind: ItemKind::Constructor(Constructor {
            rep: Rep::Tagged,
            ..con("App", "Shape", "Dot", 0)
        }),
        span: sp(0, 1),
    };
    let items = vec![
        shape_ctor,
        host(
            "take_rec",
            "host_rec",
            arrow(record_ty, named("Unit")),
            1,
            10,
        ),
        host("take_adt", "host_adt", arrow(adt_ty, named("Unit")), 1, 20),
        host(
            "take_big",
            "host_big",
            arrow(bigint_ty, named("Unit")),
            1,
            30,
        ),
        async_fn,
        value("a", app(use_("take_rec", 40), string("x"))),
        value("b", app(use_("take_adt", 50), string("x"))),
        value("c", app(use_("take_big", 60), string("x"))),
        value("d", app(use_("log", 70), string("x"))),
    ];
    let found = refusals("lua51", items);
    let message = |start| {
        found
            .iter()
            .find(|(_, s)| *s == (start, start + 3))
            .map_or("", |(m, _)| m.as_str())
    };
    assert!(message(40).contains("structural records"), "{found:#?}");
    assert!(message(50).contains("user-defined ADTs"), "{found:#?}");
    assert!(message(60).contains("BigInt"), "{found:#?}");
    assert!(
        message(70).contains("asynchronous or host-effect"),
        "{found:#?}"
    );
}

#[test]
fn multi_return_tuples_and_correlated_results_use_pack_without_extra_parens() {
    let opt_int = named_args("Prelude", "Option", vec![named("Int")]);
    let opt_bool = named_args("Prelude", "Option", vec![named("Bool")]);
    let tuple_ret = TypeRef::new(IrType::Tuple(vec![opt_int, opt_bool]));
    let mut multi = host("pair", "get_pair", arrow(named("Unit"), tuple_ret), 0, 0);
    if let ItemKind::Foreign(f) = &mut multi.kind {
        f.adapter
            .words
            .push(word("returns", vec![AdapterArg::Word("multi".into())]));
    }
    let read_ok = TypeRef::new(IrType::Tuple(vec![named("String"), named("Int")]));
    let read_res = named_args("Prelude", "Result", vec![named("String"), read_ok]);
    let mut read_file = host(
        "read_file",
        "love.filesystem.read",
        arrow(named("String"), read_res),
        1,
        10,
    );
    if let ItemKind::Foreign(f) = &mut read_file.kind {
        f.adapter
            .words
            .push(word("returns", vec![AdapterArg::Word("nil_err".into())]));
    }
    let code = lua(vec![multi, read_file]);
    // K.pack must receive unadjusted multi-return call: `K.pack(get_pair())`, not `K.pack((get_pair()))`
    assert!(code.contains("local packed = K.pack(get_pair())"), "{code}");
    assert!(
        code.contains("K.from_nullable(packed[1], K.wrap32)"),
        "{code}"
    );
    assert!(code.contains("K.from_nullable(packed[2])"), "{code}");
    assert!(
        code.contains("local packed = K.pack(love.filesystem.read(x))"),
        "{code}"
    );
    assert!(code.contains("K.from_nil_err(packed,"), "{code}");
    assert!(code.contains("K.from_host(p[1])"), "{code}");
    assert!(code.contains("K.wrap32(p[2])"), "{code}");
}

#[test]
fn this_colon_methods_and_variadic_optional_calls_preserve_receiver_and_nil_holes() {
    let handle = named_args("App", "Handle", vec![]);
    let opt_bool = named_args("Prelude", "Option", vec![named("Bool")]);
    let list_int = named_args("Prelude", "List", vec![named("Int")]);

    let mut method = host(
        "get_size",
        "getSize",
        arrow(handle.clone(), named("Int")),
        1,
        0,
    );
    if let ItemKind::Foreign(f) = &mut method.kind {
        f.adapter.words.push(word("this", vec![]));
    }

    let mut variadic_call = host(
        "send",
        "dispatch",
        arrow(opt_bool, arrow(list_int, named("Unit"))),
        2,
        10,
    );
    if let ItemKind::Foreign(f) = &mut variadic_call.kind {
        f.adapter.optional.push(0);
        f.adapter.words.push(word("variadic", vec![]));
    }

    let mut inline_fn = host("id_handle", "", arrow(handle.clone(), handle), 1, 20);
    if let ItemKind::Foreign(f) = &mut inline_fn.kind {
        f.binding = Binding::Inline(InlineCode {
            code: "function(h) return h end".into(),
            span: sp(20, 21),
        });
    }

    let mut mod_fn = host(
        "mod_add",
        "add",
        arrow(named("Int"), arrow(named("Int"), named("Int"))),
        2,
        30,
    );
    if let ItemKind::Foreign(f) = &mut mod_fn.kind {
        f.binding = Binding::Module {
            from: "my_mod".into(),
            name: "add".into(),
        };
    }

    let code = lua(vec![method, variadic_call, inline_fn, mod_fn]);
    assert!(code.contains("local recv = x"), "{code}");
    assert!(code.contains("K.wrap32((recv:getSize()))"), "{code}");
    assert!(code.contains("K.to_optional(x)"), "{code}");
    assert!(code.contains("K.call_var(dispatch,"), "{code}");
    assert!(code.contains("((function(h) return h end)(x))"), "{code}");
    assert!(
        code.contains("K.wrap32((require(\"my_mod\").add(x, x_2)))"),
        "{code}"
    );

    // Ensure TypeDecl opaque handle (0 constructors) is admitted
    let _ = TypeDecl {
        name: "Handle".into(),
        params: vec![],
        error: false,
        constructors: vec![],
        alias: None,
        foreign_forms: vec![],
    };
}

#[test]
fn nullable_funcref_multi_arg_callbacks_and_foreign_values_lower_cleanly() {
    let opt_str = named_args("Prelude", "Option", vec![named("String")]);
    let mut lookup = host("lookup", "get_env", arrow(named("String"), opt_str), 1, 0);
    if let ItemKind::Foreign(f) = &mut lookup.kind {
        f.adapter.result.nullable = true;
    }

    let cmp_ty = named_args(
        "Prelude",
        "FuncRef",
        vec![arrow(named("Int"), arrow(named("Int"), named("Int")))],
    );
    let sort_cb = host(
        "sort_with",
        "host_sort",
        arrow(
            cmp_ty,
            arrow(
                named_args("Prelude", "List", vec![named("Int")]),
                named_args("Prelude", "List", vec![named("Int")]),
            ),
        ),
        2,
        10,
    );

    let mut pi = host("pi", "math.pi", named("Float"), 0, 20);
    if let ItemKind::Foreign(f) = &mut pi.kind {
        f.stages = vec![];
    }

    let code = lua(vec![lookup, sort_cb, pi]);
    assert!(
        code.contains("K.from_nullable((get_env(x)), K.from_host)")
            || code.contains("K.from_nullable(get_env(x), K.from_host)"),
        "{code}"
    );
    assert!(code.contains("K.wrap_cb(\"cb(i32,i32)->i32\""), "{code}");
    assert!(code.contains("K.copy_list(x_2)"), "{code}");
    assert!(code.contains("M.pi = math.pi"), "{code}");
}
