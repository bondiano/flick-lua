-- Handwritten Lua counterpart for W4 (`love_scene_render`), equal algorithm & wrapping i32.
local floor = math.floor

local function i32(x)
  x = x % 4294967296
  if x >= 2147483648 then x = x - 4294967296 end
  return x
end

local function bench_love_sim(frames, seed)
  local pool = {}
  local size = 0
  local acc = 0
  for frame = 0, frames - 1 do
    if frame > 0 and frame % 20 == 0 then
      pool = {}
      size = 0
    end
    for e = 0, 47 do
      local id = i32(frame * 17 + e * 7 + seed) % 96
      local action = (frame + e) % 6
      if action == 5 then
        local old = pool[id] or 0
        if pool[id] ~= nil then
          pool[id] = nil
          size = size - 1
        end
        acc = i32(acc + old)
      else
        local prev = pool[id] or 1
        local pos = i32(prev + e * 3 + frame + seed) % 1024
        if pool[id] == nil then size = size + 1 end
        pool[id] = pos
        acc = i32(acc + pos)
      end
    end
  end
  return i32(acc + size)
end

local function bench_love_render(frames, seed)
  local prev_blend = -1
  local prev_shader = -1
  local switches = 0
  local acc = 0
  local count = 64
  local half = 32
  for frame = 0, frames - 1 do
    for i = 0, count - 1 do
      local is_alpha = i >= half
      local blend = (not is_alpha) and 0 or (((i + frame) % 3 == 0) and 2 or 1)
      local shader = is_alpha and ((i + seed) % 2 + 1) or 0
      local sw_b = (blend == prev_blend) and 0 or 1
      local sw_s = (shader == prev_shader) and 0 or 1
      local draw_weight = is_alpha and (count - i) or i
      switches = i32(switches + sw_b + sw_s)
      acc = i32(acc + draw_weight + blend * 5 + shader * 11)
      prev_blend = blend
      prev_shader = shader
    end
  end
  return i32(acc + i32(switches * 31))
end

return {
  run_sim = bench_love_sim,
  run_render = bench_love_render,
  checksum_and_trace = function(n, seed)
    local sim_c = bench_love_sim(n, seed)
    local ren_c = bench_love_render(n, seed)
    return sim_c + ren_c, "love:sim=" .. tostring(sim_c) .. ":ren=" .. tostring(ren_c)
  end,
}
