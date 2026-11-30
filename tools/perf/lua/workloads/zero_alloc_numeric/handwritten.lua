-- Handwritten Lua counterpart for W1 (`zero_alloc_numeric`), equal algorithm & 0 temp allocations.
local floor = math.floor

local function band16(x)
  return x % 65536
end

local function bxor16(a, b)
  a = a % 65536
  b = b % 65536
  local r, p = 0, 1
  for _ = 1, 16 do
    local da = a % 2
    local db = b % 2
    if da ~= db then r = r + p end
    a = (a - da) * 0.5
    b = (b - db) * 0.5
    p = p * 2
  end
  return r
end

local function bench_numeric(packed)
  local rem = floor(packed / 65536) % 65536
  local h = band16(packed)
  while rem > 0 do
    local lane = rem % 4
    local mixed
    if lane == 0 then
      mixed = h * 251 + rem
    elseif lane == 1 then
      mixed = h * 173 + 19
    elseif lane == 2 then
      mixed = bxor16(h * 31, rem)
    else
      mixed = h + rem * 7
    end
    h = band16(mixed)
    rem = rem - 1
  end
  return h
end

return {
  run_sim = function(n, seed) return bench_numeric(n * 65536 + (seed % 65536)) end,
  run_render = nil,
  checksum_and_trace = function(n, seed)
    local c = bench_numeric(n * 65536 + (seed % 65536))
    return c, "numeric:" .. tostring(n) .. ":" .. tostring(c)
  end,
}
