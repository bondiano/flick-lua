local _, ns = ...
local K = ns.k
ns.App.main(true)

-- 7. Cooperative scheduler trampoline (`step(dt)`), channels, sleep, owner close,
--    R9 cooperative lazy sharing, and non-yieldable boundary diagnosis.
local log = {}
local function push(s)
  log[#log + 1] = s
end

local ch = K.sched.channel(1)
K.sched.spawn(function()
  ch:send("m1")
  K.sched.yield_now()
  ch:send("m2")
  ch:close()
end)

K.sched.spawn(function()
  while true do
    local opt = ch:recv()
    if K.is_none(opt) then
      push("eof")
      break
    end
    push("got:" .. opt[1])
  end
end)

K.sched.spawn(function()
  K.sched.sleep(0.5)
  push("woke")
end)

-- Drive from host frame loop without ever yielding into host!
local frames = 0
while K.sched.step(0.25, 64) > 0 and frames < 20 do
  frames = frames + 1
end

-- R9 cooperative lazy sharing across two fibers (computed once!).
local shared_runs = 0
local shared_cell = K.rt_lazy(function()
  shared_runs = shared_runs + 1
  K.sched.yield_now()
  return 99
end)
local f1 = K.sched.spawn(function()
  return K.rt_force(shared_cell)
end)
local f2 = K.sched.spawn(function()
  return K.rt_force(shared_cell)
end)
K.sched.drain(64)
assert(shared_runs == 1, "expected 1 lazy evaluation, got " .. tostring(shared_runs))
assert(f1.exit.ok and f1.exit.value == 99 and f2.exit.ok and f2.exit.value == 99)

-- Owner C2-C3: closing an owner interrupts child fibers BEFORE LIFO finalizers.
local close_log = {}
local child_ref = nil
K.scopeRun(function()
  K.Scope.flickAddClose(function()
    close_log[#close_log + 1] = "fin:child_done=" .. tostring(child_ref.status == "done")
  end)
  child_ref = K.sched.spawn(function()
    K.sched.sleep(10)
  end)
end)
assert(child_ref.interrupted == true, "child fiber must be interrupted before finalizer")

-- Non-yieldable boundary diagnosis (outside coroutine).
local ny_ok, ny_err = pcall(K.sched.yield_now)
assert(not ny_ok, "yield_now outside coroutine must fail cleanly")
local ny_cause = K.rt_cause_of(ny_err)
assert(K.Cause.flickHasDies(ny_cause), "non-yieldable yield must be a defect")

print("sched:" .. table.concat(log, ",") .. "|r9=" .. tostring(shared_runs) .. "|owner=" .. close_log[1] .. "|ny_die=true")
