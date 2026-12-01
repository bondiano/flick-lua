local _, ns = ...
-- Read dynamic input so release constant folding cannot precompute the result.
local seed = tonumber("7")
print(ns.App.run_generators(seed))
