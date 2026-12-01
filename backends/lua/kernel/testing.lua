-- The Lua primitive kernel: `Test` trees (`testPure`, `testEffect`,
-- `testGroup`, `testSkip`, `testOnly`, `testProperty`) and `Gen` seeded
-- generators (`mulberry32` and JSON case previews), matching
-- `runtime/src/core/testing.ts` bit for bit.
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k

local error, pairs, pcall, type = error, pairs, pcall, type
local floor, fmod = math.floor, math.fmod
local char, sub = string.char, string.sub
local concat, sort = table.concat, table.sort

local TWO32 = 4294967296

function K.testPure(name, body)
  return { kind = "pure", name = name, body = body }
end

-- An effect test: the runner reports it skipped and never runs its task,
-- which the backend does not generate.
function K.testEffect(name)
  return { kind = "effect", name = name }
end

function K.testGroup(name, tests)
  return { kind = "group", name = name, tests = tests }
end

local function marked(test, mode)
  local out = {}
  for key, value in pairs(test) do
    out[key] = value
  end
  out.mode = mode
  return out
end

function K.testSkip(test)
  return marked(test, "skip")
end

function K.testOnly(test)
  return marked(test, "only")
end

-- ECMAScript `ToUint32(x)` (`x >>> 0`) on any IEEE-754 binary64 double.
local function to_uint32(x)
  if x ~= x or x == 0 or x == 1 / 0 or x == -1 / 0 then
    return 0
  end
  local whole = x >= 0 and floor(x) or -floor(-x)
  local r = fmod(whole, TWO32)
  if r < 0 then
    return r + TWO32
  end
  return r == 0 and 0 or r
end

-- `mulberry32`: the JS runtime's seeded generator in `[0, 1)`.
local function random(seed)
  local a = to_uint32(seed)
  return function()
    a = (a + 0x6d2b79f5) % TWO32
    local t = a
    t = K.mul32(K.bxor(t, K.shr(t, 15)), K.bor(t, 1))
    t = K.bxor(t, t + K.mul32(K.bxor(t, K.shr(t, 7)), K.bor(t, 61)))
    return K.bxor(t, K.shr(t, 14)) / TWO32
  end
end
K.random = random

function K.genConstant(value)
  return function(_)
    return value
  end
end

function K.genNumber(low, high)
  return function(rng)
    return low + K.fmul(rng(), high - low)
  end
end

function K.genInt(low, high)
  return function(rng)
    local n = low + floor(rng() * (high - low + 1))
    return n == 0 and 0 or n
  end
end

function K.genBool(rng)
  return rng() < 0.5
end

function K.genString(max)
  return function(rng)
    local len = floor(rng() * (max + 1))
    local out = {}
    for i = 1, len do
      out[i] = char(32 + floor(rng() * 95))
    end
    return concat(out)
  end
end

function K.genList(max, gen)
  return function(rng)
    local len = floor(rng() * (max + 1))
    local out = {}
    for i = 1, len do
      out[i] = gen(rng)
    end
    return out
  end
end

function K.genOneOf(values)
  if #values == 0 then
    K.defect("Gen.one_of needs at least one value")
  end
  return function(rng)
    return values[floor(rng() * #values) + 1]
  end
end

function K.genPair(a, b)
  return function(rng)
    local first = a(rng)
    return { first, b(rng) }
  end
end

function K.genMap(f, gen)
  return function(rng)
    local v = gen(rng)
    return f(v)
  end
end

function K.genFunction(dict, gen)
  return function(rng)
    local seed = floor(rng() * TWO32)
    return function(a)
      return gen(random(K.bxor(seed, dict.hash(a))))
    end
  end
end

local function is_bigint_preview(v)
  local s = v.sign
  if (s ~= -1 and s ~= 0 and s ~= 1) or v._tag ~= nil then
    return false
  end
  for k in pairs(v) do
    if type(k) == "string" and k ~= "sign" then
      return false
    end
  end
  return true
end

local preview_json
function preview_json(v, seen)
  local t = type(v)
  if t == "boolean" then
    return v and "true" or "false"
  elseif t == "number" then
    if v ~= v or v == 1 / 0 or v == -1 / 0 then
      return "null"
    elseif v == 0 then
      return "0"
    end
    return K.show_number(v)
  elseif t == "string" then
    return K.quote(v)
  elseif t == "function" then
    return '"<function>"'
  elseif t ~= "table" then
    return v == nil and "null" or "{}"
  elseif is_bigint_preview(v) then
    return '"' .. K.big_decimal(v) .. 'n"'
  end
  if seen[v] then
    error("cycle", 0)
  end
  seen[v] = true
  local out
  if v == K.none or (K.none ~= nil and v._tag == K.none._tag) then
    out = '{"_id":"Option","_tag":"None"}'
  elseif K.some ~= nil and v._tag == K.some(true)._tag then
    out = '{"_id":"Option","_tag":"Some","value":' .. preview_json(v[1], seen) .. "}"
  elseif K.ok ~= nil and v._tag == K.ok(true)._tag then
    out = '{"_id":"Result","_tag":"Success","value":' .. preview_json(v[1], seen) .. "}"
  elseif K.err ~= nil and v._tag == K.err(true)._tag then
    out = '{"_id":"Result","_tag":"Failure","failure":' .. preview_json(v[1], seen) .. "}"
  elseif type(v._tag) == "string" then
    local parts = { '{"_tag":', K.quote(v._tag) }
    for i = 1, #v do
      parts[#parts + 1] = ',"_' .. (i - 1) .. '":' .. preview_json(v[i], seen)
    end
    parts[#parts + 1] = "}"
    out = concat(parts)
  elseif #v > 0 then
    local items = {}
    for i = 1, #v do
      items[i] = preview_json(v[i], seen)
    end
    out = "[" .. concat(items, ",") .. "]"
  else
    local keys = {}
    for k in pairs(v) do
      if type(k) == "string" and sub(k, 1, 1) ~= "$" then
        keys[#keys + 1] = k
      end
    end
    if #keys > 0 then
      sort(keys, function(a, b)
        return K.compare_strings(a, b) < 0
      end)
      local fields = {}
      for i = 1, #keys do
        local k = keys[i]
        fields[i] = K.quote(k) .. ":" .. preview_json(v[k], seen)
      end
      out = "{" .. concat(fields, ",") .. "}"
    else
      out = "[]"
    end
  end
  seen[v] = nil
  return out
end

local function preview(value)
  local ok, encoded = pcall(preview_json, value, {})
  if ok then
    return encoded
  end
  return "<value>"
end
K.preview = preview

function K.testProperty(name, gen, check)
  return {
    kind = "property",
    name = name,
    run = function(rng, index)
      local value = gen(rng)
      local failed = K.assertion_message(check(value))
      if failed ~= nil then
        return failed .. " (case " .. index .. ": " .. preview(value) .. ")"
      end
      return nil
    end,
  }
end
