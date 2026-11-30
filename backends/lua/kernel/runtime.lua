-- Flick Lua control-kernel runtime: dynamic service/effect context with
-- zero-allocation pooled frames for proved-synchronous handlers, one-shot
-- delimited `control` continuations, cold tasks, LIFO lexical scopes, Ref,
-- Layer memoization, and Effect error/finalizer combinators.
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k

local pcall, error, type, tostring, rawequal = pcall, error, type, tostring, rawequal
local unpack = unpack
local co_create, co_resume, co_yield = coroutine.create, coroutine.resume, coroutine.yield

-- Sentinel returned by error-arm dispatch when no arm matches.
local UNMATCHED = {}
K.rt_unmatched = UNMATCHED

local CTRL_TAG = {}
local DISCONTINUE_TAG = {}

-- Dynamic execution state (saved/restored across cooperative fiber switches).
local cur_ctx = nil
local cur_owner = nil
local cur_owner_ev = nil
local pcall_depth = 0

function K.rt_state_get()
  return cur_ctx, cur_owner, cur_owner_ev, pcall_depth
end

function K.rt_state_set(ctx, owner, ev, pd)
  cur_ctx, cur_owner, cur_owner_ev = ctx, owner, ev
  if pd ~= nil then
    pcall_depth = pd
  end
end

function K.rt_pcall_depth()
  return pcall_depth
end

-- Executes `fn(a)` capturing errors without breaking coroutine yieldability on
-- PUC-Rio Lua 5.1: uses direct `pcall` (zero coroutine allocation) when outside
-- a yieldable coroutine, and transparent yield-forwarding when inside one.
local function protected_call(fn, a)
  if K.sched == nil or not K.sched.can_yield() then
    pcall_depth = pcall_depth + 1
    local ok, res = pcall(fn, a)
    pcall_depth = pcall_depth - 1
    return ok, res
  end
  local sub = co_create(function()
    return fn(a)
  end)
  local sub_pcall = 0
  local arg = nil
  while true do
    local prev_pcall = pcall_depth
    pcall_depth = sub_pcall
    local ok, r1, r2, r3, r4, r5, r6 = co_resume(sub, arg)
    sub_pcall = pcall_depth
    pcall_depth = prev_pcall
    if not ok then
      return false, r1
    end
    if r1 == CTRL_TAG or K.sched.is_yield_tag(r1) then
      arg = co_yield(r1, r2, r3, r4, r5, r6)
    else
      return true, r1
    end
  end
end
K.rt_protected_call = protected_call

-- Maps a caught Lua host error into a typed Flick failure via `err_map`.
function K.rt_fail_host(res, err_map)
  K.rt_fail(err_map(K.from_host(K.rt_defect_text(res))))
end

-- Runs a `foreign` sync host call with a `catch` mapper: Lua errors become
-- typed Flick failures via `err_map(from_host(message))`.
function K.rt_pcall_catch(fn, err_map)
  pcall_depth = pcall_depth + 1
  local ok, res = pcall(fn)
  pcall_depth = pcall_depth - 1
  if ok then
    return res
  end
  K.rt_fail_host(res, err_map)
end

-- Frame pool for proved-synchronous dynamic context frames (zero steady-state
-- table allocations per handler/provide invocation).
local ctx_pool = {}
local ctx_pool_n = 0

local function ctx_push(tag, impl, partial, saved_ctx, token)
  local frame
  if ctx_pool_n > 0 then
    frame = ctx_pool[ctx_pool_n]
    ctx_pool[ctx_pool_n] = nil
    ctx_pool_n = ctx_pool_n - 1
  else
    frame = {}
  end
  frame.tag = tag
  frame.impl = impl
  frame.partial = partial
  frame.saved = saved_ctx
  frame.token = token
  frame.next = cur_ctx
  cur_ctx = frame
  return frame
end

local function ctx_pop(count, release)
  for _ = 1, count do
    local frame = cur_ctx
    cur_ctx = frame.next
    if release then
      frame.tag = nil
      frame.impl = nil
      frame.partial = nil
      frame.saved = nil
      frame.token = nil
      frame.next = nil
      ctx_pool_n = ctx_pool_n + 1
      ctx_pool[ctx_pool_n] = frame
    end
  end
end

-- Interned service tags (identity-compared per `Module.Service`).
local service_tags = {}
function K.rt_service(key)
  local tag = service_tags[key]
  if tag == nil then
    tag = { key = key }
    service_tags[key] = tag
  end
  return tag
end

-- Applies `dicts` (if any) then curried `args` to `f`.
local function apply_curried(f, dicts, args)
  if dicts ~= nil and #dicts > 0 then
    f = f(unpack(dicts, 1, #dicts))
  end
  for i = 1, #args do
    f = f(args[i])
  end
  return f
end

-- Looks up the nearest handler frame supplying `op` of `tag` in `cur_ctx`.
local function lookup_frame(tag, op)
  local c = cur_ctx
  while c ~= nil do
    if c.tag == tag then
      if not c.partial or c.impl[op] ~= nil then
        return c
      end
    end
    c = c.next
  end
  return nil
end

-- Performs `tag.op(dicts...)(args...)` in the live dynamic context.
function K.rt_perform(tag, op, dicts, args)
  local frame = lookup_frame(tag, op)
  if frame == nil then
    K.rt_die("no handler of `" .. tostring(tag.key) .. "` is in effect")
  end
  local entry = frame.impl[op]
  if not frame.partial then
    -- Plain service implementation record (`provide S impl`): direct call.
    return apply_curried(entry, dicts, args)
  end
  local kind = entry.class
  if kind == "tail" then
    local prev = cur_ctx
    cur_ctx = frame.saved
    local ok, res = protected_call(function()
      return apply_curried(entry.fn, dicts, args)
    end)
    cur_ctx = prev
    if ok then
      return res
    end
    -- A typed failure inside a `tail` arm belongs to the handler's caller, not body.
    local c = K.rt_cause_of(res)
    if K.Cause.flickHasFails(c) and not K.rt_has_real_die(c) and not K.rt_unwinds(c) then
      K.rt_raise_signal(K.rt_signal(frame.token, nil, c, false))
    end
    error(res, 0)
  elseif kind == "abort" then
    local arm_fn = entry.fn
    local saved = frame.saved
    K.rt_raise_signal(K.rt_signal(frame.token, function()
      local prev = cur_ctx
      cur_ctx = saved
      local ok, res = protected_call(function()
        return apply_curried(arm_fn, dicts, args)
      end)
      cur_ctx = prev
      if ok then
        return res
      end
      error(res, 0)
    end, nil, false))
  else
    -- `control` arm: must run inside a yieldable coroutine frame.
    if K.sched == nil or not K.sched.can_yield() then
      K.rt_die("cannot suspend `control` operation `" .. tostring(tag.key) .. "." .. op .. "` across a non-yieldable boundary")
    end
    local resumed = co_yield(CTRL_TAG, frame.token, entry.fn, dicts, args, frame.saved)
    if type(resumed) == "table" and resumed._rt == DISCONTINUE_TAG then
      K.rt_raise_signal(K.rt_signal(frame.token, nil, nil, true))
    end
    return resumed
  end
end

-- First-class curried operation value for unapplied `E.op`.
function K.rt_perform_fn(tag, op, arity, dicts)
  local function step(acc, n)
    if n == arity then
      return K.rt_perform(tag, op, dicts, acc)
    end
    return function(x)
      local next_acc = {}
      for i = 1, n do
        next_acc[i] = acc[i]
      end
      next_acc[n + 1] = x
      return step(next_acc, n + 1)
    end
  end
  return step({}, 0)
end

-- Handles completion or failure of a handler body (shared by sync and control).
local function finish_handler(ok, res, token, ret_fn, err_fn)
  if ok then
    if ret_fn ~= nil then
      return ret_fn(res)
    end
    return res
  end
  local cause = K.rt_cause_of(res)
  local sig = K.rt_signal_of(cause, token)
  if sig ~= nil then
    if K.rt_has_real_die(cause) then
      K.rt_raise(K.rt_strip_signals(cause))
    end
    if sig.arm ~= nil then
      return sig.arm()
    end
    if sig.cause ~= nil then
      K.rt_raise(sig.cause)
    end
    return nil
  end
  if err_fn ~= nil then
    local has_err, head_err = K.rt_primary_fail(cause)
    if has_err then
      local handled = err_fn(head_err)
      if handled ~= UNMATCHED then
        return handled
      end
    else
      cause = K.rt_cause_elect(cause)
    end
  end
  K.rt_raise(cause)
end

-- Proved-synchronous handler (ZERO coroutine, ZERO fiber, pooled ctx frames
-- when outside a yieldable coroutine; transparently yield-forwarding if nested
-- inside an outer `control` handler or cooperative fiber).
-- `installs`: list of `{ tag, impl, partial }` (may be empty for plain `try`).
function K.rt_handle_sync(installs, body_fn, ret_fn, err_fn)
  local n = installs ~= nil and #installs or 0
  local saved = cur_ctx
  local token = (n > 0 or err_fn ~= nil) and {} or nil
  local yieldable = K.sched ~= nil and K.sched.can_yield()
  for i = 1, n do
    local entry = installs[i]
    ctx_push(entry[1], entry[2], entry[3], saved, token)
  end
  local ok, res = protected_call(body_fn)
  ctx_pop(n, not yieldable)
  return finish_handler(ok, res, token, ret_fn, err_fn)
end

-- One-shot delimited `control` handler using a Lua coroutine.
function K.rt_handle_control(installs, body_fn, ret_fn, err_fn)
  local n = installs ~= nil and #installs or 0
  local outer_ctx = cur_ctx
  local token = {}
  -- Control frames may be captured across suspension, so do not return to pool.
  for i = 1, n do
    local entry = installs[i]
    ctx_push(entry[1], entry[2], entry[3], outer_ctx, token)
  end
  local body_ctx = cur_ctx
  cur_ctx = outer_ctx

  local co = co_create(function()
    return body_fn()
  end)
  local body_pcall = 0

  local function drive(arg)
    local prev_ctx = cur_ctx
    local prev_pcall = pcall_depth
    cur_ctx = body_ctx
    pcall_depth = body_pcall
    local ok, a, b, c, d, e, f = co_resume(co, arg)
    body_ctx = cur_ctx
    body_pcall = pcall_depth
    cur_ctx = prev_ctx
    pcall_depth = prev_pcall
    if not ok then
      return finish_handler(false, a, token, ret_fn, err_fn)
    end
    if a == CTRL_TAG then
      if b == token then
        -- Matched this control handler: build one-shot `resume` and run arm.
        local used = false
        local function resume(val)
          if used then
            K.rt_die("`resume` in a `control` handler may be called at most once")
          end
          used = true
          return drive(val)
        end
        local arm_args = {}
        for i = 1, #e do
          arm_args[i] = e[i]
        end
        arm_args[#arm_args + 1] = resume
        local saved = f
        local call_prev = cur_ctx
        cur_ctx = saved
        local aok, ares = protected_call(function()
          return apply_curried(c, d, arm_args)
        end)
        cur_ctx = call_prev
        if not used then
          -- Arm returned (or failed) without calling `resume`: discontinue `co`
          -- so any open inner scopes run their LIFO finalizers cleanly.
          local dprev = cur_ctx
          local dpcall = pcall_depth
          cur_ctx = body_ctx
          pcall_depth = body_pcall
          co_resume(co, { _rt = DISCONTINUE_TAG })
          body_pcall = pcall_depth
          cur_ctx = dprev
          pcall_depth = dpcall
        end
        if not aok then
          error(ares, 0)
        end
        return ares
      end
      -- Forward outer control yield transparently.
      local res = co_yield(a, b, c, d, e, f)
      return drive(res)
    end
    if K.sched ~= nil and K.sched.is_yield_tag(a) then
      local res = co_yield(a, b, c, d, e, f)
      return drive(res)
    end
    return finish_handler(true, a, token, ret_fn, err_fn)
  end

  return drive(nil)
end

-- Cold task constructor and execution (`Ir::Task`, `Ir::Await`).
-- Never memoizes; every `rt_await` executes fresh in the live context/owner.
function K.rt_task(fn)
  return { _rt = "task", run = fn }
end

function K.rt_await(t)
  if type(t) == "table" and t._rt == "task" then
    return t.run()
  end
  return t()
end

-- Lexical owner evidence (`Ir::Within`, `Ir::ReadOwnerEvidence`, `Ir::WithOwnerEvidence`).
function K.rt_within(owner, fn)
  local prev = cur_owner
  cur_owner = owner
  local ok, res = protected_call(fn)
  cur_owner = prev
  if ok then
    return res
  end
  error(res, 0)
end

function K.rt_read_owner_ev()
  if cur_owner_ev == nil then
    return true
  end
  return cur_owner_ev
end

function K.rt_with_owner_ev(ev, fn)
  local prev = cur_owner_ev
  cur_owner_ev = ev == true and nil or ev
  local ok, res = protected_call(fn)
  cur_owner_ev = prev
  if ok then
    return res
  end
  error(res, 0)
end

-- Lexical owners and LIFO finalizers (`docs/formal/runtime.md §3.3`).
local function new_owner()
  return { open = true, children = {}, closing = {}, finalizers = {}, finalizing = false }
end
K.rt_new_owner = new_owner

local function add_finalizer_raw(owner, fn)
  if owner == nil then
    return
  end
  if owner.finalizing then
    -- C5 already started: run immediately under current context.
    fn(owner.exit or K.rt_exit_ok(true))
    return
  end
  owner.finalizers[#owner.finalizers + 1] = { ctx = cur_ctx, run = fn, ran = false }
end

local function close_owner(owner, exit)
  owner.open = false
  owner.exit = exit
  local fin_cause = K.Cause.flickEmpty
  -- C1: closing hooks in insertion order.
  for i = 1, #owner.closing do
    local hook = owner.closing[i]
    pcall_depth = pcall_depth + 1
    local hok, herr = pcall(hook)
    pcall_depth = pcall_depth - 1
    if not hok then
      fin_cause = K.rt_cause_combine(fin_cause, K.rt_cause_of(herr))
    end
  end
  -- C2-C3: cooperative children end before finalizers.
  if K.sched ~= nil and #owner.children > 0 then
    K.sched.close_children(owner)
  end
  -- C5: LIFO finalizers, each exactly once, under captured context.
  owner.finalizing = true
  for i = #owner.finalizers, 1, -1 do
    local f = owner.finalizers[i]
    if not f.ran then
      f.ran = true
      local prev = cur_ctx
      cur_ctx = f.ctx
      pcall_depth = pcall_depth + 1
      local fok, ferr = pcall(f.run, exit)
      pcall_depth = pcall_depth - 1
      cur_ctx = prev
      if not fok then
        fin_cause = K.rt_cause_concat(fin_cause, K.rt_cause_of(ferr))
      end
    end
  end
  -- C6: join causes cleanly.
  if #fin_cause.reasons > 0 then
    if exit.ok then
      K.rt_raise(fin_cause)
    end
    K.rt_raise(K.rt_cause_elect(K.rt_cause_combine(exit.cause, fin_cause)))
  end
end

function K.scopeRun(body_fn)
  local owner = new_owner()
  local prev_owner, prev_ev = cur_owner, cur_owner_ev
  cur_owner, cur_owner_ev = owner, owner
  local ok, res = protected_call(body_fn, owner)
  cur_owner, cur_owner_ev = prev_owner, prev_ev
  local exit = ok and K.rt_exit_ok(res) or K.rt_exit_fail(K.rt_cause_of(res))
  close_owner(owner, exit)
  if ok then
    return res
  end
  error(res, 0)
end

function K.scopeCurrent(_)
  return cur_owner or true
end

K.Scope = {
  flickAddFinalizer = function(fin_task)
    add_finalizer_raw(cur_owner, function(_)
      K.rt_await(fin_task)
    end)
    return true
  end,
  flickAddFinalizerExit = function(fn)
    add_finalizer_raw(cur_owner, function(ex)
      fn(ex.ok and K.none or K.some(ex.cause))
    end)
    return true
  end,
  flickAddClose = function(fn)
    add_finalizer_raw(cur_owner, function(ex)
      fn(ex)
    end)
    return true
  end,
}

function K.acquireRelease(acq_task, rel_fn)
  local val = K.rt_await(acq_task)
  add_finalizer_raw(cur_owner, function(_)
    rel_fn(val)
  end)
  return val
end

function K.bracket(acq_task, use_fn, rel_fn)
  local val = K.rt_await(acq_task)
  local ok, res = protected_call(use_fn, val)
  local rok, rerr = protected_call(rel_fn, val)
  if not rok then
    if ok then
      error(rerr, 0)
    end
    K.rt_raise(K.rt_cause_elect(K.rt_cause_combine(K.rt_cause_of(res), K.rt_cause_of(rerr))))
  end
  if ok then
    return res
  end
  error(res, 0)
end
