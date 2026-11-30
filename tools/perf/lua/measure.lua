-- Portable Lua 5.1 / LuaJIT / LÖVE benchmark measurement driver (#840).
-- Runs four strictly separated passes for one implementation:
--   1. Warmup + equal-work checksum & trace digest capture.
--   2. Uninstrumented latency pass under NORMAL GC (separate sim vs render/UI).
--   3. Memory audit pass: GC-stopped allocated bytes (true allocation traffic,
--      NOT heap delta!), post-full-GC retained heap delta, coroutine count, and
--      LÖVE love.graphics.getStats(reused_table) zero-churn verification.
--   4. Separate profiler-overhead pass using debug.sethook (when available) and
--      capability-guarded C_AddOnProfiler.MeasureCall (strictly WoW profiles).

local function now_sec()
  if type(love) == "table" and love.timer and love.timer.getTime then
    return love.timer.getTime()
  end
  return os.clock()
end

local function json_escape(s)
  return tostring(s):gsub('\\', '\\\\'):gsub('"', '\\"'):gsub('\n', '\\n'):gsub('\r', '\\r')
end

local function json_array_nums(arr)
  local parts = {}
  for i = 1, #arr do
    parts[i] = string.format("%.6f", arr[i])
  end
  return "[" .. table.concat(parts, ",") .. "]"
end

local function load_impl(mode, target_path, base_dir)
  local t0 = now_sec()
  if mode == "handwritten" then
    local mod = assert(loadfile(target_path))()
    return mod, (now_sec() - t0) * 1000.0
  end
  local ns = {}
  local prefix = (base_dir and base_dir ~= "" and base_dir ~= ".") and (base_dir .. "/") or ""
  for path in io.lines(target_path) do
    if path ~= "" then
      assert(loadfile(prefix .. path))(nil, ns)
    end
  end
  local elapsed_ms = (now_sec() - t0) * 1000.0
  return ns, elapsed_ms
end

local function build_driver(workload, mode, handle)
  if mode == "handwritten" then
    return handle
  end
  local ex = handle.exports or {}
  local app = handle.App or {}
  if workload == "zero_alloc_numeric" then
    return {
      run_sim = function(n, seed) return ex.bench_numeric(n * 65536 + (seed % 65536)) end,
      run_render = nil,
      checksum_and_trace = function(n, seed)
        local c = ex.bench_numeric(n * 65536 + (seed % 65536))
        return c, "numeric:" .. tostring(n) .. ":" .. tostring(c)
      end,
    }
  elseif workload == "sync_handler_loop" then
    return {
      run_sim = function(n, seed) return app.bench_sync(n)(seed) end,
      run_render = nil,
      checksum_and_trace = function(n, seed)
        local c = app.bench_sync(n)(seed)
        return c, "sync:" .. tostring(n) .. ":" .. tostring(c)
      end,
    }
  elseif workload == "wow_event_burst" then
    return {
      run_sim = function(n, seed) return ex.bench_wow_sim(n, seed) end,
      run_render = function(n, seed) return ex.bench_wow_ui(n, seed) end,
      checksum_and_trace = function(n, seed)
        local sim_c = ex.bench_wow_sim(n, seed)
        local ui_c = ex.bench_wow_ui(n, seed)
        return sim_c + ui_c, "wow:sim=" .. tostring(sim_c) .. ":ui=" .. tostring(ui_c)
      end,
    }
  elseif workload == "love_scene_render" then
    return {
      run_sim = function(n, seed) return ex.bench_love_sim(n, seed) end,
      run_render = function(n, seed) return ex.bench_love_render(n, seed) end,
      checksum_and_trace = function(n, seed)
        local sim_c = ex.bench_love_sim(n, seed)
        local ren_c = ex.bench_love_render(n, seed)
        return sim_c + ren_c, "love:sim=" .. tostring(sim_c) .. ":ren=" .. tostring(ren_c)
      end,
    }
  end
  error("unknown workload: " .. tostring(workload))
end

local function measure_one(cfg)
  local handle, warm_load_ms = load_impl(cfg.mode, cfg.entry, cfg.base_dir)
  local drv = build_driver(cfg.workload, cfg.mode, handle)

  -- Reload once to measure warm chunk startup separately from cold process boot.
  local _, reload_ms = load_impl(cfg.mode, cfg.entry, cfg.base_dir)

  -- Pass 1: Warmup + equal-work checksum & trace digest.
  for _ = 1, cfg.warmup do
    drv.run_sim(cfg.work_n, cfg.seed)
    if drv.run_render then drv.run_render(cfg.work_n, cfg.seed) end
  end
  local checksum, trace_digest = drv.checksum_and_trace(cfg.work_n, cfg.seed)

  -- Pass 2: Uninstrumented latency under NORMAL GC (sim and render/UI separated).
  collectgarbage("restart")
  local gc_before_kb = collectgarbage("count")
  local sim_samples = {}
  local render_samples = {}
  for i = 1, cfg.reps do
    local t0 = now_sec()
    local _ = drv.run_sim(cfg.work_n, cfg.seed)
    local t1 = now_sec()
    sim_samples[i] = (t1 - t0) * 1000.0
    if drv.run_render then
      local r0 = now_sec()
      local _ = drv.run_render(cfg.work_n, cfg.seed)
      local r1 = now_sec()
      render_samples[i] = (r1 - r0) * 1000.0
    end
  end
  local gc_after_normal_kb = collectgarbage("count")
  local gc_clean_t0 = now_sec()
  collectgarbage("collect")
  local gc_pause_ms = (now_sec() - gc_clean_t0) * 1000.0

  -- Pass 3: Strictly separated allocation traffic (GC stopped) vs retained heap (post-GC).
  local orig_co_create = coroutine.create
  local co_created = 0
  coroutine.create = function(...)
    co_created = co_created + 1
    return orig_co_create(...)
  end

  collectgarbage("collect")
  collectgarbage("collect")
  local retained_before_kb = collectgarbage("count")
  collectgarbage("stop")
  local alloc_before_kb = collectgarbage("count")
  local _ = drv.run_sim(cfg.work_n, cfg.seed)
  if drv.run_render then drv.run_render(cfg.work_n, cfg.seed) end
  local alloc_after_kb = collectgarbage("count")
  collectgarbage("restart")
  collectgarbage("collect")
  collectgarbage("collect")
  local retained_after_kb = collectgarbage("count")
  coroutine.create = orig_co_create

  local allocated_bytes = math.max(0, math.floor((alloc_after_kb - alloc_before_kb) * 1024 + 0.5))
  local retained_heap_delta_bytes = math.floor((retained_after_kb - retained_before_kb) * 1024 + 0.5)

  -- Optional real LÖVE graphics stats before present using ONE reused table (zero churn).
  local love_stats_json = "null"
  if type(love) == "table" and love.graphics and love.graphics.getStats then
    local reused = {}
    love.graphics.getStats(reused)
    collectgarbage("collect")
    collectgarbage("stop")
    local s0 = collectgarbage("count")
    love.graphics.getStats(reused)
    local s1 = collectgarbage("count")
    collectgarbage("restart")
    local stats_alloc = math.max(0, math.floor((s1 - s0) * 1024 + 0.5))
    local active = love.graphics.isActive and love.graphics.isActive() or false
    love_stats_json = string.format(
      '{"graphics_active":%s,"reused_table_alloc_bytes":%d,"drawcalls":%d,"drawcallsbatched":%d,"shaderswitches":%d,"canvasswitches":%d,"texturememory":%d,"gpu_duration_ms":null,"timing_scope":"cpu_submission_only"}',
      tostring(active),
      stats_alloc,
      reused.drawcalls or 0,
      reused.drawcallsbatched or 0,
      reused.shaderswitches or 0,
      reused.canvasswitches or 0,
      reused.texturememory or 0
    )
  end

  -- Capability-guarded WoW C_AddOnProfiler.MeasureCall check (strictly WoW profiles).
  local addon_profiler_available = (type(C_AddOnProfiler) == "table" and type(C_AddOnProfiler.MeasureCall) == "function")
  local addon_profiler_measured_ms = "null"
  if addon_profiler_available then
    local pt0 = now_sec()
    C_AddOnProfiler.MeasureCall(drv.run_sim, cfg.work_n, cfg.seed)
    addon_profiler_measured_ms = string.format("%.6f", (now_sec() - pt0) * 1000.0)
  end

  -- Pass 4: Separate profiler-overhead measurement (debug.sethook call count).
  local dynamic_calls = -1
  local hook_ms = 0
  if type(debug) == "table" and type(debug.sethook) == "function" then
    local calls = 0
    local function on_call() calls = calls + 1 end
    local ht0 = now_sec()
    debug.sethook(on_call, "c")
    drv.run_sim(cfg.work_n, cfg.seed)
    if drv.run_render then drv.run_render(cfg.work_n, cfg.seed) end
    debug.sethook()
    hook_ms = (now_sec() - ht0) * 1000.0
    dynamic_calls = calls
  end

  local jit_on = false
  if type(jit) == "table" and type(jit.status) == "function" then
    jit_on = jit.status() == true
  end

  local out = string.format(
    '{"workload":"%s","impl":"%s","jit_on":%s,"checksum":%s,"trace_digest":"%s","warm_load_ms":%.6f,"warm_reload_ms":%.6f,"sim_samples_ms":%s,"render_submit_samples_ms":%s,"allocated_bytes":%d,"retained_heap_delta_bytes":%d,"gc_before_kb":%.3f,"gc_after_normal_kb":%.3f,"gc_pause_ms":%.6f,"coroutines_created":%d,"dynamic_call_count":%d,"profiler_hook_ms":%.6f,"addon_profiler_available":%s,"addon_profiler_measured_ms":%s,"love_graphics_stats":%s}',
    json_escape(cfg.workload),
    json_escape(cfg.impl),
    tostring(jit_on),
    tostring(checksum),
    json_escape(trace_digest),
    warm_load_ms,
    reload_ms,
    json_array_nums(sim_samples),
    drv.run_render and json_array_nums(render_samples) or "null",
    allocated_bytes,
    retained_heap_delta_bytes,
    gc_before_kb,
    gc_after_normal_kb,
    gc_pause_ms,
    co_created,
    dynamic_calls,
    hook_ms,
    tostring(addon_profiler_available),
    addon_profiler_measured_ms,
    love_stats_json
  )
  print("LUA_BENCH_JSON:" .. out)
end

local args = _G.__BENCH_ARGS or arg
measure_one({
  workload = args[1],
  impl = args[2],
  mode = args[3],
  entry = args[4],
  work_n = tonumber(args[5]),
  seed = tonumber(args[6]),
  warmup = tonumber(args[7]),
  reps = tonumber(args[8]),
  base_dir = args[9] or ".",
})
