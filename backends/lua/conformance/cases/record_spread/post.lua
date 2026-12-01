local _, ns = ...
-- Read the input at runtime so release folding cannot precompute the result.
local seed = tonumber("7")
print(ns.App.run_spread(seed))
