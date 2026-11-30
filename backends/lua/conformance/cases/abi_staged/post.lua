local _, ns = ...
local pos = tonumber("5")
local neg = tonumber("-2")
-- Invoke exported function directly with dynamic values
print(ns.exports.run_abi(pos, neg))
-- Exercise both uncurried @export and curried staged closure directly from host Lua
local st = ns.App.make_stage(100)
local uncurried = ns.exports.make_stage(200, 9)
print("host_stage=" .. tostring(st(7)) .. ":" .. tostring(st(8)) .. ":" .. tostring(uncurried))
