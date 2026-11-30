-- Sandboxed PUC-Rio Lua 5.1.5 WoW Addon Simulator for `examples/wow-status-addon`.
-- NOTE: This is a deterministic Lua 5.1.5 simulator harness, NOT a live
-- Blizzard World of Warcraft client binary.
--
-- Usage: lua examples/wow-status-addon/wow_sim.lua <dist_dir> <profile> <expected_fault_line>

local dist_dir = assert(arg[1], "missing dist_dir")
local profile = assert(arg[2], "missing profile")
local expected_fault_line = assert(tonumber(arg[3]), "missing expected_fault_line")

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
  local meta = {}
  local files = {}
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

local function deep_copy_plain(v)
  if type(v) ~= "table" then
    return v
  end
  local out = {}
  for k, val in pairs(v) do
    out[k] = deep_copy_plain(val)
  end
  return out
end

local function assert_eq(actual, expected, label)
  if actual ~= expected then
    error(label .. ": expected `" .. tostring(expected) .. "`, got `" .. tostring(actual) .. "`", 2)
  end
end

-- Creates a stripped WoW-like Lua 5.1 sandbox (no io/os/debug/package/require/loadfile/dofile)
-- and loads all `.lua` files from `toc_files` in exact `.toc` order with `("FlickStatus", ns)`.
local function boot_session(toc_files, initial_saved_vars, meta)
  local frames = {}
  local timers = {}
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
    assert = assert,
    error = error,
    ipairs = ipairs,
    next = next,
    pairs = pairs,
    pcall = pcall,
    xpcall = xpcall,
    rawequal = rawequal,
    rawget = rawget,
    rawset = rawset,
    select = select,
    setmetatable = setmetatable,
    getmetatable = getmetatable,
    tonumber = tonumber,
    tostring = tostring,
    type = type,
    unpack = unpack,
    print = print,
    newproxy = newproxy,
    math = math,
    string = {
      byte = string.byte,
      char = string.char,
      find = string.find,
      format = string.format,
      gmatch = string.gmatch,
      gsub = string.gsub,
      len = string.len,
      lower = string.lower,
      match = string.match,
      rep = string.rep,
      reverse = string.reverse,
      sub = string.sub,
      upper = string.upper,
    },
    table = table,
    coroutine = coroutine,
    SlashCmdList = {},
  }
  env._G = env

  -- Simulate WoW's debugstack() without exposing Lua's debug library to addon code.
  local host_traceback = debug.traceback
  env.debugstack = function(start)
    return host_traceback("", (start or 1) + 1)
  end

  local function make_font_string()
    local fs = { _text = nil }
    function fs:SetText(t) self._text = t end
    function fs:GetText() return self._text end
    return fs
  end

  local function make_frame(frame_type, name, parent)
    local f = {
      _type = frame_type,
      _name = name,
      _parent = parent,
      _events = {},
      _scripts = {},
      _shown = true,
      _protected = false,
      _size = { 0, 0 },
      _points = {},
    }
    function f:RegisterEvent(ev)
      self._events[ev] = true
      return true
    end
    function f:UnregisterEvent(ev)
      self._events[ev] = nil
      return true
    end
    function f:UnregisterAllEvents()
      self._events = {}
    end
    function f:SetScript(kind, fn)
      self._scripts[kind] = fn
    end
    function f:GetScript(kind)
      return self._scripts[kind]
    end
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
    function f:IsShown()
      return self._shown
    end
    function f:IsProtected()
      return self._protected, self._protected
    end
    function f:SetSize(w, h)
      self._size = { w, h }
    end
    function f:SetPoint(pt, x, y)
      self._points[#self._points + 1] = { pt, x, y }
    end
    function f:ClearAllPoints()
      self._points = {}
    end
    function f:CreateFontString()
      return make_font_string()
    end
    frames[#frames + 1] = f
    if name then
      env[name] = f
    end
    return f
  end

  local ui_parent = make_frame("Frame", "UIParent", nil)

  env.CreateFrame = function(frame_type, name, parent, _template)
    return make_frame(frame_type, name, parent)
  end
  env.C_UI = {
    GetUIParent = function() return ui_parent end,
  }
  env.C_Timer = {
    After = function(_sec, cb)
      timers[#timers + 1] = { cb = cb, cancelled = false, repeating = false }
    end,
    NewTimer = function(_sec, cb)
      local handle = { cb = cb, cancelled = false, repeating = false }
      function handle:Cancel() self.cancelled = true end
      function handle:IsCancelled() return self.cancelled end
      timers[#timers + 1] = handle
      return handle
    end,
    NewTicker = function(_sec, cb, _iters)
      local handle = { cb = cb, cancelled = false, repeating = true }
      function handle:Cancel() self.cancelled = true end
      function handle:IsCancelled() return self.cancelled end
      timers[#timers + 1] = handle
      return handle
    end,
  }
  env.C_RestrictedActions = {
    InCombatLockdown = function() return state.in_combat end,
    CheckAllowProtectedFunctions = function() return not state.in_combat end,
  }
  env.C_CombatLog = {
    IsCombatLogRestricted = function() return state.in_combat end,
  }
  env.C_ChatInfo = {
    InChatMessagingLockdown = function() return false end,
  }
  env.C_AddOns = {
    GetAddOnMetadata = function(addon, field)
      if addon == "FlickStatus" then
        return meta[field]
      end
      return nil
    end,
    IsAddOnLoaded = function(addon)
      return addon == "FlickStatus", addon == "FlickStatus"
    end,
  }
  env.GetBuildInfo = function()
    return expected_ver, expected_build, "Nov 30 2026", expected_interface
  end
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
  env.UnitAffectingCombat = function(_unit)
    return state.in_combat
  end
  env.issecretvalue = function(v)
    return state.secret_values[v] == true
  end
  env.canaccessvalue = function(v)
    return state.secret_values[v] ~= true
  end
  env.canaccesssecrets = function()
    return false
  end
  env.issecrettable = function(v)
    return state.secret_tables[v] == true
  end
  env.canaccesstable = function(v)
    return state.secret_tables[v] ~= true
  end

  if initial_saved_vars ~= nil then
    env.FlickStatusDB = deep_copy_plain(initial_saved_vars)
  end

  -- Load every .lua chunk in exact .toc order with WoW-style chunk names and stripped env.
  local ns = {}
  for i = 1, #toc_files do
    local rel = toc_files[i]
    if rel:match("%.lua$") then
      local code = read_all(dist_dir .. "/" .. rel)
      local chunk_name = "@Interface\\AddOns\\FlickStatus\\" .. rel:gsub("/", "\\")
      local fn, err = loadstring(code, chunk_name)
      assert(fn, "failed to load " .. rel .. ": " .. tostring(err))
      setfenv(fn, env)
      fn("FlickStatus", ns)
    end
  end

  local function dispatch_event(event, a1, a2)
    for i = 1, #frames do
      local f = frames[i]
      if f._events[event] and type(f._scripts.OnEvent) == "function" then
        f._scripts.OnEvent(f, event, a1, a2)
      end
    end
  end

  local function count_frame_registrations(event)
    local n = 0
    for i = 1, #frames do
      if frames[i]._events[event] then
        n = n + 1
      end
    end
    return n
  end

  return {
    env = env,
    ns = ns,
    state = state,
    frames = frames,
    timers = timers,
    dispatch_event = dispatch_event,
    count_frame_registrations = count_frame_registrations,
  }
end

-- 1. Parse and verify .toc headers
local meta, toc_files = parse_toc(dist_dir .. "/FlickStatus.toc")
assert_eq(tonumber(meta["Interface"]), expected_interface, "toc Interface")
assert_eq(meta["SavedVariables"], "FlickStatusDB", "toc SavedVariables")
assert_eq(meta["SavedVariablesPerCharacter"], "FlickStatusCharDB", "toc SavedVariablesPerCharacter")
assert_eq(meta["X-Flick-Profile"], profile, "toc X-Flick-Profile")

local has_sourcemap, has_exports, has_xml = false, false, false
for i = 1, #toc_files do
  if toc_files[i] == "_flick/sourcemap.lua" then has_sourcemap = true end
  if toc_files[i] == "_flick/exports.lua" then has_exports = true end
  if toc_files[i] == "ui/StatusPanel.xml" then has_xml = true end
end
assert(has_sourcemap, "toc must list _flick/sourcemap.lua")
assert(has_exports, "toc must list _flick/exports.lua")
assert(has_xml, "toc must list ui/StatusPanel.xml")

-- 2. Boot session 1 with v1 SavedVariables -> verify v1->v2 migration & event delivery
local s1 = boot_session(toc_files, { schema_version = 1, enabled = true, prefix = "Raid" }, meta)
assert(s1.env.io == nil and s1.env.os == nil and s1.env.debug == nil and s1.env.require == nil, "sandbox must strip io/os/debug/require")
assert_eq(s1.ns.addon_name, "FlickStatus", "ns.addon_name")

local boot_msg = s1.ns.exports.init_addon()
assert(boot_msg:find("booted:FlickStatus:" .. expected_ver .. "." .. expected_build .. ":" .. tostring(expected_interface), 1, true), "boot_msg: " .. boot_msg)

s1.dispatch_event("ADDON_LOADED", "FlickStatus")
s1.dispatch_event("PLAYER_LOGIN")
local st1 = s1.ns.exports.get_status()
assert_eq(st1, "[Raid] ON zone=Dornogal events=0 load=migrated:1->2", "v1->v2 migrated status")
assert_eq(s1.env.FlickStatusDB.schema_version, 2, "persisted schema_version")
assert_eq(s1.env.FlickStatusDB.title_prefix, "Raid", "persisted title_prefix")
assert_eq(s1.env.FlickStatusDB.alert_threshold, 3, "persisted alert_threshold")
assert_eq(s1.env.FlickStatusDB._tag, nil, "no private _tag persisted")
assert_eq(s1.ns.exports.validate_saved_vars(), "ok", "saved vars plain validation")

-- 3. Simulated /reload: fresh Lua sandbox with persisted v2 SavedVariables
local persisted = deep_copy_plain(s1.env.FlickStatusDB)
local s2 = boot_session(toc_files, persisted, meta)
s2.ns.exports.init_addon()
s2.dispatch_event("ADDON_LOADED", "FlickStatus")
s2.dispatch_event("PLAYER_LOGIN")
assert_eq(s2.ns.exports.get_status(), "[Raid] ON zone=Dornogal events=0 load=current", "post-reload current status")

-- 4. Repeated feature toggles (10 cycles) -> zero duplicates, zero leaked listeners
for _ = 1, 10 do
  assert_eq(s2.ns.exports.toggle_tracking(false), 2, "listeners after toggle off")
  assert_eq(s2.count_frame_registrations("ZONE_CHANGED_NEW_AREA"), 0, "frame unregistered when off")
  assert_eq(s2.ns.exports.toggle_tracking(true), 4, "listeners after toggle on")
  assert_eq(s2.count_frame_registrations("ZONE_CHANGED_NEW_AREA"), 1, "frame registered once when on")
end
s2.state.zone = "Silvermoon"
s2.dispatch_event("ZONE_CHANGED_NEW_AREA")
assert_eq(s2.ns.exports.get_status(), "[Raid] ON zone=Silvermoon events=1 load=current", "single delivery after 10 toggles")
s2.ns.exports.toggle_tracking(false)
s2.dispatch_event("ZONE_CHANGED_NEW_AREA")
assert_eq(s2.ns.exports.get_status(), "[Raid] OFF zone=Silvermoon events=1 load=current", "zero delivery while disabled")

-- 5. Scope cleanup probe (event + timer + slash)
local scoped_res = s2.ns.exports.run_scoped_probe()
assert_eq(scoped_res, "before=2,inside=3,after=2,bag=0,timer_cancelled=true", "scoped probe")
assert_eq(s2.count_frame_registrations("BAG_UPDATE"), 0, "scoped BAG_UPDATE unregistered on frame")
assert_eq(s2.env.SlashCmdList["FLICKTEMP"], nil, "scoped slash command unregistered")

-- 6. Reentrant dispatch (in-flight self-unsubscribe + new listener subscribe)
assert_eq(s2.ns.exports.setup_reentrant_test(), 2, "reentrant initial count")
s2.dispatch_event("REENTRANT_PING")
s2.dispatch_event("REENTRANT_PING")
assert_eq(s2.ns.exports.read_reentrant_log(), "s1,s2,s2,s3|count=2", "reentrant state preserved")
assert_eq(s2.ns.exports.cleanup_reentrant_test(), 0, "reentrant cleanup count")
assert_eq(s2.count_frame_registrations("REENTRANT_PING"), 0, "reentrant frame event unregistered")

-- 7. Slash command /fstatus toggle
assert(type(s2.env.SlashCmdList["FLICKSTATUS"]) == "function", "slash command registered")
s2.env.SlashCmdList["FLICKSTATUS"]("toggle")
assert_eq(s2.ns.exports.get_status(), "[Raid] ON zone=Silvermoon events=1 load=current", "slash toggle ON")
s2.env.SlashCmdList["FLICKSTATUS"]("toggle")
assert_eq(s2.ns.exports.get_status(), "[Raid] OFF zone=Silvermoon events=1 load=current", "slash toggle OFF")

-- 8. Combat lockdown guard on protected frame
local panel_frame = s2.env.FlickStatusPanel
assert(panel_frame ~= nil, "panel frame exists")
panel_frame._protected = true
s2.state.in_combat = true
assert_eq(s2.ns.exports.try_protected_show(), "blocked:blocked during combat lockdown: Frame:Show", "combat lockdown blocked")
s2.state.in_combat = false
assert_eq(s2.ns.exports.try_protected_show(), "shown", "outside combat allowed")

-- 9. Midnight secret-value preservation & SavedVariables unsafe-value rejection
s2.state.unit_secret = true
assert_eq(s2.ns.exports.read_player_name(), "secret:secret or inaccessible value: UnitName(player)", "secret unit blocked")
s2.state.unit_secret = false
assert_eq(s2.ns.exports.read_player_name(), "ok:Arthas", "non-secret unit allowed")

local bad_saved = {
  { "closure", { schema_version = 2, bad = function() end }, "unsafe Lua type `function`" },
  { "userdata", { schema_version = 2, bad = newproxy() }, "unsafe Lua type `userdata`" },
  { "private_tag", { schema_version = 2, bad = { _tag = "Some#1", [1] = 1 } }, "private Flick tagged layout" },
  { "nan", { schema_version = 2, bad = 0 / 0 }, "non-finite number" },
}
for i = 1, #bad_saved do
  local label, tbl, needle = bad_saved[i][1], bad_saved[i][2], bad_saved[i][3]
  s2.env.FlickStatusDB = tbl
  local res = s2.ns.exports.validate_saved_vars()
  assert(res:find(needle, 1, true), "SavedVars must reject " .. label .. ", got: " .. res)
end
local secret_tok = {}
s2.state.secret_values[secret_tok] = true
s2.env.FlickStatusDB = { schema_version = 2, bad = secret_tok }
local secret_res = s2.ns.exports.validate_saved_vars()
assert(secret_res:find("secret value rejected", 1, true), "SavedVars must reject secret value, got: " .. secret_res)

local secret_tbl = { a = 1 }
s2.state.secret_tables[secret_tbl] = true
s2.env.FlickStatusDB = { schema_version = 2, bad = secret_tbl }
local secret_tbl_res = s2.ns.exports.validate_saved_vars()
assert(secret_tbl_res:find("secret value rejected", 1, true), "SavedVars must reject secret table, got: " .. secret_tbl_res)

-- 10. Source-mapped error reporting WITHOUT require/loadfile/io/debug
local mapped_err = s2.ns.exports.trigger_mapped_error()
local expected_loc = "src/StatusAddon/Main.fl:" .. tostring(expected_fault_line)
assert(mapped_err:find(expected_loc, 1, true), "expected mapped location `" .. expected_loc .. "` in: " .. mapped_err)
assert(mapped_err:find("deliberate status fault", 1, true), "expected fault message in: " .. mapped_err)

print("PASS wow_sim (" .. profile .. ", interface=" .. tostring(expected_interface) .. ", fault=" .. expected_loc .. ")")
