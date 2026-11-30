local _, ns = ...
local seed = tonumber("7")
print(ns.App.run_effects(seed))

-- Prove proved-synchronous handlers allocate ZERO coroutines across 200 dynamic iterations.
local orig_create = coroutine.create
local co_count = 0
coroutine.create = function(...)
  co_count = co_count + 1
  return orig_create(...)
end
local ok, sum = pcall(ns.App.bench_sync, tonumber("200"))
coroutine.create = orig_create
assert(ok, tostring(sum))
assert(co_count == 0, "proved-sync allocated " .. tostring(co_count) .. " coroutines")
print("sync_zero_co=sum:" .. tostring(sum) .. ":coroutines:" .. tostring(co_count))
