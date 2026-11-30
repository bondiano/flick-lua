-- Sandboxed PUC-Rio Lua 5.1.5 Performance & Contract Verifier for
-- `examples/wow-status-addon` (#842).
-- NOTE: Runs in stripped PUC-Rio Lua 5.1.5, NOT a live Blizzard WoW client.
--
-- Usage: lua examples/wow-status-addon/wow_perf_sim.lua <dist_dir> <profile>

local dist_dir = assert(arg[1], "missing dist_dir")
local profile = assert(arg[2], "missing profile")

local expected_interface = profile == "wow-retail" and 120105 or 16001
local expected_ver = profile == "wow-retail" and "12.1.5" or "1.60.1"
local expected_build = profile == "wow-retail" and "70961" or "71037"

local function read_all(path)
  local f = assert(io.open(path, "rb"), "cannot open " .. path)
  local text = f:read("*a")
  f:close()
  return text
end

local function parse_toc(toc_path)
  local text = read_all(toc_path)
  local meta, files = {}, {}
  for line in (text .. "\n"):gmatch("([^\r\n]*)\r?\n") do
    local key, val = line:match("^##%s*([^:]+):%s*(.*)$")
    if key then
      meta[key] = val
    elseif line:match("%S") and not line:match("^#") then
      files[#files + 1] = line
    end
  end
  return meta, files
end

local function assert_eq(actual, expected, label)
  if actual ~= expected then
    error(label .. ": expected `" .. tostring(expected) .. "`, got `" .. tostring(actual) .. "`", 2)
  end
end

local function parse_kv(text)
  local out = {}
  for part in (text .. "|"):gmatch("([^|]*)|") do
    local k, v = part:match("^([^=]+)=(.*)$")
    if k then
      out[k] = v
    end
  end
  return out
end

local function percentile(sorted, p)
  if #sorted == 0 then
    return 0.0
  end
  local idx = math.ceil(#sorted * p)
  if idx < 1 then idx = 1 end
  if idx > #sorted then idx = #sorted end
  return sorted[idx]
end

local function boot_perf_sandbox(toc_files, meta)
  local frames = {}
  local timers = {}
  local host_stats = {
    frames_created = 0,
    set_text_calls = 0,
    on_update_calls = 0,
    gc_calls_from_addon = 0,
  }
  local state = {
    in_combat = false,
    zone = "Dornogal",
    unit_secret = false,
    unit_name = "Arthas",
    secret_values = {},
    secret_tables = {},
    now = 100.0,
  }

  local env = {
    assert = assert, error = error, ipairs = ipairs, next = next, pairs = pairs,
    pcall = pcall, xpcall = xpcall, rawequal = rawequal, rawget = rawget, rawset = rawset,
    select = select, setmetatable = setmetatable, getmetatable = getmetatable,
    tonumber = tonumber, tostring = tostring, type = type, unpack = unpack,
    print = print, newproxy = newproxy, math = math, table = table, coroutine = coroutine,
    SlashCmdList = {},
    string = {
      byte = string.byte, char = string.char, find = string.find, format = string.format,
      gmatch = string.gmatch, gsub = string.gsub, len = string.len, lower = string.lower,
      match = string.match, rep = string.rep, reverse = string.reverse, sub = string.sub,
      upper = string.upper,
    },
    -- Detect any forbidden silent global GC tuning by addon code.
    collectgarbage = function(_opt, _arg)
      host_stats.gc_calls_from_addon = host_stats.gc_calls_from_addon + 1
      error("FORBIDDEN: addon must not silently tune global collectgarbage()")
    end,
  }
  env._G = env

  local host_traceback = debug.traceback
  env.debugstack = function(start)
    return host_traceback("", (start or 1) + 1)
  end

  local function make_font_string()
    local fs = { _text = nil }
    function fs:SetText(t)
      host_stats.set_text_calls = host_stats.set_text_calls + 1
      self._text = t
    end
    function fs:GetText() return self._text end
    return fs
  end

  local function make_frame(frame_type, name, parent)
    host_stats.frames_created = host_stats.frames_created + 1
    local f = {
      _type = frame_type, _name = name, _parent = parent,
      _events = {}, _unit_events = {}, _scripts = {},
      _shown = true, _protected = false, _size = { 0, 0 }, _points = {},
    }
    function f:RegisterEvent(ev)
      self._events[ev] = true
      self._unit_events[ev] = nil
      return true
    end
    function f:RegisterUnitEvent(ev, u1, u2)
      self._events[ev] = true
      local units = self._unit_events[ev] or {}
      if u1 then units[u1] = true end
      if u2 then units[u2] = true end
      self._unit_events[ev] = units
      return true
    end
    function f:UnregisterEvent(ev)
      self._events[ev] = nil
      self._unit_events[ev] = nil
      return true
    end
    function f:UnregisterAllEvents()
      self._events = {}
      self._unit_events = {}
    end
    function f:SetScript(kind, fn) self._scripts[kind] = fn end
    function f:GetScript(kind) return self._scripts[kind] end
    function f:Show()
      if self._protected and state.in_combat then
        error("ADDON_ACTION_BLOCKED: Frame:Show() during combat lockdown")
      end
      self._shown = true
    end
    function f:Hide()
      if self._protected and state.in_combat then
        error("ADDON_ACTION_BLOCKED: Frame:Hide() during combat lockdown")
      end
      self._shown = false
    end
    function f:IsShown() return self._shown end
    function f:IsProtected() return self._protected, self._protected end
    function f:SetSize(w, h) self._size = { w, h } end
    function f:SetPoint(pt, x, y) self._points[#self._points + 1] = { pt, x, y } end
    function f:ClearAllPoints() self._points = {} end
    function f:CreateFontString() return make_font_string() end
    frames[#frames + 1] = f
    if name then env[name] = f end
    return f
  end

  local ui_parent = make_frame("Frame", "UIParent", nil)
  env.CreateFrame = function(ft, name, parent, _tpl) return make_frame(ft, name, parent) end
  env.C_UI = { GetUIParent = function() return ui_parent end }
  env.C_Timer = {
    After = function(_sec, cb)
      timers[#timers + 1] = { cb = cb, cancelled = false, repeating = false }
    end,
    NewTimer = function(_sec, cb)
      local h = { cb = cb, cancelled = false, repeating = false }
      function h:Cancel() self.cancelled = true end
      function h:IsCancelled() return self.cancelled end
      timers[#timers + 1] = h
      return h
    end,
    NewTicker = function(_sec, cb, iters)
      local h = { cb = cb, cancelled = false, repeating = true, remaining = iters }
      function h:Cancel() self.cancelled = true end
      function h:IsCancelled() return self.cancelled end
      timers[#timers + 1] = h
      return h
    end,
  }
  env.C_RestrictedActions = {
    InCombatLockdown = function() return state.in_combat end,
    CheckAllowProtectedFunctions = function() return not state.in_combat end,
  }
  env.C_CombatLog = { IsCombatLogRestricted = function() return state.in_combat end }
  env.C_ChatInfo = { InChatMessagingLockdown = function() return false end }
  env.C_AddOns = {
    GetAddOnMetadata = function(addon, field) return addon == "FlickStatus" and meta[field] or nil end,
    IsAddOnLoaded = function(addon) return addon == "FlickStatus", addon == "FlickStatus" end,
  }
  env.GetBuildInfo = function() return expected_ver, expected_build, "Nov 30 2026", expected_interface end
  env.GetTime = function() return state.now end
  env.GetZoneText = function() return state.zone end
  env.GetRealZoneText = function() return state.zone end
  env.GetSubZoneText = function() return "" end
  env.GetRealmName = function() return "Azeroth" end
  env.UnitName = function(_unit)
    if state.unit_secret then
      local tok = { _secret_marker = true }
      state.secret_values[tok] = true
      return tok, nil
    end
    return state.unit_name, "Azeroth"
  end
  env.UnitAffectingCombat = function(_unit) return state.in_combat end
  env.issecretvalue = function(v) return state.secret_values[v] == true end
  env.canaccessvalue = function(v) return state.secret_values[v] ~= true end
  env.canaccesssecrets = function() return false end
  env.issecrettable = function(v) return state.secret_tables[v] == true end
  env.canaccesstable = function(v) return state.secret_tables[v] ~= true end

  local ns = {}
  for i = 1, #toc_files do
    local rel = toc_files[i]
    if rel:match("%.lua$") then
      local code = read_all(dist_dir .. "/" .. rel)
      local fn, err = loadstring(code, "@Interface\\AddOns\\FlickStatus\\" .. rel:gsub("/", "\\"))
      assert(fn, "failed to load " .. rel .. ": " .. tostring(err))
      setfenv(fn, env)
      fn("FlickStatus", ns)
    end
  end

  local function dispatch_event(event, a1, a2)
    for i = 1, #frames do
      local f = frames[i]
      if f._events[event] and type(f._scripts.OnEvent) == "function" then
        local units = f._unit_events[event]
        if units == nil or (a1 ~= nil and units[a1] == true) then
          f._scripts.OnEvent(f, event, a1, a2)
        end
      end
    end
  end

  local function tick_frame(dt)
    state.now = state.now + (dt or 0.016)
    for i = 1, #frames do
      local fn = frames[i]._scripts.OnUpdate
      if type(fn) == "function" then
        host_stats.on_update_calls = host_stats.on_update_calls + 1
        fn(frames[i], dt or 0.016)
      end
    end
  end

  local function tick_timers()
    local snap = #timers
    for i = 1, snap do
      local t = timers[i]
      if not t.cancelled then
        if not t.repeating then
          t.cancelled = true
        elseif t.remaining ~= nil then
          t.remaining = t.remaining - 1
          if t.remaining <= 0 then t.cancelled = true end
        end
        t.cb()
      end
    end
  end

  local function count_active_timers()
    local n = 0
    for i = 1, #timers do
      if not timers[i].cancelled then n = n + 1 end
    end
    return n
  end

  local function count_registered_events()
    local n = 0
    for i = 1, #frames do
      for _ in pairs(frames[i]._events) do n = n + 1 end
    end
    return n
  end

  local function count_on_update_handlers()
    local n = 0
    for i = 1, #frames do
      if type(frames[i]._scripts.OnUpdate) == "function" then n = n + 1 end
    end
    return n
  end

  local function reset_host_stats()
    host_stats.frames_created = 0
    host_stats.set_text_calls = 0
    host_stats.on_update_calls = 0
  end

  return {
    env = env, ns = ns, state = state, host_stats = host_stats,
    dispatch_event = dispatch_event, tick_frame = tick_frame, tick_timers = tick_timers,
    count_active_timers = count_active_timers, count_registered_events = count_registered_events,
    count_on_update_handlers = count_on_update_handlers, reset_host_stats = reset_host_stats,
  }
end

local meta, toc_files = parse_toc(dist_dir .. "/FlickStatus.toc")
local sim = boot_perf_sandbox(toc_files, meta)

local function measure_scenario(setup_fn, run_fn)
  setup_fn()
  sim.reset_host_stats()
  local active_timers_before = sim.count_active_timers()
  local reg_events_before = sim.count_registered_events()
  local on_update_before = sim.count_on_update_handlers()

  collectgarbage("collect")
  local mem_before = collectgarbage("count")
  local samples = {}
  for _ = 1, 5 do
    local t0 = os.clock()
    run_fn()
    samples[#samples + 1] = (os.clock() - t0) * 1000.0
  end
  local mem_after = collectgarbage("count")
  table.sort(samples)

  local kv = parse_kv(sim.ns.exports.read_perf_metrics())
  local res = {
    callbacks = tonumber(kv.callbacks) or 0,
    scans = tonumber(kv.scans) or 0,
    writes = tonumber(kv.writes) or 0,
    skipped = tonumber(kv.skipped) or 0,
    ordinary = tonumber(kv.ordinary) or 0,
    order = kv.order or "",
    flushes = tonumber(kv.flushes) or 0,
    last = kv.last or "",
    armed = kv.armed == "true",
    pool_created = tonumber(kv.pool_created) or 0,
    pool_recycled = tonumber(kv.pool_recycled) or 0,
    host_set_text = sim.host_stats.set_text_calls,
    host_frames = sim.host_stats.frames_created,
    host_on_update = sim.host_stats.on_update_calls,
    reg_events = reg_events_before,
    active_timers = active_timers_before,
    on_update_handlers = on_update_before,
    alloc_kb = math.max(0.0, mem_after - mem_before),
    cpu_p50_ms = percentile(samples, 0.50),
    cpu_p95_ms = percentile(samples, 0.95),
    cpu_max_ms = samples[#samples] or 0.0,
  }
  sim.ns.exports.cleanup_perf_harness()
  return res
end

-- 1. IDLE SCENARIO (30 frames + 5 timer ticks + 10 irrelevant raid1 UNIT_HEALTH events per round)
local function idle_driver()
  for _ = 1, 30 do sim.tick_frame(0.016) end
  for _ = 1, 5 do sim.tick_timers() end
  for _ = 1, 10 do sim.dispatch_event("UNIT_HEALTH", "raid1") end
end

local idle_base = measure_scenario(sim.ns.exports.setup_idle_baseline, idle_driver)
local idle_opt = measure_scenario(sim.ns.exports.setup_idle_optimized, idle_driver)

assert(idle_base.callbacks > 0 and idle_base.writes > 0, "idle baseline must perform work")
assert_eq(idle_opt.callbacks, 0, "idle optimized callbacks")
assert_eq(idle_opt.scans, 0, "idle optimized scans")
assert_eq(idle_opt.writes, 0, "idle optimized widget writes")
assert_eq(idle_opt.host_on_update, 0, "idle optimized OnUpdate ticks")
assert_eq(idle_opt.on_update_handlers, 0, "idle optimized armed OnUpdate handlers")
assert_eq(idle_opt.active_timers, 0, "idle optimized active timers")

-- 2. BURST SCENARIO (30 player + 30 raid1 UNIT_HEALTH + 40 BAG_UPDATE + 1 frame flush per round)
local function burst_driver()
  for i = 1, 30 do
    sim.dispatch_event("UNIT_HEALTH", "raid1")
    sim.dispatch_event("UNIT_HEALTH", "player")
  end
  for i = 1, 40 do
    sim.dispatch_event("BAG_UPDATE", tostring(i))
  end
  sim.tick_frame(0.016)
end

local burst_base = measure_scenario(sim.ns.exports.setup_burst_baseline, burst_driver)
local burst_opt = measure_scenario(sim.ns.exports.setup_burst_optimized, burst_driver)

assert(burst_base.callbacks == 500, "burst baseline callbacks: " .. tostring(burst_base.callbacks))
assert(burst_base.writes == 500, "burst baseline widget writes")
assert(burst_base.host_frames == 500, "burst baseline unpooled frame allocations")
assert(burst_opt.callbacks < burst_base.callbacks, "unit filter must cut burst callbacks")
assert_eq(burst_opt.callbacks, 350, "burst optimized callbacks (30 player + 40 bag) * 5")
assert_eq(burst_opt.ordinary, 200, "ordinary subscriber must observe ALL 40*5 BAG_UPDATE events")
assert_eq(burst_opt.order, "1,2,3,4,5", "ordinary subscriber exact FIFO order")
assert_eq(burst_opt.flushes, 5, "visual LatestChannel coalesces each 100-event burst to 1 frame flush")
assert_eq(burst_opt.writes, 1, "accessible change guard deduplicates unchanged final text across identical rounds")
assert_eq(burst_opt.skipped, 4, "change guard skipped 4 unchanged widget writes")
assert_eq(burst_opt.armed, false, "FrameScheduler disarmed OnUpdate after flush")
assert_eq(burst_opt.pool_created, 1, "UI pool created only 1 reusable row frame")
assert_eq(burst_opt.pool_recycled, 4, "UI pool recycled row frame across rounds")

-- 2b. Coalescing timer burst test (20 rapid triggers -> 1 armed timer, 19 dropped)
sim.ns.exports.setup_burst_optimized()
local coal_res = sim.ns.exports.trigger_coalesced_burst(20)
assert_eq(coal_res, "armed=1,dropped=19", "coalescing timer burst")
sim.ns.exports.cleanup_perf_harness()

-- 3. Reentrant scratch pools, retained payloads, and 10x repeated toggle/scope cleanup
local reent_res = sim.ns.exports.run_reentrant_pool_probe()
assert_eq(
  reent_res,
  "fresh=outer_v1+inner_v2|fresh_reent=1|reject=rejected:42|retained=p2,p3|toggle_in_use=0|toggle_created=1|toggle_recycled=9|toggle_leaked=0",
  "reentrant pool & toggle probe"
)

-- 4. Secret & protected UI compliance (outside combat vs combat lockdown + secret UnitName)
sim.state.in_combat = false
sim.state.unit_secret = false
local ok_sec = sim.ns.exports.run_secret_protected_probe()
assert_eq(ok_sec, "vis:true,false|plain:Arthas:true,false", "non-combat accessible change guard")

local prot = sim.env.FlickPerfProtectedFrame
assert(prot ~= nil, "protected probe frame exists")
prot._protected = true
sim.state.in_combat = true
sim.state.unit_secret = true
local locked_sec = sim.ns.exports.run_secret_protected_probe()
assert_eq(
  locked_sec,
  "blocked:blocked during combat lockdown: Frame:Show|secret_preserved",
  "combat lockdown + secret value preserved without automatic equality"
)
assert_eq(sim.host_stats.gc_calls_from_addon, 0, "addon must never tune global GC silently")

print(string.format(
  "PERF %s IDLE   base(cb=%d ev=%d tmr=%d upd=%d scan=%d wr=%d alloc=%.1fKB cpu_p50=%.3fms p95=%.3fms max=%.3fms) vs opt(cb=%d ev=%d tmr=%d upd=%d scan=%d wr=%d alloc=%.1fKB cpu_p50=%.3fms p95=%.3fms max=%.3fms)",
  profile,
  idle_base.callbacks, idle_base.reg_events, idle_base.active_timers, idle_base.host_on_update, idle_base.scans, idle_base.writes, idle_base.alloc_kb, idle_base.cpu_p50_ms, idle_base.cpu_p95_ms, idle_base.cpu_max_ms,
  idle_opt.callbacks, idle_opt.reg_events, idle_opt.active_timers, idle_opt.host_on_update, idle_opt.scans, idle_opt.writes, idle_opt.alloc_kb, idle_opt.cpu_p50_ms, idle_opt.cpu_p95_ms, idle_opt.cpu_max_ms
))
print(string.format(
  "PERF %s BURST  base(cb=%d ev=%d tmr=%d scan=%d wr=%d frames=%d alloc=%.1fKB cpu_p50=%.3fms p95=%.3fms max=%.3fms) vs opt(cb=%d ev=%d tmr=%d scan=%d wr=%d skip=%d ord=%d flush=%d pool=%d/%d alloc=%.1fKB cpu_p50=%.3fms p95=%.3fms max=%.3fms)",
  profile,
  burst_base.callbacks, burst_base.reg_events, burst_base.active_timers, burst_base.scans, burst_base.writes, burst_base.host_frames, burst_base.alloc_kb, burst_base.cpu_p50_ms, burst_base.cpu_p95_ms, burst_base.cpu_max_ms,
  burst_opt.callbacks, burst_opt.reg_events, burst_opt.active_timers, burst_opt.scans, burst_opt.writes, burst_opt.skipped, burst_opt.ordinary, burst_opt.flushes, burst_opt.pool_created, burst_opt.pool_recycled, burst_opt.alloc_kb, burst_opt.cpu_p50_ms, burst_opt.cpu_p95_ms, burst_opt.cpu_max_ms
))
print("PASS wow_perf_sim (" .. profile .. ", Lua 5.1.5 simulator ONLY; NOT live Blizzard WoW client)")
