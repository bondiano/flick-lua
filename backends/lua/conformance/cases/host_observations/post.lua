local _, ns = ...
-- 1. Ill-formed UTF-8 bytes from host become U+FFFD; valid UTF-8 stays intact.
local bad_utf8 = "ok-" .. string.char(0xFF, 0xFE) .. "-end"
print("utf8=" .. ns.exports.sanitize_host_str(bad_utf8))
-- 2. Deterministic addon-style event callback sequence (simulator, not live WoW client).
local e1 = ns.exports.handle_event("ADDON_LOADED", 1)
local e2 = ns.exports.handle_event("PLAYER_LOGIN", 2)
local e3 = ns.exports.handle_event("UNIT_AURA", 3)
print("events=" .. e1 .. "," .. e2 .. "," .. e3)
-- 3. On real LÖVE 11.5, exercise love.filesystem.read (ok + nil_err) & getStats(reused) zero-alloc.
if type(love) == "table" and love.filesystem and love.graphics then
  local ok_data, ok_sz = love.filesystem.read("chunks.txt")
  local miss_data, miss_err = love.filesystem.read("__nonexistent_conf_840__.txt")
  local stats = {}
  love.graphics.getStats(stats)
  assert(ok_data ~= nil and ok_sz > 0, "love.filesystem.read ok failed")
  assert(miss_data == nil and type(miss_err) == "string" and #miss_err > 0, "love.filesystem.read err failed")
  assert(type(stats.drawcalls) == "number" and type(stats.shaderswitches) == "number", "love.graphics.getStats failed")
  print("love_host=read_ok:true|read_err:true|stats_reused:true")
end
