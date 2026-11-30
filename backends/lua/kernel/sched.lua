-- Cooperative Lua fiber scheduler, host-callback trampoline (`step(dt)`),
-- cooperative channels, and R9 single-attempt shared lazy cells.
--
-- Never yields across forbidden C/host callback boundaries: validates
-- coroutine yieldability before every yield and advances fibers from host
-- frame/timer callbacks via an explicit FIFO ready queue.
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k

local type = type
local co_create, co_resume, co_running, co_yield =
  coroutine.create, coroutine.resume, coroutine.running, coroutine.yield
local t_remove = table.remove

local YIELD_TAG = {}
local SLEEP_TAG = {}
local PARK_TAG = {}

local sched = {}
K.sched = sched

local next_fid = 0
local ready = {}
local timers = {}
local now_time = 0
local current_fiber = nil

function sched.is_yield_tag(tag)
  return tag == YIELD_TAG or tag == SLEEP_TAG or tag == PARK_TAG
end

-- True only inside a Lua coroutine outside any `pcall` frame (portable 5.1).
function sched.can_yield()
  return co_running() ~= nil and K.rt_pcall_depth() == 0
end

local function enqueue(fiber)
  if fiber.status == "ready" then
    return
  end
  if fiber.status ~= "done" then
    fiber.status = "ready"
    ready[#ready + 1] = fiber
  end
end

local function wake_waiters(list)
  for i = 1, #list do
    enqueue(list[i])
  end
end

local function settle_fiber(fiber, exit)
  if fiber.status == "done" then
    return
  end
  fiber.status = "done"
  fiber.exit = exit
  wake_waiters(fiber.waiters)
  fiber.waiters = {}
end

-- Spawns a cooperative fiber tracked in the current lexical owner.
function sched.spawn(task_or_fn)
  local ctx, owner, ev = K.rt_state_get()
  next_fid = next_fid + 1
  local fiber = {
    id = next_fid,
    status = "ready",
    interrupted = false,
    ctx = ctx,
    owner = owner,
    ev = ev,
    pcall_depth = 0,
    waiters = {},
    exit = nil,
  }
  fiber.co = co_create(function()
    if type(task_or_fn) == "table" and task_or_fn._rt == "task" then
      return task_or_fn.run()
    end
    return task_or_fn(true)
  end)
  if owner ~= nil and type(owner) == "table" and owner.children ~= nil then
    owner.children[#owner.children + 1] = fiber
  end
  ready[#ready + 1] = fiber
  return fiber
end

function sched.interrupt(fiber, by_id)
  if fiber.status == "done" then
    return
  end
  fiber.interrupted = true
  settle_fiber(fiber, K.rt_exit_fail(K.Cause.flickInterrupt(by_id and K.some(by_id) or K.none)))
end

function sched.yield_now()
  if not sched.can_yield() then
    K.rt_die("cannot yield cooperatively across a non-yieldable host or pcall boundary")
  end
  co_yield(YIELD_TAG)
  return true
end

function sched.sleep(seconds)
  if not sched.can_yield() then
    K.rt_die("cannot sleep cooperatively across a non-yieldable host or pcall boundary")
  end
  co_yield(SLEEP_TAG, now_time + (seconds or 0))
  return true
end

function sched.await_fiber(fiber)
  if fiber.status == "done" then
    if fiber.exit.ok then
      return fiber.exit.value
    end
    K.rt_raise(fiber.exit.cause)
  end
  if not sched.can_yield() then
    K.rt_die("cannot await an unfinished fiber across a non-yieldable boundary")
  end
  fiber.waiters[#fiber.waiters + 1] = current_fiber
  co_yield(PARK_TAG)
  if fiber.exit.ok then
    return fiber.exit.value
  end
  K.rt_raise(fiber.exit.cause)
end

-- Drives one cooperative fiber step without yielding across host boundaries.
local function step_one(fiber)
  if fiber.status == "done" then
    return
  end
  fiber.status = "running"
  local saved_ctx, saved_owner, saved_ev, saved_pcall = K.rt_state_get()
  local saved_fiber = current_fiber
  current_fiber = fiber
  K.rt_state_set(fiber.ctx, fiber.owner, fiber.ev, fiber.pcall_depth)
  local ok, a, b = co_resume(fiber.co)
  fiber.ctx, fiber.owner, fiber.ev, fiber.pcall_depth = K.rt_state_get()
  K.rt_state_set(saved_ctx, saved_owner, saved_ev, saved_pcall)
  current_fiber = saved_fiber
  if not ok then
    settle_fiber(fiber, K.rt_exit_fail(K.rt_cause_of(a)))
  elseif a == YIELD_TAG then
    enqueue(fiber)
  elseif a == SLEEP_TAG then
    fiber.status = "sleeping"
    timers[#timers + 1] = { at = b, fiber = fiber }
  elseif a == PARK_TAG then
    fiber.status = "parked"
  else
    settle_fiber(fiber, K.rt_exit_ok(a))
  end
end

-- Host callback hook (e.g. LÖVE `love.update(dt)` / timer callback):
-- advances virtual clock by `dt`, wakes due timers, and runs up to `budget`
-- cooperative fiber steps without ever yielding into the host.
function sched.step(dt, budget)
  now_time = now_time + (dt or 0)
  local i = 1
  while i <= #timers do
    if timers[i].at <= now_time then
      local t = t_remove(timers, i)
      enqueue(t.fiber)
    else
      i = i + 1
    end
  end
  local limit = budget or 1024
  local steps = 0
  while steps < limit and #ready > 0 do
    local f = t_remove(ready, 1)
    step_one(f)
    steps = steps + 1
  end
  return #ready + #timers
end

-- Drains ready fibers to completion (deterministic FIFO order).
function sched.drain(max_steps)
  local limit = max_steps or 10000
  local steps = 0
  while steps < limit and #ready > 0 do
    local f = t_remove(ready, 1)
    step_one(f)
    steps = steps + 1
  end
  return #ready
end

-- Called during Owner C2-C3: interrupts and drains children before finalizers.
function sched.close_children(owner)
  local children = owner.children
  local by_id = current_fiber and current_fiber.id or nil
  for i = 1, #children do
    local child = children[i]
    if child.status ~= "done" then
      sched.interrupt(child, by_id)
    end
  end
end

-- Cooperative channel with waiter queues.
function sched.channel(cap)
  local ch = { buf = {}, cap = cap or 0, closed = false, receivers = {}, senders = {} }
  function ch:send(v)
    if self.closed then
      K.rt_die("send on closed channel")
    end
    if #self.receivers > 0 then
      local w = t_remove(self.receivers, 1)
      w.val = v
      enqueue(w.fiber)
      return true
    end
    if #self.buf < self.cap then
      self.buf[#self.buf + 1] = v
      return true
    end
    if not sched.can_yield() then
      K.rt_die("cannot block channel send across a non-yieldable boundary")
    end
    self.senders[#self.senders + 1] = { fiber = current_fiber, val = v }
    co_yield(PARK_TAG)
    return true
  end
  function ch:recv()
    if #self.buf > 0 then
      local v = t_remove(self.buf, 1)
      if #self.senders > 0 then
        local s = t_remove(self.senders, 1)
        self.buf[#self.buf + 1] = s.val
        enqueue(s.fiber)
      end
      return K.some(v)
    end
    if #self.senders > 0 then
      local s = t_remove(self.senders, 1)
      enqueue(s.fiber)
      return K.some(s.val)
    end
    if self.closed then
      return K.none
    end
    if not sched.can_yield() then
      K.rt_die("cannot block channel recv across a non-yieldable boundary")
    end
    local w = { fiber = current_fiber, val = nil, closed = false }
    self.receivers[#self.receivers + 1] = w
    co_yield(PARK_TAG)
    if w.closed then
      return K.none
    end
    return K.some(w.val)
  end
  function ch:close()
    self.closed = true
    while #self.receivers > 0 do
      local w = t_remove(self.receivers, 1)
      w.closed = true
      enqueue(w.fiber)
    end
    return true
  end
  return ch
end

-- R9 shared lazy cell: single computing attempt at a time, waiter sharing
-- across cooperative fibers, cycle detection on synchronous re-entry.
function K.rt_lazy(thunk)
  return { _rt = "lazy", state = "cold", thunk = thunk, waiters = {}, owner_fiber = nil }
end

function K.rt_lazy_done(val)
  return { _rt = "lazy", state = "ok", value = val, waiters = {}, owner_fiber = nil }
end

local function run_lazy_thunk(thunk)
  if type(thunk) == "table" and thunk._rt == "task" then
    return thunk.run()
  end
  return thunk(true)
end

function K.rt_force(cell)
  if cell.state == "ok" then
    return cell.value
  elseif cell.state == "err" then
    K.rt_raise(cell.cause)
  elseif cell.state == "computing" then
    if cell.owner_fiber == current_fiber or not sched.can_yield() then
      K.rt_die("cyclic or re-entrant force of a computing lazy cell")
    end
    cell.waiters[#cell.waiters + 1] = current_fiber
    co_yield(PARK_TAG)
    return K.rt_force(cell)
  end
  cell.state = "computing"
  cell.owner_fiber = current_fiber
  local ok, res, cause
  if sched.can_yield() then
    -- Run inside child coroutine without `pcall` around `co_yield` (Lua 5.1 safe).
    local child = sched.spawn(cell.thunk)
    if child.status ~= "done" then
      child.waiters[#child.waiters + 1] = current_fiber
      co_yield(PARK_TAG)
    end
    if child.exit.ok then
      ok, res = true, child.exit.value
    else
      ok, cause = false, child.exit.cause
    end
  else
    local pok, pres = pcall(run_lazy_thunk, cell.thunk)
    if pok then
      ok, res = true, pres
    else
      ok, cause = false, K.rt_cause_of(pres)
    end
  end
  cell.owner_fiber = nil
  local ws = cell.waiters
  cell.waiters = {}
  if ok then
    cell.state = "ok"
    cell.value = res
    cell.thunk = nil
    wake_waiters(ws)
    return res
  end
  cell.state = "err"
  cell.cause = cause
  cell.thunk = nil
  wake_waiters(ws)
  K.rt_raise(cell.cause)
end

-- `flick:rt` lazy & task combinators (`Prelude`).
K.awaitEff = K.rt_await
function K.bindEff(ma, f)
  return K.rt_task(function()
    return K.rt_await(f(K.rt_await(ma)))
  end)
end
K.lazyMake = K.rt_lazy
K.lazyMakeLocal = K.rt_lazy
K.lazyForce = K.rt_force
K.lazyDone = K.rt_lazy_done
