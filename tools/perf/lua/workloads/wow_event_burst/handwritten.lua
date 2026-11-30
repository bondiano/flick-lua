-- Handwritten Lua counterpart for W3 (`wow_event_burst`), equal algorithm & wrapping i32.
local floor = math.floor

local function i32(x)
  x = x % 4294967296
  if x >= 2147483648 then x = x - 4294967296 end
  return x
end

local function trunc_div(a, b)
  if b == 0 then return 0 end
  local q = a / b
  return i32(q >= 0 and floor(q) or -floor(-q))
end

local function bench_wow_sim(events, seed)
  local auras = {}
  local count = 0
  local acc = 0
  for i = 0, events - 1 do
    if i > 0 and i % 250 == 0 then
      auras = {}
      count = 0
    end
    local unit_id = i32(i32(i * 13) + seed) % 64
    local kind = i % 5
    local cur = auras[unit_id] or 0
    if kind == 4 then
      if auras[unit_id] ~= nil then
        auras[unit_id] = nil
        count = count - 1
      end
      acc = i32(acc + cur)
    else
      local next_val = i32(cur + (kind + 1) + (seed % 7))
      if auras[unit_id] == nil then count = count + 1 end
      auras[unit_id] = next_val
      acc = i32(acc + next_val)
    end
  end
  return i32(acc + count)
end

local function bench_wow_ui(events, seed)
  local prev_alpha = 0
  local acc = 0
  for i = 0, events - 1 do
    local slot = i % 40
    local hp_pct = i32(i32(i * 37) + i32(seed * 11)) % 101
    local alpha = hp_pct < 30 and 1 or (hp_pct < 80 and 2 or 3)
    local state_switch = (alpha == prev_alpha) and 0 or 1
    local bar_px = trunc_div(i32(hp_pct * 180), 100)
    acc = i32(acc + slot + bar_px + state_switch * 17)
    prev_alpha = alpha
  end
  return acc
end

return {
  run_sim = bench_wow_sim,
  run_render = bench_wow_ui,
  checksum_and_trace = function(n, seed)
    local sim_c = bench_wow_sim(n, seed)
    local ui_c = bench_wow_ui(n, seed)
    return sim_c + ui_c, "wow:sim=" .. tostring(sim_c) .. ":ui=" .. tostring(ui_c)
  end,
}
