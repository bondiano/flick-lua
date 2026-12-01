-- Lua value ABI runtime helpers (`flick.lua-ffi@0.1.0`):
-- nil-safe Option/Result conversions, multi-return packing without table
-- holes, variadic argument spreading preserving leading nil holes,
-- non-aliasing List/Tuple copying, and identity-preserving weak-cached
-- callback wrappers.
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k

local select, unpack, type, setmetatable = select, unpack, type, setmetatable

-- Captures every return value (including trailing nil and false) with exact count.
function K.pack(...)
  return { n = select("#", ...), ... }
end

-- Drops the leading `ok` slot from a `K.pack(pcall(...))` result while
-- preserving exact return count and interior/trailing nil holes.
function K.unpack_pcall(packed)
  local count = packed.n - 1
  if count < 0 then
    count = 0
  end
  local out = { n = count }
  for i = 1, count do
    out[i] = packed[i + 1]
  end
  return out
end

-- Calls `fn` with `fixed[1..fixed_n]` followed by `rest[1..rest_n]`, preserving
-- interior and trailing `nil` holes and returning all host results unadjusted.
function K.call_var(fn, fixed, fixed_n, rest, rest_n)
  local total = fixed_n + rest_n
  local args = {}
  for i = 1, fixed_n do
    args[i] = fixed[i]
  end
  for i = 1, rest_n do
    args[fixed_n + i] = rest[i]
  end
  return fn(unpack(args, 1, total))
end

-- Colon/self variadic method call: evaluates `recv` once, looks up `recv[method]`,
-- and passes `(recv, fixed..., rest...)` preserving all `nil` holes and returns.
function K.method_var(recv, method, fixed, fixed_n, rest, rest_n)
  local total = fixed_n + rest_n
  local args = {}
  for i = 1, fixed_n do
    args[i] = fixed[i]
  end
  for i = 1, rest_n do
    args[fixed_n + i] = rest[i]
  end
  return recv[method](recv, unpack(args, 1, total))
end

-- Whether `opt` is Flick's `None` variant (handles both the shared singleton and
-- freshly constructed tagged `None` tables; never collides with `Some None` or `false`).
local function is_none(opt)
  return opt == K.none or (type(opt) == "table" and K.none ~= nil and opt._tag == K.none._tag)
end
K.is_none = is_none

-- `nullable`: maps host `nil` to `None`, preserving `false`, `0`, `""`, and nested `Option`.
function K.from_nullable(v, conv)
  if v == nil then
    return K.none
  end
  if conv then
    v = conv(v)
  end
  return K.some(v)
end

-- `optional i`: maps Flick `None` to Lua `nil`, `Some v` to `conv(v)` (preserving `false`).
function K.to_optional(opt, conv)
  if is_none(opt) then
    return nil
  end
  local v = opt[1]
  if conv then
    return conv(v)
  end
  return v
end

-- Recursively maps a nil-safe Flick `Option` without collapsing nested `Some None`.
function K.map_option(opt, conv)
  if is_none(opt) then
    return K.none
  end
  if conv then
    return K.some(conv(opt[1]))
  end
  return K.some(opt[1])
end

-- Recursively maps a nil-safe Flick `Result` preserving `Ok` / `Err` variants.
local err_tag = nil
function K.map_result(res, err_conv, ok_conv)
  if err_tag == nil and K.err ~= nil then
    err_tag = K.err(true)._tag
  end
  if type(res) == "table" and err_tag ~= nil and res._tag == err_tag then
    local e = res[1]
    if err_conv then
      e = err_conv(e)
    end
    return K.err(e)
  end
  local v = res[1]
  if ok_conv then
    v = ok_conv(v)
  end
  return K.ok(v)
end

-- Correlated Lua `(val..., err)` convention (e.g. `love.filesystem.read`):
-- `packed[1] == nil` (or zero returns) -> `Err (err_conv packed[2])`;
-- any non-nil `packed[1]` (including `false`) -> `Ok (ok_conv packed)`.
function K.from_nil_err(packed, ok_conv, err_conv)
  if packed.n == 0 or packed[1] == nil then
    local e = packed[2]
    if e == nil and packed.n > 2 then
      e = packed[packed.n]
    end
    if err_conv then
      e = err_conv(e)
    end
    return K.err(e)
  end
  local v
  if ok_conv then
    v = ok_conv(packed)
  else
    v = packed[1]
  end
  return K.ok(v)
end

-- Correlated Lua `(ok, val_or_err)` convention (e.g. `pcall`):
-- falsy `packed[1]` -> `Err (err_conv packed[2])`;
-- truthy `packed[1]` -> `Ok (ok_conv packed)` (payload starts at `packed[2]`).
function K.from_ok_err(packed, ok_conv, err_conv)
  if not packed[1] then
    local e = packed[2]
    if e == nil and packed.n > 2 then
      e = packed[packed.n]
    end
    if err_conv then
      e = err_conv(e)
    end
    return K.err(e)
  end
  local v
  if ok_conv then
    v = ok_conv(packed)
  else
    v = packed[2]
  end
  return K.ok(v)
end

-- Copies a 1-based Lua sequence table so host mutations never alias Flick `List`.
function K.copy_list(list, conv)
  local n = #list
  local out = {}
  if conv then
    for i = 1, n do
      out[i] = conv(list[i])
    end
  else
    for i = 1, n do
      out[i] = list[i]
    end
  end
  return out
end

-- Copies a fixed-arity tuple table (or converts slots from a packed multi-return).
function K.copy_tuple(src, n, convs)
  local out = {}
  for i = 1, n do
    local c = convs[i]
    if c then
      out[i] = c(src[i])
    else
      out[i] = src[i]
    end
  end
  return out
end

-- Weak-cached identity-preserving callback adapter:
-- uses `__mode = "kv"` so Lua 5.1 / LuaJIT can collect unused wrappers once
-- the host drops them (no ephemeron leak) while guaranteeing identical Lua
-- function identity as long as the wrapper is retained or live.
local cb_caches = {}
function K.wrap_cb(key, fn, make)
  local cache = cb_caches[key]
  if not cache then
    cache = setmetatable({}, { __mode = "kv" })
    cb_caches[key] = cache
  end
  local wrapped = cache[fn]
  if not wrapped then
    wrapped = make(fn)
    cache[fn] = wrapped
  end
  return wrapped
end
