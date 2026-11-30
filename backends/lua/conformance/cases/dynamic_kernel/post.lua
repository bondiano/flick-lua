local _, ns = ...
-- Dynamic runtime inputs (cannot be constant-folded by Flick release optimizer)
local max_i32 = 2147483647
local min_i32 = -2147483648
local zero_i32 = tonumber("0")
local neg_one_f = tonumber("-1.0")
local earth = "a" .. string.char(0xF0, 0x9F, 0x8C, 0x8D) .. "b"
local out = ns.exports.run_kernel(max_i32, min_i32, zero_i32, neg_one_f, earth)
print(out)
