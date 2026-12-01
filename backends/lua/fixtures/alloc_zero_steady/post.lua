local _, ns = ...
local trace_epoch, recording = 0, false
local function on_trace(event)
  trace_epoch = trace_epoch + 1
  if event == "start" then
    recording = true
  elseif event == "stop" or event == "abort" or event == "flush" then
    recording = false
  end
end
if jit then jit.attach(on_trace, "trace") end

local function run_probe()
  ns.App.main(true)

  -- Steady-state allocation probe on Lua 5.1.5 / LuaJIT / LÖVE:
  -- In Release builds (identified by multi-return workers `lookup_step__mr` and
  -- `step_move__mr`), verify ZERO backend table/closure allocations per
  -- steady-state iteration across 10,000 iterations!
  local run = ns.App.bench_steady
  local run_loop = ns.App.bench_loop
  local run_hoist = ns.App.bench_hoist
  local is_release = ns.App.lookup_step__mr ~= nil

  -- Warm up traces thoroughly before measuring steady-state GC heap delta.
  local warm = run(100)
  for _ = 1, 5 do
    run_loop(500)
    run_hoist(500)
  end

  local function measure_kb(fn, n)
    for _ = 1, 5 do
      collectgarbage("collect")
      collectgarbage("collect")
      collectgarbage("stop")
      local epoch = trace_epoch
      local recording_before = recording
      local before_kb = collectgarbage("count")
      local res = fn(n)
      local after_kb = collectgarbage("count")
      local settled = epoch == trace_epoch and not recording_before and not recording
      collectgarbage("restart")
      -- JIT compiler allocations do not belong to the steady-state workload.
      -- Retry only when compiler events occurred, never because the delta is nonzero.
      if settled then return after_kb - before_kb, res end
    end
    error("JIT compilation did not settle within five allocation samples")
  end

  if is_release then
    -- A workload retaining one table per iteration must still fail the zero-allocation contract.
    local retained
    local control_kb = measure_kb(function(n)
      local values = {}
      for i = 1, n do values[i] = {i} end
      retained = values
      return n
    end, 100)
    assert(control_kb > 0 and #retained == 100, "allocating control was incorrectly accepted")

    assert(ns.App.step_move__mr ~= nil, "expected multi-return worker step_move__mr in release")
    -- 1. Nonescaping record + Option + tuple multi-return loop: literally 0 KB across 10,000 iters.
    local loop_kb, loop_res = measure_kb(run_loop, 10000)
    assert(loop_res == run_loop(10000), "deterministic loop result")
    assert(
      loop_kb == 0,
      string.format("expected 0 KB for 10000 steady-state loop iters, got %.6f KB", loop_kb)
    )
    -- 2. Hoisted pure closure loop: O(1) closure allocation (identical for 1 vs 10,000 iters => 0 B/iter).
    local hoist_1_kb, _ = measure_kb(run_hoist, 1)
    local hoist_10k_kb, hoist_res = measure_kb(run_hoist, 10000)
    assert(hoist_res == run_hoist(10000), "deterministic hoist result")
    local hoist_per_iter_kb = hoist_10k_kb - hoist_1_kb
    assert(
      hoist_per_iter_kb == 0 and hoist_10k_kb <= 0.25,
      string.format(
        "expected 0 KB/iter hoisted loop allocation (1 iter=%.6f KB, 10k iters=%.6f KB)",
        hoist_1_kb,
        hoist_10k_kb
      )
    )
    print("steady_alloc:zero:" .. tostring(warm))
  else
    print("steady_alloc:debug:" .. tostring(warm))
  end
end

local ok, err = pcall(run_probe)
collectgarbage("restart")
if jit then jit.attach(on_trace) end
if not ok then error(err, 0) end
