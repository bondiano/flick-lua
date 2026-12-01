-- The Lua primitive kernel: strict JSON Schema 2020-12 exporter
-- (`Codec.json_schema`) and `flick:Schema` literal, `entries`, and array
-- combinators.
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k
local Schema = K.Schema
local SC = K.sc

local error, pcall, tostring, type = error, pcall, tostring, type

local JSON_NULL = K.json_null
local json_array = K.json_array
local json_object = K.json_object
local is_json_object = K.is_json_object
local json_put = K.json_put
local json_object_of = K.json_object_of
local json_copy_object = K.json_copy_object
local schema_err = K.schema_err
local make_export_error = K.make_export_error

local is_ok = SC.is_ok
local is_err = SC.is_err
local is_some = SC.is_some
local is_array_like = SC.is_array_like
local is_object_like = SC.is_object_like
local obj_get = SC.obj_get
local obj_keys = SC.obj_keys
local describe = SC.describe
local at_path = SC.at_path
local mismatch = SC.mismatch
local make_witness = SC.make_witness

-- Strict JSON Schema 2020-12 exporter (`Codec.json_schema` / `codecJsonSchema`).

local EXPORT_REFUSED = {}

local function refuse_export(path, reason)
  error({ [EXPORT_REFUSED] = path .. " -> JSON Schema: " .. reason }, 0)
end

local function closed_object_schema(fields, closed)
  local props = json_object()
  local req = {}
  for i = 1, #fields do
    local k, s = fields[i][1], fields[i][2]
    json_put(props, k, s)
    req[i] = k
  end
  if not closed then
    return json_object_of("type", "object", "properties", props, "required", json_array(req))
  end
  return json_object_of(
    "type",
    "object",
    "properties",
    props,
    "required",
    json_array(req),
    "additionalProperties",
    false
  )
end

local KNOWN_EXPORT_CHECKS = {
  email = { { "format", "email" } },
  non_empty = { { "minLength", 1 } },
  positive = { { "exclusiveMinimum", 0 } },
}

local function apply_annotations(schema, out)
  local ann = type(schema) == "table" and schema.annotations or nil
  if ann == nil or not is_json_object(out) then
    return out
  end
  local copy = json_copy_object(out)
  if is_some(ann.title) then
    json_put(copy, "title", ann.title[1])
  end
  if is_some(ann.description) then
    json_put(copy, "description", ann.description[1])
  end
  return copy
end

local function export_node(schema, path, defs)
  if type(schema) ~= "table" or schema.desc == nil then
    refuse_export(path, "unsupported codec")
  end
  local desc = schema.desc
  local kind = desc.kind
  local res
  if kind == "json-value" then
    refuse_export(path, "JSON value has no JSON form")
  elseif kind == "number" or kind == "float32" then
    res = json_object_of("type", "number")
  elseif kind == "string" then
    res = json_object_of("type", "string")
  elseif kind == "bool" then
    res = json_object_of("type", "boolean")
  elseif kind == "int" then
    res = json_object_of("type", "integer", "minimum", -2147483648, "maximum", 2147483647)
  elseif kind == "int8" then
    res = json_object_of("type", "integer", "minimum", -128, "maximum", 127)
  elseif kind == "int16" then
    res = json_object_of("type", "integer", "minimum", -32768, "maximum", 32767)
  elseif kind == "uint8" then
    res = json_object_of("type", "integer", "minimum", 0, "maximum", 255)
  elseif kind == "uint16" then
    res = json_object_of("type", "integer", "minimum", 0, "maximum", 65535)
  elseif kind == "uint32" then
    res = json_object_of("type", "integer", "minimum", 0, "maximum", 4294967295)
  elseif kind == "int64" or kind == "uint64" or kind == "bigint" then
    res = json_object_of("type", "string", "pattern", "^-?[0-9]+$")
  elseif kind == "unit" then
    res = json_object_of("type", "null")
  elseif kind == "never" then
    return false
  elseif kind == "unknown" then
    refuse_export(path, "an Unknown value accepts anything, which strict export does not write")
  elseif kind == "opaque" then
    refuse_export(path, desc.reason)
  elseif kind == "lossless-number" then
    res = json_object_of(
      "anyOf",
      json_array({
        json_object_of("type", "number"),
        json_object_of("enum", json_array({ "NaN", "Infinity", "-Infinity", "-0" })),
      })
    )
  elseif kind == "list" then
    res = json_object_of("type", "array", "items", export_node(desc.item, path .. "[]", defs))
  elseif kind == "non-empty-list" then
    res = json_object_of(
      "type",
      "array",
      "prefixItems",
      json_array({ export_node(desc.item, path .. "[0]", defs) }),
      "items",
      export_node(desc.item, path .. "[]", defs),
      "minItems",
      1
    )
  elseif kind == "list-ensure" then
    res = json_object_of(
      "anyOf",
      json_array({
        export_node(desc.item, path, defs),
        json_object_of("type", "array", "items", export_node(desc.item, path .. "[]", defs)),
      })
    )
  elseif kind == "option" then
    res = json_object_of("anyOf", json_array({ export_node(desc.item, path, defs), json_object_of("type", "null") }))
  elseif kind == "tagged-option" then
    res = json_object_of(
      "oneOf",
      json_array({
        closed_object_schema({ { "_tag", json_object_of("const", "None") } }, true),
        closed_object_schema({
          { "_tag", json_object_of("const", "Some") },
          { "value", export_node(desc.item, at_path(path, "value"), defs) },
        }, true),
      })
    )
  elseif kind == "result" then
    res = json_object_of(
      "oneOf",
      json_array({
        closed_object_schema({ { "ok", export_node(desc.value, at_path(path, "ok"), defs) } }, true),
        closed_object_schema({ { "err", export_node(desc.error, at_path(path, "err"), defs) } }, true),
      })
    )
  elseif kind == "tuple" then
    local items = {}
    for i = 1, #desc.items do
      items[i] = export_node(desc.items[i], at_path(path, i - 1), defs)
    end
    res = json_object_of("type", "array", "prefixItems", json_array(items), "items", false)
  elseif kind == "record" then
    local flds = {}
    for i = 1, #desc.fields do
      local f = desc.fields[i]
      flds[i] = { f[1], export_node(f[2], at_path(path, f[1]), defs) }
    end
    res = closed_object_schema(flds, true)
  elseif kind == "adt" then
    if #desc.cases == 0 then
      res = json_object_of("enum", json_array({}))
    else
      local members = {}
      for i = 1, #desc.cases do
        local c = desc.cases[i]
        local props = { { "_tag", json_object_of("const", c.name) } }
        for j = 1, #c.fields do
          local k = "_" .. tostring(j - 1)
          props[j + 1] = { k, export_node(c.fields[j], at_path(at_path(path, c.name), k), defs) }
        end
        members[i] = closed_object_schema(props, true)
      end
      res = json_object_of("oneOf", json_array(members))
    end
  elseif kind == "lazy" then
    if defs.vals[desc.name] == nil then
      json_put(defs, desc.name, JSON_NULL)
      json_put(defs, desc.name, export_node(desc.get(), path, defs))
    end
    res = json_object_of("$ref", "#/$defs/" .. desc.name)
  elseif kind == "literals" then
    if desc.union == false or (#desc.values == 1 and desc.union == nil) then
      res = json_object_of("const", desc.values[1])
    else
      local arr = {}
      for i = 1, #desc.values do
        arr[i] = desc.values[i]
      end
      res = json_object_of("enum", json_array(arr))
    end
  elseif kind == "enum-tags" then
    local members = {}
    for i = 1, #desc.pairs do
      members[i] = closed_object_schema({ { "_tag", json_object_of("const", desc.pairs[i][1]) } }, true)
    end
    res = json_object_of("oneOf", json_array(members))
  elseif kind == "refined" then
    local base = export_node(desc.base, path, defs)
    local kw = desc.known ~= nil and KNOWN_EXPORT_CHECKS[desc.known] or nil
    if kw == nil then
      refuse_export(path, "the check of " .. desc.name .. " has no JSON Schema form")
    end
    if not is_json_object(base) then
      return base
    end
    local merged = json_copy_object(base)
    for i = 1, #kw do
      json_put(merged, kw[i][1], kw[i][2])
    end
    res = merged
  elseif kind == "transform" then
    if desc.refusal ~= nil then
      refuse_export(path, desc.refusal)
    end
    res = export_node(desc.from, path, defs)
  elseif kind == "entries" then
    if desc.unsupported then
      refuse_export(path, "a property check has no JSON Schema form")
    end
    res = json_object_of("type", "object", "additionalProperties", export_node(desc.value, path .. "[]", defs))
    if desc.min ~= nil then
      json_put(res, "minProperties", desc.min)
    end
    if desc.max ~= nil then
      json_put(res, "maxProperties", desc.max)
    end
  elseif kind == "block" then
    local props = json_object()
    local req = {}
    for i = 1, #desc.fields do
      local f = desc.fields[i][2]
      json_put(props, f.wire, export_node(f.codec, at_path(path, f.wire), defs))
      if not f.optional and f.onMissing == nil and f.codec.kind ~= "option-nullish" then
        req[#req + 1] = f.wire
      end
    end
    res = json_object_of("type", "object", "properties", props, "required", json_array(req))
    if not desc.ignoreExtra then
      json_put(res, "additionalProperties", false)
    end
  elseif kind == "custom-json" then
    res = desc.make(path, defs)
  else
    refuse_export(path, "unsupported schema")
  end
  return apply_annotations(schema, res)
end

function K.codecJsonSchema(name, codec)
  local defs = json_object()
  local ok, top = pcall(export_node, codec, name, defs)
  if not ok then
    if type(top) == "table" and top[EXPORT_REFUSED] ~= nil then
      return K.err(make_export_error(top[EXPORT_REFUSED]))
    end
    error(top, 0)
  end
  if not is_json_object(top) then
    return K.err(make_export_error(name .. " -> JSON Schema: no value has this type"))
  end
  local output = json_object()
  json_put(output, "$schema", "https://json-schema.org/draft/2020-12/schema")
  for i = 1, #top.keys do
    local k = top.keys[i]
    json_put(output, k, top.vals[k])
  end
  if #defs.keys > 0 then
    json_put(output, "$defs", defs)
  end
  return K.ok(K.json_stringify_indented(output))
end

-- `flick:Schema` pure combinators (`Codec.*` string/bytes/entries/annotations/flip/fallbacks & `Differ`).

function Schema.Literal(val)
  local msg = "expected " .. K.jsonStringify(val) .. ", got "
  return make_witness(
    "literal",
    function(v, path)
      return v == val and K.ok(val) or schema_err(path, msg .. describe(v))
    end,
    function(v, path)
      return v == val and K.ok(val) or schema_err(path, msg .. describe(v))
    end,
    nil,
    { kind = "literals", values = { val }, union = false }
  )
end

function Schema.Literals(vals)
  return make_witness(
    "literals-union",
    function(v, path)
      for i = 1, #vals do
        if v == vals[i] then
          return K.ok(v)
        end
      end
      return mismatch(path, "Union", v)
    end,
    function(v, path)
      for i = 1, #vals do
        if v == vals[i] then
          return K.ok(v)
        end
      end
      return mismatch(path, "Union", v)
    end,
    nil,
    { kind = "literals", values = vals, union = true }
  )
end

local function make_entries_codec(val_codec, checks, min_b, max_b, unsupported)
  local function run_checks(obj, path)
    for i = 1, #checks do
      local r = checks[i](obj, path)
      if is_err(r) then
        return r
      end
    end
    return K.ok(obj)
  end
  local c = make_witness(
    "entries",
    function(input, path)
      if not is_object_like(input, true) then
        return schema_err(path, "expected an object")
      end
      local chk = run_checks(input, path)
      if is_err(chk) then
        return chk
      end
      local keys = obj_keys(input)
      local out = {}
      for i = 1, #keys do
        local k = keys[i]
        local dec = val_codec.decodeAt(obj_get(input, k), at_path(path, k))
        if is_err(dec) then
          return dec
        end
        out[i] = { k, dec[1] }
      end
      return K.ok(out)
    end,
    function(input, path)
      if not is_array_like(input) then
        return schema_err(path, "expected a list of string key pairs")
      end
      local out = json_object()
      for i = 1, #input do
        local pair = input[i]
        if type(pair) ~= "table" or type(pair[1]) ~= "string" then
          return schema_err(path, "expected a list of string key pairs")
        end
        local k = pair[1]
        local enc = val_codec.encodeAt(pair[2], at_path(path, k))
        if is_err(enc) then
          return enc
        end
        json_put(out, k, enc[1])
      end
      local chk = run_checks(out, path)
      return is_err(chk) and chk or K.ok(out)
    end,
    nil,
    { kind = "entries", value = val_codec, min = min_b, max = max_b, unsupported = unsupported }
  )
  c.entry_meta = { value = val_codec, checks = checks, min = min_b, max = max_b, unsupported = unsupported }
  return c
end

function Schema.flickEntries(val_codec)
  return make_entries_codec(val_codec, {}, nil, nil, false)
end

local function add_entry_check(codec, fn, min_n, max_n, unsup)
  local m = type(codec) == "table" and codec.entry_meta or nil
  if m == nil then
    K.defect("a property check applies to a codec made by `Codec.entries`")
  end
  local chks = {}
  for i = 1, #m.checks do
    chks[i] = m.checks[i]
  end
  chks[#chks + 1] = fn
  local new_min = m.min
  if min_n ~= nil and (new_min == nil or min_n > new_min) then
    new_min = min_n
  end
  local new_max = m.max
  if max_n ~= nil and (new_max == nil or max_n < new_max) then
    new_max = max_n
  end
  return make_entries_codec(m.value, chks, new_min, new_max, m.unsupported or unsup)
end

function Schema.flickIsMinProperties(n, codec)
  local msg = "expected a value with at least " .. tostring(n) .. " entries, got an object"
  return add_entry_check(codec, function(obj, path)
    return #obj_keys(obj) >= n and K.ok(obj) or schema_err(path, msg)
  end, n, nil, false)
end

function Schema.flickIsMaxProperties(n, codec)
  local msg = "expected a value with at most " .. tostring(n) .. " entries, got an object"
  return add_entry_check(codec, function(obj, path)
    return #obj_keys(obj) <= n and K.ok(obj) or schema_err(path, msg)
  end, nil, n, false)
end

function Schema.flickIsBetweenProperties(min_n, max_n, codec)
  local msg = "expected a value with between " .. tostring(min_n) .. " and " .. tostring(max_n) .. " entries, got an object"
  return add_entry_check(codec, function(obj, path)
    local c = #obj_keys(obj)
    return (c >= min_n and c <= max_n) and K.ok(obj) or schema_err(path, msg)
  end, min_n, max_n, false)
end

function Schema.flickIsPropertyNames(key_codec, codec)
  local msg = "expected an object with property names matching the schema, got an object"
  return add_entry_check(codec, function(obj, path)
    local keys = obj_keys(obj)
    for i = 1, #keys do
      if is_err(key_codec.decode(keys[i])) then
        return schema_err(path, msg)
      end
    end
    return K.ok(obj)
  end, nil, nil, true)
end

function Schema.NonEmptyArray(item)
  local lst = K.schemaList(item)
  return make_witness(
    "non-empty-list",
    function(input, path)
      if is_array_like(input) and #input == 0 then
        return schema_err(at_path(path, 0), "a missing key")
      end
      return lst.decodeAt(input, path)
    end,
    lst.encodeAt,
    nil,
    { kind = "non-empty-list", item = item }
  )
end

function Schema.ArrayEnsure(item)
  local lst = K.schemaList(item)
  return make_witness(
    "list-ensure",
    function(input, path)
      if is_array_like(input) then
        return lst.decodeAt(input, path)
      end
      local single = item.decodeAt(input, path)
      if is_ok(single) then
        return K.ok({ single[1] })
      end
      return single
    end,
    function(value, path)
      if is_array_like(value) and #value == 1 then
        return item.encodeAt(value[1], path)
      end
      return lst.encodeAt(value, path)
    end,
    nil,
    { kind = "list-ensure", item = item }
  )
end
