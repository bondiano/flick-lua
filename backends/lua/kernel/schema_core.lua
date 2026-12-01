-- The Lua primitive kernel: `Redacted`, shared witness/value predicates,
-- structural runtime validation, and primitive + fixed-width numeric `Schema`
-- witnesses.
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k

local byte, find, match, sub = string.byte, string.find, string.match, string.sub
local floor = math.floor
local getmetatable, next, pairs, rawequal, setmetatable, tostring, type =
  getmetatable, next, pairs, rawequal, setmetatable, tostring, type

local JSON_NULL = K.json_null
local is_json_null = K.is_json_null
local is_json_array = K.is_json_array
local json_object = K.json_object
local is_json_object = K.is_json_object
local json_put = K.json_put
local schema_err = K.schema_err

local Schema = {}
K.Schema = Schema

local Differ = {}
K.Differ = Differ

local Redacted = {}
K.Redacted = Redacted

local SC = {}
K.sc = SC

-- Redacted (`flick:rt` and `flick:Redacted`): weak-keyed secret box.

local REDACTED = setmetatable({}, { __mode = "k" })
SC.REDACTED = REDACTED

function K.redactedMake(v)
  local box = {}
  REDACTED[box] = { val = v }
  return box
end

function K.redactedReveal(r)
  local entry = REDACTED[r]
  if not entry then
    K.defect("not a Redacted value")
  end
  return entry.val
end

function Redacted.flickEquivalent(eq, self_r, that_r)
  return eq(K.redactedReveal(self_r))(K.redactedReveal(that_r))
end

-- Runtime value predicates & tag helpers (`Option`, `Result`, `BigInt`, records, lists).

local tags_cache = {}

local function ok_tag()
  local t = tags_cache.ok
  if not t and K.ok then
    t = K.ok(true)._tag
    tags_cache.ok = t
  end
  return t
end

local function err_tag()
  local t = tags_cache.err
  if not t and K.err then
    t = K.err(true)._tag
    tags_cache.err = t
  end
  return t
end

local function some_tag()
  local t = tags_cache.some
  if not t and K.some then
    t = K.some(true)._tag
    tags_cache.some = t
  end
  return t
end

local function none_tag()
  local t = tags_cache.none
  if not t and K.none then
    t = K.none._tag
    tags_cache.none = t
  end
  return t
end

local function is_ok(r)
  return type(r) == "table" and r._tag == ok_tag()
end
SC.is_ok = is_ok

local function is_err(r)
  return type(r) == "table" and r._tag == err_tag()
end
SC.is_err = is_err

local function is_some(o)
  return type(o) == "table" and o._tag == some_tag()
end
SC.is_some = is_some

local function is_none(o)
  return rawequal(o, K.none) or (type(o) == "table" and o._tag == none_tag())
end
SC.is_none = is_none

local function tag_prefix(t)
  return type(t) == "string" and (match(t, "^([^#]*)#") or t) or nil
end
SC.tag_prefix = tag_prefix

local function is_bigint(v)
  return type(v) == "table"
    and type(v.sign) == "number"
    and v._tag == nil
    and getmetatable(v) == nil
    and REDACTED[v] == nil
end
SC.is_bigint = is_bigint

local function is_finite(n)
  return type(n) == "number" and n == n and n ~= 1 / 0 and n ~= -1 / 0
end
SC.is_finite = is_finite

local function is_integer_num(n)
  return is_finite(n) and floor(n) == n
end
SC.is_integer_num = is_integer_num

local function is_array_like(v)
  if type(v) ~= "table" then
    return false
  end
  if is_json_array(v) then
    return true
  end
  if is_json_object(v) or is_json_null(v) or is_bigint(v) or REDACTED[v] ~= nil or v._tag ~= nil then
    return false
  end
  if getmetatable(v) ~= nil then
    return false
  end
  return #v > 0 or next(v) == nil
end
SC.is_array_like = is_array_like

local function is_object_like(v, allow_empty_plain)
  if type(v) ~= "table" then
    return false
  end
  if is_json_object(v) then
    return true
  end
  if is_json_array(v) or is_json_null(v) or is_bigint(v) or REDACTED[v] ~= nil then
    return false
  end
  if getmetatable(v) ~= nil then
    return false
  end
  if #v > 0 and v._tag == nil then
    return false
  end
  if next(v) == nil then
    return allow_empty_plain == true
  end
  return true
end
SC.is_object_like = is_object_like

local function obj_has(v, k)
  if is_json_object(v) then
    return v.vals[k] ~= nil
  end
  return v[k] ~= nil
end
SC.obj_has = obj_has

local function obj_get(v, k)
  if is_json_object(v) then
    return v.vals[k]
  end
  return v[k]
end
SC.obj_get = obj_get

local function obj_keys(v)
  if is_json_object(v) then
    return v.keys
  end
  local tmp = json_object()
  for k, val in pairs(v) do
    if type(k) == "string" then
      json_put(tmp, k, val)
    end
  end
  return tmp.keys
end
SC.obj_keys = obj_keys

local function describe(v)
  if is_json_null(v) then
    return "null"
  end
  local tv = type(v)
  if tv == "number" then
    if not is_finite(v) then
      return K.show_number(v)
    end
    return "number"
  elseif tv == "string" or tv == "boolean" or tv == "function" then
    return tv
  elseif tv == "table" then
    if is_bigint(v) then
      return "bigint"
    elseif is_array_like(v) then
      return "an array"
    end
    return "an object"
  end
  return "an object"
end
SC.describe = describe

local function at_path(path, key)
  if type(key) == "number" then
    return path .. "[" .. tostring(key) .. "]"
  elseif path == "" then
    return key
  end
  return path .. "." .. key
end
SC.at_path = at_path

local function mismatch(path, expected, input)
  return schema_err(path, "expected " .. expected .. ", got " .. describe(input))
end
SC.mismatch = mismatch

local function map_ok(res, f)
  if is_ok(res) then
    return K.ok(f(res[1]))
  end
  return res
end
SC.map_ok = map_ok

local function normalize_num(n)
  if n == 0 then
    return 0
  end
  return n
end
SC.normalize_num = normalize_num

-- Structural runtime validation (`Schema.validate`).

local function structural_value(desc, input, path)
  if desc == nil then
    return nil
  end
  local kind = desc.kind
  if kind == "list" then
    if not is_array_like(input) then
      return nil
    end
    for i = 1, #input do
      local checked = desc.item.value(input[i], at_path(path, i - 1))
      if is_err(checked) then
        return checked
      end
    end
    return K.ok(input)
  elseif kind == "tuple" then
    if not is_array_like(input) or #input ~= #desc.items then
      return nil
    end
    for i = 1, #desc.items do
      local checked = desc.items[i].value(input[i], at_path(path, i - 1))
      if is_err(checked) then
        return checked
      end
    end
    return K.ok(input)
  elseif kind == "record" then
    local fields = desc.fields
    if not is_object_like(input, #fields == 0) then
      return nil
    end
    for i = 1, #fields do
      local f = fields[i]
      local name, item = f[1], f[2]
      if not obj_has(input, name) then
        return schema_err(at_path(path, name), "a missing key")
      end
      local checked = item.value(obj_get(input, name), at_path(path, name))
      if is_err(checked) then
        return checked
      end
    end
    return K.ok(input)
  elseif kind == "adt" then
    if type(input) ~= "table" or type(input._tag) ~= "string" then
      return nil
    end
    local selected = nil
    for i = 1, #desc.cases do
      if desc.cases[i].tag == input._tag then
        selected = desc.cases[i]
        break
      end
    end
    if not selected then
      return nil
    end
    for i = 1, #selected.fields do
      local key = "_" .. tostring(i - 1)
      local val = input[i]
      if val == nil then
        return nil
      end
      local checked = selected.fields[i].value(val, at_path(path, key))
      if is_err(checked) then
        return checked
      end
    end
    return K.ok(input)
  elseif kind == "option" then
    if is_none(input) then
      return K.ok(input)
    elseif is_some(input) then
      local checked = desc.item.value(input[1], path)
      if is_err(checked) then
        return checked
      end
      return K.ok(input)
    end
    return nil
  elseif kind == "result" then
    if is_ok(input) then
      local checked = desc.value.value(input[1], at_path(path, "ok"))
      if is_err(checked) then
        return checked
      end
      return K.ok(input)
    elseif is_err(input) then
      local checked = desc.error.value(input[1], at_path(path, "err"))
      if is_err(checked) then
        return checked
      end
      return K.ok(input)
    end
    return nil
  elseif kind == "lazy" then
    return desc.get().value(input, path)
  end
  return nil
end

local function make_witness(kind, decode_at, encode_at, value_fn, desc)
  local w = {
    kind = kind,
    desc = desc,
    decodeAt = decode_at,
    encodeAt = encode_at,
  }
  w.decode = function(input)
    return w.decodeAt(input, "")
  end
  w.encode = function(input)
    return w.encodeAt(input, "")
  end
  w.value = value_fn
    or function(input, path)
      local sv = structural_value(w.desc, input, path)
      if sv ~= nil then
        return sv
      end
      return map_ok(w.encodeAt(input, path), function(_)
        return input
      end)
    end
  return w
end
SC.make_witness = make_witness

-- Primitive & fixed-width numeric `Schema` witnesses.

local function check_bounded_int(label, min_v, max_v)
  local msg = "expected an " .. label .. ", an integer from " .. tostring(min_v) .. " to " .. tostring(max_v)
  return function(v, path)
    if type(v) ~= "number" then
      return mismatch(path, "an " .. label, v)
    end
    if is_integer_num(v) and v >= min_v and v <= max_v then
      return K.ok(normalize_num(v))
    end
    return schema_err(path, msg)
  end
end

local function is_digit_string(s)
  if type(s) ~= "string" or #s == 0 then
    return false
  end
  local i = 1
  if byte(s, 1) == 45 then
    if #s == 1 then
      return false
    end
    i = 2
  end
  for k = i, #s do
    local c = byte(s, k)
    if c < 48 or c > 57 then
      return false
    end
  end
  return true
end
SC.is_digit_string = is_digit_string

local INT64_MIN = K.big_parse("-9223372036854775808")
local INT64_MAX = K.big_parse("9223372036854775807")
local UINT64_ZERO = K.big_of_int(0)
local UINT64_MAX = K.big_parse("18446744073709551615")
SC.INT64_MIN = INT64_MIN
SC.INT64_MAX = INT64_MAX
SC.UINT64_ZERO = UINT64_ZERO
SC.UINT64_MAX = UINT64_MAX

local function make_bounded_bigint(kind, label, min_big, max_big)
  local range_msg = "expected an "
    .. label
    .. ", an integer from "
    .. K.big_decimal(min_big)
    .. " to "
    .. K.big_decimal(max_big)
  local function val_check(v, path)
    if not is_bigint(v) then
      return mismatch(path, "an " .. label, v)
    end
    if K.big_compare(v, min_big) >= 0 and K.big_compare(v, max_big) <= 0 then
      return K.ok(v)
    end
    return schema_err(path, range_msg)
  end
  return make_witness(
    kind,
    function(v, path)
      if not is_digit_string(v) then
        local msg = type(v) == "string" and "expected a string of digits"
          or ("expected a string of digits, got " .. describe(v))
        return schema_err(path, msg)
      end
      local n = K.big_parse(v)
      if K.big_compare(n, min_big) >= 0 and K.big_compare(n, max_big) <= 0 then
        return K.ok(n)
      end
      return schema_err(path, range_msg)
    end,
    function(v, path)
      local checked = val_check(v, path)
      if is_ok(checked) then
        return K.ok(K.big_decimal(checked[1]))
      end
      return checked
    end,
    val_check,
    { kind = kind }
  )
end

K.schemaNumber = make_witness(
  "number",
  function(v, path)
    if type(v) == "number" and is_finite(v) then
      return K.ok(v)
    end
    return mismatch(path, "a finite number", v)
  end,
  function(v, path)
    if type(v) == "number" then
      if not is_finite(v) then
        return schema_err(path, K.show_number(v) .. " has no JSON form")
      end
      return K.ok(v)
    end
    return mismatch(path, "a number", v)
  end,
  function(v, path)
    if type(v) == "number" then
      return K.ok(v)
    end
    return mismatch(path, "a number", v)
  end,
  { kind = "number" }
)

local check_string = function(v, path)
  return type(v) == "string" and K.ok(v) or mismatch(path, "a string", v)
end
K.schemaString = make_witness("string", check_string, check_string, check_string, { kind = "string" })

local check_bool = function(v, path)
  return type(v) == "boolean" and K.ok(v) or mismatch(path, "a boolean", v)
end
K.schemaBool = make_witness("bool", check_bool, check_bool, check_bool, { kind = "bool" })

local check_int32 = check_bounded_int("Int", -2147483648, 2147483647)
SC.check_int32 = check_int32
K.schemaInt = make_witness("int", check_int32, check_int32, check_int32, { kind = "int" })

local check_int8 = check_bounded_int("Int8", -128, 127)
K.schemaInt8 = make_witness("int8", check_int8, check_int8, check_int8, { kind = "int8" })

local check_int16 = check_bounded_int("Int16", -32768, 32767)
K.schemaInt16 = make_witness("int16", check_int16, check_int16, check_int16, { kind = "int16" })

local check_uint8 = check_bounded_int("UInt8", 0, 255)
K.schemaUInt8 = make_witness("uint8", check_uint8, check_uint8, check_uint8, { kind = "uint8" })

local check_uint16 = check_bounded_int("UInt16", 0, 65535)
K.schemaUInt16 = make_witness("uint16", check_uint16, check_uint16, check_uint16, { kind = "uint16" })

local check_uint32 = check_bounded_int("UInt32", 0, 4294967295)
K.schemaUInt32 = make_witness("uint32", check_uint32, check_uint32, check_uint32, { kind = "uint32" })

K.schemaInt64 = make_bounded_bigint("int64", "Int64", INT64_MIN, INT64_MAX)
K.schemaUInt64 = make_bounded_bigint("uint64", "UInt64", UINT64_ZERO, UINT64_MAX)

K.schemaBigint = make_witness(
  "bigint",
  function(v, path)
    if not is_digit_string(v) then
      local msg = type(v) == "string" and "expected a string of digits"
        or ("expected a string of digits, got " .. describe(v))
      return schema_err(path, msg)
    end
    return K.ok(K.big_parse(v))
  end,
  function(v, path)
    if is_bigint(v) then
      return K.ok(K.big_decimal(v))
    end
    return mismatch(path, "a BigInt", v)
  end,
  function(v, path)
    if is_bigint(v) then
      return K.ok(v)
    end
    return mismatch(path, "a BigInt", v)
  end,
  { kind = "bigint" }
)

K.schemaFloat32 = make_witness(
  "float32",
  function(v, path)
    if type(v) ~= "number" then
      return mismatch(path, "a finite Float32", v)
    end
    local f = K.toFloat32(v)
    if is_finite(f) then
      return K.ok(f)
    end
    return mismatch(path, "a finite Float32", v)
  end,
  function(v, path)
    if type(v) == "number" then
      if not is_finite(v) then
        return schema_err(path, K.show_number(v) .. " has no JSON form")
      end
      return K.ok(K.toFloat32(v))
    end
    return mismatch(path, "a Float32", v)
  end,
  function(v, path)
    if type(v) == "number" then
      return K.ok(K.toFloat32(v))
    end
    return mismatch(path, "a Float32", v)
  end,
  { kind = "float32" }
)

K.schemaUnit = make_witness(
  "unit",
  function(v, path)
    if is_json_null(v) then
      return K.ok(true)
    end
    return mismatch(path, "null", v)
  end,
  function(v, path)
    if v == true then
      return K.ok(JSON_NULL)
    end
    return mismatch(path, "()", v)
  end,
  function(v, path)
    if v == true then
      return K.ok(true)
    end
    return mismatch(path, "()", v)
  end,
  { kind = "unit" }
)

local check_never = function(v, path)
  return mismatch(path, "nothing (Never)", v)
end
K.schemaNever = make_witness("never", check_never, check_never, check_never, { kind = "never" })

local pass_unknown = function(v, _)
  return K.ok(v)
end
K.schemaUnknown = make_witness("unknown", pass_unknown, pass_unknown, pass_unknown, { kind = "unknown" })

function K.checkEmail(s)
  local at_idx = find(s, "@", 1, true)
  if not at_idx or at_idx == 1 then
    return false
  end
  if find(s, "%s") then
    return false
  end
  local domain = sub(s, at_idx + 1)
  if find(domain, "@", 1, true) then
    return false
  end
  local dot = find(domain, ".", 1, true)
  return dot ~= nil and dot > 1 and dot < #domain
end

function K.checkNonEmpty(s)
  return #s > 0
end

function K.checkPositive(n)
  return n > 0
end

function K.schemaValidate(schema, input)
  return schema.value(input, "")
end

function K.schemaWithGenerator(gen, schema)
  local wrapped = make_witness(schema.kind, schema.decodeAt, schema.encodeAt, schema.value, schema.desc)
  wrapped.gen = gen
  wrapped.annotations = schema.annotations
  return wrapped
end
