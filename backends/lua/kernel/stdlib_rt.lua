-- Standard-library runtime primitives built on `runtime.lua`:
-- `Ref`, `Layer`, `Effect` combinators, and `List` effect loops.
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k

local error, pairs, rawequal = error, pairs, rawequal
local protected_call = K.rt_protected_call

-- Ref (`flick:rt`): atomic single-threaded mutable cells.
function K.refMake(v)
  return { v = v }
end
function K.refGet(r)
  return r.v
end
function K.refSet(r, v)
  r.v = v
  return true
end
function K.refModify(r, f)
  local pair = f(r.v)
  r.v = pair[2]
  return pair[1]
end
function K.refSame(a, b)
  return rawequal(a, b)
end

-- Layer (`flick:rt` and `flick:Layer`): memoized by layer identity per `provide`.
local function build_layer(layer, memo)
  if not layer.fresh then
    local cached = memo[layer]
    if cached ~= nil then
      return cached
    end
  end
  local built = layer.build(memo)
  if not layer.fresh then
    memo[layer] = built
  end
  return built
end

local function merge_maps(a, b)
  local out = {}
  for k, v in pairs(a) do
    out[k] = v
  end
  for k, v in pairs(b) do
    out[k] = v
  end
  return out
end

function K.layerSucceed(tag, impl)
  return { _rt = "layer", build = function(_) return { [tag] = impl } end }
end
function K.layerMerge(a, b)
  return { _rt = "layer", build = function(m) return merge_maps(build_layer(a, m), build_layer(b, m)) end }
end
K.layerOverride = K.layerMerge

function K.layerRun(layer, body_fn)
  return K.scopeRun(function(_)
    local services = build_layer(layer, {})
    local installs = {}
    for tag, impl in pairs(services) do
      installs[#installs + 1] = { tag, impl, false }
    end
    return K.rt_handle_sync(installs, function()
      return body_fn(true)
    end, nil, nil)
  end)
end

K.Layer = {
  empty = { _rt = "layer", build = function(_) return {} end },
  sync = function(tag, make)
    return { _rt = "layer", build = function(_) return { [tag] = make(true) } end }
  end,
  effect = function(tag, task)
    return { _rt = "layer", build = function(_) return { [tag] = K.rt_await(task) } end }
  end,
  effectDiscard = function(task)
    return { _rt = "layer", build = function(_) K.rt_await(task); return {} end }
  end,
  suspend = function(make)
    return { _rt = "layer", build = function(m) return build_layer(make(true), m) end }
  end,
  provide = function(deps, target)
    return {
      _rt = "layer",
      build = function(m)
        local dep_svcs = build_layer(deps, m)
        local installs = {}
        for tag, impl in pairs(dep_svcs) do
          installs[#installs + 1] = { tag, impl, false }
        end
        return K.rt_handle_sync(installs, function()
          return build_layer(target, m)
        end, nil, nil)
      end,
    }
  end,
  fresh = function(layer)
    return { _rt = "layer", fresh = true, build = function(m) return layer.build(m) end }
  end,
  provideMerge = function(deps, target)
    return {
      _rt = "layer",
      build = function(m)
        local dep_svcs = build_layer(deps, m)
        local installs = {}
        for tag, impl in pairs(dep_svcs) do
          installs[#installs + 1] = { tag, impl, false }
        end
        local out = K.rt_handle_sync(installs, function()
          return build_layer(target, m)
        end, nil, nil)
        return merge_maps(dep_svcs, out)
      end,
    }
  end,
}

-- Effect (`flick:Effect`) & List effect helpers (`flick:rt`).
K.Effect = {
  void = K.rt_task(function() return true end),
  die = function(msg)
    K.rt_die(msg)
  end,
  flickFailCauseSync = function(thunk)
    K.rt_raise(thunk(true))
  end,
  flickExit = function(task)
    local ok, res = protected_call(K.rt_await, task)
    if ok then
      return K.rt_exit_ok(res)
    end
    return K.rt_clean_exit(K.rt_exit_fail(K.rt_cause_of(res)))
  end,
  ensuring = function(fin_task, body_task)
    local ok, res = protected_call(K.rt_await, body_task)
    local fok, ferr = protected_call(K.rt_await, fin_task)
    if not fok then
      if ok then
        error(ferr, 0)
      end
      K.rt_raise(K.rt_cause_elect(K.rt_cause_combine(K.rt_cause_of(res), K.rt_cause_of(ferr))))
    end
    if ok then
      return res
    end
    error(res, 0)
  end,
  orDie = function(task)
    local ok, res = protected_call(K.rt_await, task)
    if ok then
      return res
    end
    local c = K.rt_cause_of(res)
    if K.rt_unwinds(c) and not K.rt_has_real_die(c) then
      K.rt_raise(c)
    end
    K.rt_raise(K.rt_cause_dies(c))
  end,
  uninterruptible = function(task)
    return K.rt_await(task)
  end,
  flickCatchCause = function(handler, task)
    local ok, res = protected_call(K.rt_await, task)
    if ok then
      return res
    end
    local ex = K.rt_clean_exit(K.rt_exit_fail(K.rt_cause_of(res)))
    return handler(ex.cause)
  end,
  flickCatchDefect = function(handler, task)
    local ok, res = protected_call(K.rt_await, task)
    if ok then
      return res
    end
    local ex = K.rt_clean_exit(K.rt_exit_fail(K.rt_cause_of(res)))
    for i = 1, #ex.cause.reasons do
      if ex.cause.reasons[i]._tag == "Die" then
        return handler(K.rt_defect_text(ex.cause.reasons[i].defect))
      end
    end
    K.rt_raise(ex.cause)
  end,
  flickMatchCause = function(on_fail, on_ok, task)
    local ex = K.Effect.flickExit(task)
    if ex.ok then
      return on_ok(ex.value)
    end
    return on_fail(ex.cause)
  end,
  flickAddFinalizer = K.Scope.flickAddFinalizerExit,
}

function K.listEachEffect(f, xs)
  for i = 1, #xs do
    f(xs[i])
  end
  return true
end

function K.listFoldEffect(f, init, xs)
  local acc = init
  for i = 1, #xs do
    acc = f(acc)(xs[i])
  end
  return acc
end

function K.listMapEffect(f, xs)
  local out = {}
  for i = 1, #xs do
    out[i] = f(xs[i])
  end
  return out
end
