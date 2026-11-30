-- Handwritten Lua counterpart for W2 (`sync_handler_loop`), equal algorithm & wrapping i32.
local function i32(x)
  x = x % 4294967296
  if x >= 2147483648 then x = x - 4294967296 end
  return x
end

local function bench_sync(limit, seed)
  local acc = 0
  local env = { factor = function() return seed end }
  for i = 0, limit - 1 do
    local w = env.factor()
    local v
    if i % 17 == 0 then
      v = i32(i32(i + w) * 2)
    else
      v = i32(i32(i * w) + 1)
    end
    acc = i32(acc + v)
  end
  return acc
end

return {
  run_sim = bench_sync,
  run_render = nil,
  checksum_and_trace = function(n, seed)
    local c = bench_sync(n, seed)
    return c, "sync:" .. tostring(n) .. ":" .. tostring(c)
  end,
}
