-- Sandboxed PUC-Rio Lua 5.1.5 WoW Addon Simulator for `examples/wow-status-addon`
-- (SavedVariables migrations, reload, events, scopes, slash commands, combat & secrets, sourcemaps).
--
-- Usage: lua examples/wow-status-addon/wow_sim.lua <dist_dir> <profile> <expected_fault_line>

local dist_dir = assert(arg[1], "missing dist_dir")
local profile = assert(arg[2], "missing profile")
local expected_fault_line = assert(tonumber(arg[3]), "missing expected_fault_line")

local script_dir = arg[0]:match("^(.*)[/\\][^/\\]+$") or "."
local H = dofile(script_dir .. "/wow_sim_env.lua")
local assert_eq = H.assert_eq
local deep_copy_plain = H.deep_copy_plain
local info = H.profile_info(profile)

-- 1. Parse and verify .toc headers
local meta, toc_files = H.parse_toc(dist_dir .. "/FlickStatus.toc")
assert_eq(tonumber(meta["Interface"]), info.expected_interface, "toc Interface")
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
local s1 = H.boot_session(dist_dir, profile, toc_files, { schema_version = 1, enabled = true, prefix = "Raid" }, meta)
assert(s1.env.io == nil and s1.env.os == nil and s1.env.debug == nil and s1.env.require == nil, "sandbox must strip io/os/debug/require")
assert_eq(s1.ns.addon_name, "FlickStatus", "ns.addon_name")

local boot_msg = s1.ns.exports.init_addon()
assert(
  boot_msg:find("booted:FlickStatus:" .. info.expected_ver .. "." .. info.expected_build .. ":" .. tostring(info.expected_interface), 1, true),
  "boot_msg: " .. boot_msg
)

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
local s2 = H.boot_session(dist_dir, profile, toc_files, persisted, meta)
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

print("PASS wow_sim (" .. profile .. ", interface=" .. tostring(info.expected_interface) .. ", fault=" .. expected_loc .. ")")
