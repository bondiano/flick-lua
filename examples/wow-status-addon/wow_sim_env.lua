-- Shared sandboxed PUC-Rio Lua 5.1.5 environment builder for `examples/wow-status-addon`.
-- Strips `io`/`os`/`debug`/`package`/`require`/`loadfile`/`dofile` from addon chunks
-- while recording deterministic WoW widget call counts and frame state.

local M = {}

local function read_all(path)
  local f = assert(io.open(path, "rb"), "cannot open " .. path)
  local text = f:read("*a")
  f:close()
  return text
end

function M.parse_toc(toc_path)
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

function M.deep_copy_plain(v)
  if type(v) ~= "table" then
    return v
  end
  local out = {}
  for k, val in pairs(v) do
    out[k] = M.deep_copy_plain(val)
  end
  return out
end

function M.assert_eq(actual, expected, label)
  if actual ~= expected then
    error(label .. ": expected `" .. tostring(expected) .. "`, got `" .. tostring(actual) .. "`", 2)
  end
end

function M.profile_info(profile)
  return {
    expected_interface = profile == "wow-retail" and 120105 or 16001,
    expected_ver = profile == "wow-retail" and "12.1.5" or "1.60.1",
    expected_build = profile == "wow-retail" and "70961" or "71037",
  }
end

function M.boot_session(dist_dir, profile, toc_files, initial_saved_vars, meta)
  local info = M.profile_info(profile)
  local frames = {}
  local timers = {}
  local call_counts = {
    CreateFrame = 0,
    CreateFontString = 0,
    CreateTexture = 0,
    SetPoint = 0,
    SetSize = 0,
    SetText = 0,
    SetFontObject = 0,
    SetScript = 0,
    Show = 0,
    Hide = 0,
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

  local host_traceback = debug.traceback
  env.debugstack = function(start)
    return host_traceback("", (start or 1) + 1)
  end

  local function make_font_string()
    call_counts.CreateFontString = call_counts.CreateFontString + 1
    local fs = { _text = nil, _points = {}, _font_object = "GameFontNormal" }
    function fs:SetText(t)
      call_counts.SetText = call_counts.SetText + 1
      self._text = t
    end
    function fs:GetText() return self._text end
    function fs:SetPoint(pt, rel, rpt, x, y)
      call_counts.SetPoint = call_counts.SetPoint + 1
      self._points[#self._points + 1] = { pt, rel, rpt, x, y }
    end
    function fs:ClearAllPoints() self._points = {} end
    function fs:SetJustifyH(j) self._justify_h = j end
    function fs:SetFontObject(fo)
      call_counts.SetFontObject = call_counts.SetFontObject + 1
      self._font_object = fo
    end
    function fs:SetTextColor(r, g, b, a) self._color = { r, g, b, a } end
    return fs
  end

  local function make_texture()
    call_counts.CreateTexture = call_counts.CreateTexture + 1
    local tex = { _path = nil, _points = {} }
    function tex:SetTexture(p) self._path = p end
    function tex:SetPoint(pt, rel, rpt, x, y)
      call_counts.SetPoint = call_counts.SetPoint + 1
      self._points[#self._points + 1] = { pt, rel, rpt, x, y }
    end
    function tex:ClearAllPoints() self._points = {} end
    return tex
  end

  local function make_frame(frame_type, name, parent)
    call_counts.CreateFrame = call_counts.CreateFrame + 1
    local f = {
      _type = frame_type,
      _name = name,
      _parent = parent,
      _events = {},
      _scripts = {},
      _shown = true,
      _enabled = true,
      _protected = false,
      _size = { 0, 0 },
      _points = {},
      _text = nil,
      _vscroll = 0,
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
      call_counts.SetScript = call_counts.SetScript + 1
      self._scripts[kind] = fn
    end
    function f:GetScript(kind)
      return self._scripts[kind]
    end
    function f:Show()
      if self._protected and state.in_combat then
        error("ADDON_ACTION_BLOCKED: Frame:Show() during combat lockdown")
      end
      call_counts.Show = call_counts.Show + 1
      self._shown = true
    end
    function f:Hide()
      if self._protected and state.in_combat then
        error("ADDON_ACTION_BLOCKED: Frame:Hide() during combat lockdown")
      end
      call_counts.Hide = call_counts.Hide + 1
      self._shown = false
    end
    function f:IsShown() return self._shown end
    function f:IsProtected() return self._protected, self._protected end
    function f:SetParent(p) self._parent = p end
    function f:GetParent() return self._parent end
    function f:SetSize(w, h)
      call_counts.SetSize = call_counts.SetSize + 1
      self._size = { w, h }
    end
    function f:SetWidth(w)
      call_counts.SetSize = call_counts.SetSize + 1
      self._size[1] = w
    end
    function f:SetHeight(h)
      call_counts.SetSize = call_counts.SetSize + 1
      self._size[2] = h
    end
    function f:GetSize() return self._size[1], self._size[2] end
    function f:GetWidth() return self._size[1] end
    function f:GetHeight() return self._size[2] end
    function f:SetPoint(pt, a, b, c, d)
      call_counts.SetPoint = call_counts.SetPoint + 1
      self._points[#self._points + 1] = { pt, a, b, c, d }
    end
    function f:GetNumPoints() return #self._points end
    function f:ClearAllPoints() self._points = {} end
    function f:CreateFontString() return make_font_string() end
    function f:CreateTexture() return make_texture() end
    function f:SetText(t)
      call_counts.SetText = call_counts.SetText + 1
      self._text = t
      if self._type == "EditBox" and type(self._scripts.OnTextChanged) == "function" then
        self._scripts.OnTextChanged(self, false)
      end
    end
    function f:GetText() return self._text end
    function f:SetEnabled(en) self._enabled = en == true end
    function f:Enable() self._enabled = true end
    function f:Disable() self._enabled = false end
    function f:IsEnabled() return self._enabled end
    function f:SetNormalFontObject(fo)
      call_counts.SetFontObject = call_counts.SetFontObject + 1
      self._font_object = fo
    end
    function f:SetFontObject(fo)
      call_counts.SetFontObject = call_counts.SetFontObject + 1
      self._font_object = fo
    end
    function f:RegisterForClicks(spec) self._clicks = spec end
    function f:Click(btn, down)
      if self._enabled and type(self._scripts.OnClick) == "function" then
        self._scripts.OnClick(self, btn or "LeftButton", down == true)
      end
    end
    function f:SetAutoFocus(af) self._auto_focus = af == true end
    function f:SetScrollChild(child) self._scroll_child = child end
    function f:GetScrollChild() return self._scroll_child end
    function f:SetVerticalScroll(off)
      self._vscroll = off
      if type(self._scripts.OnVerticalScroll) == "function" then
        self._scripts.OnVerticalScroll(self, off)
      end
    end
    function f:GetVerticalScroll() return self._vscroll end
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
  env.C_UI = { GetUIParent = function() return ui_parent end }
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
  env.C_CombatLog = { IsCombatLogRestricted = function() return state.in_combat end }
  env.C_ChatInfo = { InChatMessagingLockdown = function() return false end }
  env.C_AddOns = {
    GetAddOnMetadata = function(addon, field)
      if addon == "FlickStatus" then return meta[field] end
      return nil
    end,
    IsAddOnLoaded = function(addon)
      return addon == "FlickStatus", addon == "FlickStatus"
    end,
  }
  env.GetBuildInfo = function()
    return info.expected_ver, info.expected_build, "Nov 30 2026", info.expected_interface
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
  env.UnitAffectingCombat = function(_unit) return state.in_combat end
  env.issecretvalue = function(v) return state.secret_values[v] == true end
  env.canaccessvalue = function(v) return state.secret_values[v] ~= true end
  env.canaccesssecrets = function() return false end
  env.issecrettable = function(v) return state.secret_tables[v] == true end
  env.canaccesstable = function(v) return state.secret_tables[v] ~= true end

  if initial_saved_vars ~= nil then
    env.FlickStatusDB = M.deep_copy_plain(initial_saved_vars)
  end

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
    call_counts = call_counts,
    dispatch_event = dispatch_event,
    count_frame_registrations = count_frame_registrations,
  }
end

return M
