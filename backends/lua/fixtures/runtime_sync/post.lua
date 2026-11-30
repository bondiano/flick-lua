local _, ns = ...
ns.App.main(true)

-- Prove proved-synchronous handlers allocate ZERO coroutines across 500 runs.
local orig_create = coroutine.create
local co_count = 0
coroutine.create = function(...)
  co_count = co_count + 1
  return orig_create(...)
end
local ok, sum = pcall(ns.App.bench_sync, 500)
coroutine.create = orig_create
assert(ok, tostring(sum))
assert(co_count == 0, "proved-sync handler allocated " .. tostring(co_count) .. " coroutines")
print("sync_opt:sum=" .. tostring(sum) .. ":coroutines=" .. tostring(co_count))
