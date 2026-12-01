-- The Lua primitive kernel: `Json` (`Json.parse`, `Json.stringify`),
-- unambiguous JSON runtime values (`null`, `[]`, key-ordered `{}`), and
-- indented JSON formatting for `Codec.json_schema`.
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k

local byte, find, format, sub = string.byte, string.find, string.format, string.sub
local concat, insert = table.concat, table.insert
local floor = math.floor
local getmetatable, next, pairs, rawequal, setmetatable, tonumber, type =
  getmetatable, next, pairs, rawequal, setmetatable, tonumber, type

-- SchemaError / ExportError constructors (bound in `lang.lua`).

local function make_schema_error(issues)
  if K.schema_error then
    return K.schema_error(issues)
  end
  return { _tag = "SchemaError", [1] = issues }
end
K.make_schema_error = make_schema_error

local function schema_err_issues(issues)
  local out = {}
  for i = 1, #issues do
    local is = issues[i]
    local p = is.path
    out[i] = { path = (p == nil or p == "") and "(root)" or p, message = is.message }
  end
  return K.err(make_schema_error(out))
end
K.schema_err_issues = schema_err_issues

local function schema_err(path, message)
  return K.err(make_schema_error({
    { path = (path == nil or path == "") and "(root)" or path, message = message },
  }))
end
K.schema_err = schema_err

local function make_export_error(message)
  if K.export_error then
    return K.export_error(message)
  end
  return { _tag = "ExportError", [1] = message }
end
K.make_export_error = make_export_error

-- Unambiguous JSON runtime values (`null`, array, ECMAScript key-ordered object).

local NULL_MT = {
  __eq = function(a, b)
    return rawequal(a, b)
  end,
}
local JSON_NULL = setmetatable({}, NULL_MT)
K.json_null = JSON_NULL

local function is_json_null(v)
  return rawequal(v, JSON_NULL)
end
K.is_json_null = is_json_null

local ARRAY_MT = {
  __eq = function(a, b)
    local n = #a
    if n ~= #b then
      return false
    end
    for i = 1, n do
      if not K.equals(a[i], b[i]) then
        return false
      end
    end
    return true
  end,
}

local function json_array(items)
  return setmetatable(items or {}, ARRAY_MT)
end
K.json_array = json_array

local function is_json_array(v)
  return type(v) == "table" and getmetatable(v) == ARRAY_MT
end
K.is_json_array = is_json_array

local OBJECT_MT = {
  __eq = function(a, b)
    local ak, bk = a.keys, b.keys
    if #ak ~= #bk then
      return false
    end
    local av, bv = a.vals, b.vals
    for i = 1, #ak do
      local k = ak[i]
      local other = bv[k]
      if other == nil or not K.equals(av[k], other) then
        return false
      end
    end
    return true
  end,
}

local function json_object()
  return setmetatable({ keys = {}, vals = {} }, OBJECT_MT)
end
K.json_object = json_object

local function is_json_object(v)
  return type(v) == "table" and getmetatable(v) == OBJECT_MT
end
K.is_json_object = is_json_object

-- Whether `k` is an ECMAScript array index (`0 <= n <= 2^32 - 2` in canonical decimal).
local function js_array_index(k)
  if k == "0" then
    return 0
  end
  local n = #k
  if n == 0 or n > 10 then
    return nil
  end
  local first = byte(k, 1)
  if first < 49 or first > 57 then
    return nil
  end
  for i = 2, n do
    local c = byte(k, i)
    if c < 48 or c > 57 then
      return nil
    end
  end
  local num = tonumber(k)
  if num and num <= 4294967294 then
    return num
  end
  return nil
end
K.js_array_index = js_array_index

-- Inserts or updates `k = v` in `obj` preserving JS `[[OwnPropertyKeys]]` order.
local function json_put(obj, k, v)
  local vals = obj.vals
  if vals[k] ~= nil then
    vals[k] = v
    return obj
  end
  vals[k] = v
  local keys = obj.keys
  local idx = js_array_index(k)
  if idx == nil then
    keys[#keys + 1] = k
    return obj
  end
  local lo, hi = 1, #keys + 1
  while lo < hi do
    local mid = floor((lo + hi) / 2)
    local m = js_array_index(keys[mid])
    if m == nil or m > idx then
      hi = mid
    else
      lo = mid + 1
    end
  end
  insert(keys, lo, k)
  return obj
end
K.json_put = json_put

local function json_object_of(...)
  local obj = json_object()
  local args = { ... }
  for i = 1, #args, 2 do
    json_put(obj, args[i], args[i + 1])
  end
  return obj
end
K.json_object_of = json_object_of

local function json_copy_object(obj)
  local out = json_object()
  local keys, vals = obj.keys, obj.vals
  local ok_keys, ok_vals = out.keys, out.vals
  for i = 1, #keys do
    local k = keys[i]
    ok_keys[i] = k
    ok_vals[k] = vals[k]
  end
  return out
end
K.json_copy_object = json_copy_object

local function json_without_key(obj, drop)
  local out = json_object()
  local keys, vals = obj.keys, obj.vals
  local ok_keys, ok_vals = out.keys, out.vals
  local n = 0
  for i = 1, #keys do
    local k = keys[i]
    if k ~= drop then
      n = n + 1
      ok_keys[n] = k
      ok_vals[k] = vals[k]
    end
  end
  return out
end
K.json_without_key = json_without_key

local function json_clone(v)
  if is_json_array(v) then
    local out = {}
    for i = 1, #v do
      out[i] = json_clone(v[i])
    end
    return json_array(out)
  elseif is_json_object(v) then
    local out = json_object()
    local keys, vals = v.keys, v.vals
    local ok_keys, ok_vals = out.keys, out.vals
    for i = 1, #keys do
      local k = keys[i]
      ok_keys[i] = k
      ok_vals[k] = json_clone(vals[k])
    end
    return out
  end
  return v
end
K.json_clone = json_clone

-- V8-compatible `Json.parse`.

local function hex_digit(s, idx)
  local c = byte(s, idx)
  if not c then
    return -1
  elseif c >= 48 and c <= 57 then
    return c - 48
  elseif c >= 97 and c <= 102 then
    return c - 87
  elseif c >= 65 and c <= 70 then
    return c - 55
  end
  return -1
end
K.hex_digit = hex_digit

local function parse_json_raw(text)
  local s = text
  local len = #s
  local i = 1
  local problem = nil

  local function at_pos()
    local stop = i - 1
    if stop > len then
      stop = len
    end
    local before = stop > 0 and sub(s, 1, stop) or ""
    local line = 1
    local last_nl = 0
    local pos = 1
    while true do
      local nl = find(before, "\n", pos, true)
      if not nl then
        break
      end
      line = line + 1
      last_nl = nl
      pos = nl + 1
    end
    local col = K.length(sub(before, last_nl + 1)) + 1
    return format("at position %d (line %d column %d)", K.length(before), line, col)
  end

  local function expect(what)
    problem = what .. " in JSON " .. at_pos()
    return nil, false
  end

  local function reason()
    if problem ~= nil then
      return problem
    end
    if i > len then
      return "Unexpected end of JSON input"
    end
    if s == "NaN" or s == "Infinity" or s == "undefined" or s == "[object Object]" then
      return '"' .. s .. '" is not valid JSON'
    end
    local context = 10
    local us = K.units(s)
    local total = #us
    local pos = i > 1 and K.length(sub(s, 1, i - 1)) or 0
    local function around(from0, to0)
      if from0 >= to0 then
        return ""
      end
      return K.from_units(us, from0 + 1, to0)
    end
    local source
    if total < 2 * context + 1 then
      source = '"' .. s .. '"'
    elseif pos < context then
      source = '"' .. around(0, pos + context) .. '"...'
    elseif pos < total - context then
      source = '..."' .. around(pos - context, pos + context) .. '"...'
    else
      source = '..."' .. around(pos - context, total) .. '"'
    end
    return format("Unexpected token '%s', %s is not valid JSON", around(pos, pos + 1), source)
  end

  local function space()
    while i <= len do
      local c = byte(s, i)
      if c == 32 or c == 9 or c == 10 or c == 13 then
        i = i + 1
      else
        break
      end
    end
  end

  local function next_byte()
    if i <= len then
      return byte(s, i)
    end
    return 0
  end

  local function parse_literal(word, val)
    for k = 2, #word do
      i = i + 1
      if i > len then
        return nil, false
      end
      local c = byte(s, i)
      if c == byte(word, k) then
        -- matched
      elseif c == 34 then
        return expect("Unexpected string")
      elseif c == 45 or (c >= 48 and c <= 57) then
        return expect("Unexpected number")
      else
        return nil, false
      end
    end
    i = i + 1
    return val, true
  end

  local function parse_number()
    local start = i
    local neg = false
    local function digits()
      local n = 0
      while i <= len do
        local c = byte(s, i)
        if c >= 48 and c <= 57 then
          i = i + 1
          n = n + 1
        else
          break
        end
      end
      return n
    end
    if byte(s, i) == 45 then
      neg = true
      i = i + 1
    end
    if i <= len and byte(s, i) == 48 then
      i = i + 1
      if i <= len then
        local c = byte(s, i)
        if c >= 48 and c <= 57 then
          return expect("Unexpected number")
        end
      end
    elseif digits() == 0 then
      return expect("No number after minus sign")
    end
    if i <= len and byte(s, i) == 46 then
      i = i + 1
      if digits() == 0 then
        return expect("Unterminated fractional number")
      end
    end
    local mantissa_end = i - 1
    local exp_neg = false
    if i <= len then
      local e = byte(s, i)
      if e == 101 or e == 69 then
        i = i + 1
        if i <= len then
          local sign = byte(s, i)
          if sign == 43 or sign == 45 then
            exp_neg = sign == 45
            i = i + 1
          end
        end
        if digits() == 0 then
          return expect("Exponent part is missing a number")
        end
      end
    end
    local raw = sub(s, start, i - 1)
    local x = tonumber(raw)
    if x == nil then
      local mantissa = sub(s, start, mantissa_end)
      if not find(mantissa, "[1-9]") or exp_neg then
        x = neg and K.negzero or 0
      else
        x = neg and (-1 / 0) or (1 / 0)
      end
    elseif x == 0 and neg then
      x = K.negzero
    end
    return x, true
  end

  local function parse_quoted()
    i = i + 1
    local us = nil
    local plain = i
    while i <= len do
      local c = byte(s, i)
      if c == 34 then
        if us == nil then
          local out = sub(s, plain, i - 1)
          i = i + 1
          return out, true
        end
        i = i + 1
        return K.from_units(us, 1, #us), true
      elseif c < 0x20 then
        expect("Bad control character in string literal")
        return nil, false
      elseif c == 92 then
        if us == nil then
          us = plain <= i - 1 and K.units(sub(s, plain, i - 1)) or {}
        end
        if i + 1 > len then
          problem = "Unexpected end of JSON input"
          return nil, false
        end
        local e = byte(s, i + 1)
        i = i + 2
        if e == 34 or e == 92 or e == 47 then
          us[#us + 1] = e
        elseif e == 98 then
          us[#us + 1] = 8
        elseif e == 102 then
          us[#us + 1] = 12
        elseif e == 110 then
          us[#us + 1] = 10
        elseif e == 114 then
          us[#us + 1] = 13
        elseif e == 116 then
          us[#us + 1] = 9
        elseif e == 117 then
          local code = 0
          for _ = 1, 4 do
            local d = hex_digit(s, i)
            if d < 0 then
              expect("Bad Unicode escape")
              return nil, false
            end
            code = code * 16 + d
            i = i + 1
          end
          us[#us + 1] = code
        else
          i = i - 1
          expect("Bad escaped character")
          return nil, false
        end
      else
        local r, size = K.decode(s, i)
        if us ~= nil then
          if r >= 0x10000 then
            local u = r - 0x10000
            us[#us + 1] = 0xD800 + floor(u / 1024)
            us[#us + 1] = 0xDC00 + u % 1024
          else
            us[#us + 1] = r
          end
        end
        i = i + size
      end
    end
    return nil, false
  end

  local function parse_string()
    local v, ok = parse_quoted()
    if not ok and problem == nil then
      expect("Unterminated string")
    end
    return v, ok
  end

  local parse_value

  local function parse_array()
    i = i + 1
    space()
    if i <= len and byte(s, i) == 93 then
      i = i + 1
      return json_array({}), true
    end
    local items, n = {}, 0
    while true do
      space()
      local v, ok = parse_value()
      if not ok then
        return nil, false
      end
      n = n + 1
      items[n] = v
      space()
      local c = next_byte()
      if c == 44 then
        i = i + 1
      elseif c == 93 then
        i = i + 1
        return json_array(items), true
      else
        return expect("Expected ',' or ']' after array element")
      end
    end
  end

  local function parse_object()
    i = i + 1
    space()
    if i <= len and byte(s, i) == 125 then
      i = i + 1
      return json_object(), true
    end
    local obj = json_object()
    local first = true
    while true do
      space()
      if i > len or byte(s, i) ~= 34 then
        if first then
          return expect("Expected property name or '}'")
        end
        return expect("Expected double-quoted property name")
      end
      first = false
      local k, ok_k = parse_string()
      if not ok_k then
        return nil, false
      end
      space()
      if i > len or byte(s, i) ~= 58 then
        return expect("Expected ':' after property name")
      end
      i = i + 1
      space()
      local v, ok_v = parse_value()
      if not ok_v then
        return nil, false
      end
      json_put(obj, k, v)
      space()
      local c = next_byte()
      if c == 44 then
        i = i + 1
      elseif c == 125 then
        i = i + 1
        return obj, true
      else
        return expect("Expected ',' or '}' after property value")
      end
    end
  end

  parse_value = function()
    if i > len then
      return nil, false
    end
    local c = byte(s, i)
    if c == 123 then
      return parse_object()
    elseif c == 91 then
      return parse_array()
    elseif c == 34 then
      return parse_string()
    elseif c == 116 then
      return parse_literal("true", true)
    elseif c == 102 then
      return parse_literal("false", false)
    elseif c == 110 then
      return parse_literal("null", JSON_NULL)
    elseif c == 45 or (c >= 48 and c <= 57) then
      return parse_number()
    end
    return nil, false
  end

  space()
  local v, ok = parse_value()
  if ok then
    space()
    if i <= len then
      problem = "Unexpected non-whitespace character after JSON " .. at_pos()
      ok = false
    end
  end
  if not ok then
    return nil, reason()
  end
  return v, nil
end
K.parse_json_raw = parse_json_raw

function K.jsonParse(text)
  local v, err_reason = parse_json_raw(text)
  if err_reason ~= nil then
    return schema_err("", "not JSON: " .. err_reason)
  end
  return K.ok(v)
end

-- `Json.stringify` and 2-space indented export formatting.

local function stringify_into(out, v)
  local tv = type(v)
  if tv == "boolean" then
    out[#out + 1] = v and "true" or "false"
  elseif tv == "number" then
    if v ~= v or v == 1 / 0 or v == -1 / 0 then
      out[#out + 1] = "null"
    elseif v == 0 then
      out[#out + 1] = "0"
    else
      out[#out + 1] = K.show_number(v)
    end
  elseif tv == "string" then
    out[#out + 1] = K.quote(v)
  elseif is_json_null(v) then
    out[#out + 1] = "null"
  elseif is_json_array(v) then
    out[#out + 1] = "["
    for i = 1, #v do
      if i > 1 then
        out[#out + 1] = ","
      end
      stringify_into(out, v[i])
    end
    out[#out + 1] = "]"
  elseif is_json_object(v) then
    out[#out + 1] = "{"
    local keys, vals = v.keys, v.vals
    for i = 1, #keys do
      if i > 1 then
        out[#out + 1] = ","
      end
      local k = keys[i]
      out[#out + 1] = K.quote(k)
      out[#out + 1] = ":"
      stringify_into(out, vals[k])
    end
    out[#out + 1] = "}"
  elseif tv == "table" then
    if #v > 0 or next(v) == nil then
      out[#out + 1] = "["
      for i = 1, #v do
        if i > 1 then
          out[#out + 1] = ","
        end
        stringify_into(out, v[i])
      end
      out[#out + 1] = "]"
    else
      local tmp = json_object()
      for k, val in pairs(v) do
        if type(k) == "string" then
          json_put(tmp, k, val)
        end
      end
      stringify_into(out, tmp)
    end
  else
    out[#out + 1] = "null"
  end
end

function K.jsonStringify(v)
  local out = {}
  stringify_into(out, v)
  return concat(out)
end

local function stringify_indented_into(out, v, line)
  local inner = line .. "  "
  if is_json_array(v) then
    if #v == 0 then
      out[#out + 1] = "[]"
      return
    end
    out[#out + 1] = "["
    for i = 1, #v do
      if i > 1 then
        out[#out + 1] = ","
      end
      out[#out + 1] = inner
      stringify_indented_into(out, v[i], inner)
    end
    out[#out + 1] = line .. "]"
  elseif is_json_object(v) then
    local keys, vals = v.keys, v.vals
    if #keys == 0 then
      out[#out + 1] = "{}"
      return
    end
    out[#out + 1] = "{"
    for i = 1, #keys do
      if i > 1 then
        out[#out + 1] = ","
      end
      local k = keys[i]
      out[#out + 1] = inner
      out[#out + 1] = K.quote(k)
      out[#out + 1] = ": "
      stringify_indented_into(out, vals[k], inner)
    end
    out[#out + 1] = line .. "}"
  else
    stringify_into(out, v)
  end
end

local function json_stringify_indented(v)
  local out = {}
  stringify_indented_into(out, v, "\n")
  return concat(out)
end
K.json_stringify_indented = json_stringify_indented
