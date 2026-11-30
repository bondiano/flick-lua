local _, ns = ...
assert(type(ns.exports) == "table", "ns.exports must exist")
local s = ns.exports.sum_and_tag(19, 23, "sum")
local a = ns.exports.add_ten(5)
local b = ns.exports.add_ten(15)
print("exports:" .. s .. ":" .. tostring(a) .. ":" .. tostring(b))
