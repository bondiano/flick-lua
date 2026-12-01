-- The Lua primitive kernel: pure `Codec` primitives, `Json.json`, `codec`
-- block DSL, `Codec.Derive`, and Standard Schema v1 (`codecStandard`).
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k
local Schema = K.Schema
local SC = K.sc

local pairs, tostring, type = pairs, tostring, type

local JSON_NULL = K.json_null
local is_json_null = K.is_json_null
local is_json_array = K.is_json_array
local json_object = K.json_object
local is_json_object = K.is_json_object
local json_put = K.json_put
local json_object_of = K.json_object_of
local schema_err = K.schema_err
local make_schema_error = K.make_schema_error

local REDACTED = SC.REDACTED
local is_ok = SC.is_ok
local is_err = SC.is_err
local is_some = SC.is_some
local is_none = SC.is_none
local is_bigint = SC.is_bigint
local is_finite = SC.is_finite
local is_array_like = SC.is_array_like
local is_object_like = SC.is_object_like
local obj_has = SC.obj_has
local obj_get = SC.obj_get
local obj_keys = SC.obj_keys
local describe = SC.describe
local at_path = SC.at_path
local mismatch = SC.mismatch
local map_ok = SC.map_ok
local make_witness = SC.make_witness

-- Pure `Codec` primitives, input cycle check, and `Json.json`.

local function inert_problem(input)
  local active = {}
  local function walk(v, path)
    if type(v) ~= "table" or is_json_null(v) or is_bigint(v) or REDACTED[v] ~= nil then
      return nil
    end
    if active[v] then
      return { path = path, message = "a cycle in the input" }
    end
    active[v] = true
    if is_json_object(v) then
      local keys, vals = v.keys, v.vals
      for i = 1, #keys do
        local k = keys[i]
        local prob = walk(vals[k], at_path(path, k))
        if prob ~= nil then
          return prob
        end
      end
    elseif is_array_like(v) then
      for i = 1, #v do
        local prob = walk(v[i], at_path(path, i - 1))
        if prob ~= nil then
          return prob
        end
      end
    else
      for k, val in pairs(v) do
        local p = type(k) == "number" and at_path(path, k - 1) or at_path(path, tostring(k))
        local prob = walk(val, p)
        if prob ~= nil then
          return prob
        end
      end
    end
    active[v] = nil
    return nil
  end
  return walk(input, "")
end

local function is_valid_json_value(v, seen)
  if is_json_null(v) then
    return true
  end
  local tv = type(v)
  if tv == "string" or tv == "boolean" then
    return true
  elseif tv == "number" then
    return is_finite(v)
  elseif tv ~= "table" then
    return false
  end
  seen = seen or {}
  if seen[v] then
    return false
  end
  if is_json_array(v) then
    seen[v] = true
    for i = 1, #v do
      if not is_valid_json_value(v[i], seen) then
        seen[v] = nil
        return false
      end
    end
    seen[v] = nil
    return true
  elseif is_json_object(v) then
    seen[v] = true
    local keys, vals = v.keys, v.vals
    for i = 1, #keys do
      if not is_valid_json_value(vals[keys[i]], seen) then
        seen[v] = nil
        return false
      end
    end
    seen[v] = nil
    return true
  end
  return false
end

local function json_value_check(input, path)
  if is_valid_json_value(input, nil) then
    return K.ok(input)
  end
  return schema_err(path, "expected JSON value, got " .. describe(input))
end

Schema.Json = {
  kind = "json",
  decodeAt = json_value_check,
  encodeAt = json_value_check,
  decode = function(input)
    return json_value_check(input, "")
  end,
  encode = function(input)
    return json_value_check(input, "")
  end,
  value = json_value_check,
  desc = { kind = "json-value" },
}

function K.codecDecodeResult(codec, input)
  local prob = inert_problem(input)
  if prob ~= nil then
    return schema_err(prob.path, prob.message)
  end
  return codec.decode(input)
end

function K.codecEncodeResult(codec, value)
  return codec.encode(value)
end

function K.codecDecode(codec, input)
  return K.fromResult(K.codecDecodeResult(codec, input))
end

function K.codecEncode(codec, value)
  return K.fromResult(K.codecEncodeResult(codec, value))
end

K.codecString = K.schemaString
K.codecBool = K.schemaBool
K.codecBigint = K.schemaBigint
K.codecInt = K.schemaInt
K.codecNumberFinite = K.schemaNumber
K.codecOptionNull = K.schemaOption
K.codecList = K.schemaList

K.codecNumberLossless = make_witness(
  "number-lossless",
  function(input, path)
    if type(input) == "number" then
      return K.ok(input)
    elseif input == "NaN" then
      return K.ok(0 / 0)
    elseif input == "Infinity" then
      return K.ok(1 / 0)
    elseif input == "-Infinity" then
      return K.ok(-1 / 0)
    elseif input == "-0" then
      return K.ok(K.negzero)
    end
    return schema_err(path, "expected a number, got " .. describe(input))
  end,
  function(value, path)
    if type(value) ~= "number" then
      return schema_err(path, "expected a number, got " .. describe(value))
    elseif value ~= value then
      return K.ok("NaN")
    elseif value == 1 / 0 then
      return K.ok("Infinity")
    elseif value == -1 / 0 then
      return K.ok("-Infinity")
    elseif value == 0 and 1 / value < 0 then
      return K.ok("-0")
    end
    return K.ok(value)
  end,
  nil,
  { kind = "lossless-number" }
)

function K.codecOptionNullish(item)
  return make_witness(
    "option-nullish",
    function(input, path)
      if input == nil or is_json_null(input) then
        return K.ok(K.none)
      end
      return map_ok(item.decodeAt(input, path), K.some)
    end,
    function(value, path)
      if is_none(value) then
        return K.ok(JSON_NULL)
      elseif is_some(value) then
        return item.encodeAt(value[1], path)
      end
      return schema_err(path, "expected an Option")
    end,
    nil,
    { kind = "option", item = item }
  )
end

function K.codecTaggedOption(item)
  return make_witness(
    "tagged-option",
    function(input, path)
      if not is_object_like(input, true) then
        return schema_err(path, "expected an object with `_tag` None or Some, got " .. describe(input))
      end
      local tag = obj_get(input, "_tag")
      if tag == "None" then
        return K.ok(K.none)
      elseif tag == "Some" then
        if not obj_has(input, "value") then
          return schema_err(at_path(path, "value"), "a missing key")
        end
        return map_ok(item.decodeAt(obj_get(input, "value"), at_path(path, "value")), K.some)
      end
      return schema_err(at_path(path, "_tag"), "expected one of None, Some")
    end,
    function(value, path)
      if is_none(value) then
        return K.ok(json_object_of("_tag", "None"))
      elseif is_some(value) then
        return map_ok(item.encodeAt(value[1], at_path(path, "value")), function(wire)
          return json_object_of("_tag", "Some", "value", wire)
        end)
      end
      return schema_err(path, "expected an Option")
    end,
    nil,
    { kind = "tagged-option", item = item }
  )
end

function K.codecTransformPure(decode_fn, encode_fn, from)
  return make_witness(
    "transform",
    function(input, path)
      return map_ok(from.decodeAt(input, path), decode_fn)
    end,
    function(value, path)
      return from.encodeAt(encode_fn(value), path)
    end,
    nil,
    { kind = "transform", from = from }
  )
end

function K.codecTransformAs(typed_schema, decode_fn, encode_fn, from)
  local w = K.codecTransformPure(decode_fn, encode_fn, from)
  w.typed_schema = typed_schema
  return w
end

local function rooted_result(res, path)
  if is_ok(res) then
    return res
  end
  local issues = res[1][1]
  local out = {}
  local fallback = path ~= "" and path or "(root)"
  for i = 1, #issues do
    local is = issues[i]
    local p = (is.path == nil or is.path == "" or is.path == "(root)") and fallback or is.path
    out[i] = { path = p, message = is.message }
  end
  return K.err(make_schema_error(out))
end
SC.rooted_result = rooted_result

function K.codecTransformResult(decode_fn, encode_fn, from)
  return make_witness(
    "transform-result",
    function(input, path)
      local base = from.decodeAt(input, path)
      if is_err(base) then
        return base
      end
      return rooted_result(decode_fn(base[1]), path)
    end,
    function(value, path)
      return from.encodeAt(encode_fn(value), path)
    end,
    nil,
    { kind = "transform", from = from, refusal = "a fallible transformation has no JSON Schema form" }
  )
end

function K.codecCheckWhole(predicate, message, from)
  return make_witness(
    "check",
    function(input, path)
      local base = from.decodeAt(input, path)
      if is_err(base) then
        return base
      end
      return predicate(base[1]) and base or schema_err(path, message)
    end,
    function(value, path)
      return predicate(value) and from.encodeAt(value, path) or schema_err(path, message)
    end,
    nil,
    { kind = "transform", from = from, refusal = 'the check "' .. message .. '" has no JSON Schema form' }
  )
end

function K.codecRedactedReveal(item)
  return K.codecTransformPure(K.redactedMake, K.redactedReveal, item)
end

K.codecRedactedMasked = make_witness(
  "redacted-masked",
  function(_, path)
    return schema_err(path, "a masked Redacted value cannot be decoded")
  end,
  function(_, _)
    return K.ok("<redacted>")
  end,
  nil,
  { kind = "literals", values = { "<redacted>" } }
)

-- `codec` block DSL & `Codec.Derive` (`dslField`, `codecField`, `codecRecord`, `codecIgnoreExtra`).

function K.dslField(wire, codec)
  return { wire = wire, codec = codec, optional = false }
end

function K.dslOptionalField(wire, codec)
  return { wire = wire, codec = codec, optional = true }
end

K.dslFieldEffect = K.dslField

function K.dslOnMissing(factory, field)
  return {
    wire = field.wire,
    codec = field.codec,
    optional = field.optional,
    onMissing = factory,
    onMissingEffect = field.onMissingEffect,
  }
end

function K.dslOnMissingEffect(factory, field)
  return {
    wire = field.wire,
    codec = field.codec,
    optional = field.optional,
    onMissing = field.onMissing,
    onMissingEffect = factory,
  }
end

K.codecFieldsEmpty = {}

function K.codecField(label, field, rest)
  local out = {}
  for i = 1, #rest do
    out[i] = rest[i]
  end
  out[#out + 1] = { label, field }
  return out
end

local function make_block_codec(name, fields, ignore_extra)
  local wires = {}
  for i = 1, #fields do
    local w = fields[i][2].wire
    if wires[w] then
      K.defect('two fields of the codec of ' .. name .. ' use the wire name "' .. w .. '"')
    end
    wires[w] = true
  end
  local count = #fields
  local c = make_witness(
    "block:" .. name,
    function(input, path)
      if not is_object_like(input, count == 0 or ignore_extra) then
        return mismatch(path, "an object", input)
      end
      if not ignore_extra then
        local keys = obj_keys(input)
        for i = 1, #keys do
          local k = keys[i]
          if not wires[k] then
            return schema_err(at_path(path, k), "an unknown key")
          end
        end
      end
      local out = {}
      for i = 1, count do
        local label, f = fields[i][1], fields[i][2]
        local where = at_path(path, f.wire)
        if not obj_has(input, f.wire) then
          if f.optional then
            out[label] = K.none
          elseif f.onMissing ~= nil then
            out[label] = f.onMissing(true)
          elseif f.codec.kind == "option-nullish" then
            local dec = f.codec.decodeAt(nil, where)
            if is_err(dec) then
              return dec
            end
            out[label] = dec[1]
          else
            return schema_err(where, "a missing key")
          end
        else
          local dec = f.codec.decodeAt(obj_get(input, f.wire), where)
          if is_err(dec) then
            return dec
          end
          out[label] = f.optional and K.some(dec[1]) or dec[1]
        end
      end
      return K.ok(out)
    end,
    function(value, path)
      if not is_object_like(value, true) then
        return mismatch(path, "an object", value)
      end
      local out = json_object()
      for i = 1, count do
        local label, f = fields[i][1], fields[i][2]
        local field_val = obj_get(value, label)
        if f.optional then
          if not is_none(field_val) then
            if not is_some(field_val) then
              return schema_err(at_path(path, label), "expected an Option")
            end
            local enc = f.codec.encodeAt(field_val[1], at_path(path, f.wire))
            if is_err(enc) then
              return enc
            end
            json_put(out, f.wire, enc[1])
          end
        else
          local enc = f.codec.encodeAt(field_val, at_path(path, f.wire))
          if is_err(enc) then
            return enc
          end
          json_put(out, f.wire, enc[1])
        end
      end
      return K.ok(out)
    end,
    nil,
    { kind = "block", name = name, fields = fields, ignoreExtra = ignore_extra }
  )
  c.block_meta = { name = name, fields = fields, ignoreExtra = ignore_extra }
  return c
end

function K.codecBlock(name, fields)
  return make_block_codec(name, fields, false)
end

function K.codecRecord(name, _, fields)
  return make_block_codec(name, fields, false)
end

function K.codecIgnoreExtra(codec)
  local meta = type(codec) == "table" and codec.block_meta or nil
  if meta ~= nil then
    return make_block_codec(meta.name, meta.fields, true)
  end
  return codec
end

function K.codecStandard(codec)
  return {
    ["~standard"] = {
      version = 1,
      vendor = "flick",
      validate = function(value)
        local r = K.codecDecodeResult(codec, value)
        if is_ok(r) then
          return { value = r[1] }
        end
        local issues = r[1][1]
        local out = {}
        for i = 1, #issues do
          local is = issues[i]
          local p = is.path == "(root)" and {} or K.split_plain(is.path, ".")
          out[i] = { message = is.message, path = p }
        end
        return { issues = out }
      end,
    },
  }
end
