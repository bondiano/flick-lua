local _, ns = ...
local negative_zero = -1 / math.huge
local cases = {
  {-1, 0, -math.huge},
  {0, -1, -math.huge},
  {1, negative_zero, -math.huge},
  {negative_zero, -1, math.huge},
  {-1e-300, 1e-300, -math.huge},
}
-- Repetition exercises both interpreted calls and compiled LuaJIT traces.
for _ = 1, 1000 do
  for _, case in ipairs(cases) do
    local result = ns.App.multiply(case[1])(case[2])
    assert(1 / result == case[3], "Float multiplication lost the zero sign")
  end
end
assert(ns.App.multiply(-1.5)(2) == -3)
local nan = ns.App.multiply(0)(math.huge)
assert(nan ~= nan)
print("float-multiply:ok")
