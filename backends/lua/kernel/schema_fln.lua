-- The Lua primitive kernel: canonical JSON & FLN schema codecs
-- (`Schema.json_codec` / `schemaJsonCodec`, `Codec.fln` / `schemaFlnCodec`).
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k
local SC = K.sc

local concat = table.concat
local tostring, type = tostring, type

local schema_err = K.schema_err

local is_ok = SC.is_ok
local is_err = SC.is_err
local is_some = SC.is_some
local is_none = SC.is_none
local tag_prefix = SC.tag_prefix
local is_bigint = SC.is_bigint
local is_finite = SC.is_finite
local is_integer_num = SC.is_integer_num
local is_array_like = SC.is_array_like
local is_object_like = SC.is_object_like
local obj_has = SC.obj_has
local obj_get = SC.obj_get
local at_path = SC.at_path
local map_ok = SC.map_ok
local normalize_num = SC.normalize_num
local make_witness = SC.make_witness
local INT64_MIN = SC.INT64_MIN
local INT64_MAX = SC.INT64_MAX
local UINT64_ZERO = SC.UINT64_ZERO
local UINT64_MAX = SC.UINT64_MAX

-- Canonical FLN codec (`Codec.fln` / `schemaFlnCodec`).

local FLN_BOUNDS = {
  int = { "an Int", "I32", K.big_of_int(-2147483648), K.big_of_int(2147483647), false },
  int8 = { "an Int8", "I8", K.big_of_int(-128), K.big_of_int(127), false },
  int16 = { "an Int16", "I16", K.big_of_int(-32768), K.big_of_int(32767), false },
  int64 = { "an Int64", "I64", INT64_MIN, INT64_MAX, true },
  uint8 = { "a UInt8", "U8", K.big_of_int(0), K.big_of_int(255), false },
  uint16 = { "a UInt16", "U16", K.big_of_int(0), K.big_of_int(65535), false },
  uint32 = { "a UInt32", "U32", K.big_of_int(0), K.big_of_int(4294967295), false },
  uint64 = { "a UInt64", "U64", UINT64_ZERO, UINT64_MAX, true },
}

local function fln_suffix_name(opt)
  if is_some(opt) and type(opt[1]) == "table" then
    return tag_prefix(opt[1]._tag)
  end
  return nil
end

local function fln_suffix_opt(suf_name)
  if suf_name == nil then
    return K.none
  end
  local ctor = K["fln_suf_" .. suf_name]
  return K.some(ctor or { _tag = suf_name })
end

local function fln_make_ctor(name, args)
  if K.fln_Constructor then
    return K.fln_Constructor({})(name)(args)
  end
  return { _tag = "Constructor", [1] = {}, [2] = name, [3] = args }
end

local function describe_fln(v)
  if type(v) ~= "table" or type(v._tag) ~= "string" then
    return "a non-FLN value"
  end
  local name = tag_prefix(v._tag)
  if name == "Unit" then
    return "()"
  elseif name == "Bool" or name == "Int" or name == "BigInt" or name == "Float"
    or name == "String" or name == "Tuple" or name == "List" or name == "Record" then
    return name
  elseif name == "Constructor" then
    return type(v[2]) == "string" and v[2] or "Constructor"
  end
  return "a non-FLN value"
end

local function decode_fln_node(schema, v, path)
  local desc = schema.desc
  if desc == nil then
    return schema_err(path, "schema has no canonical FLN form")
  end
  local kind = desc.kind
  local vname = type(v) == "table" and tag_prefix(v._tag) or nil
  local int_spec = FLN_BOUNDS[kind]
  if int_spec ~= nil then
    local label, want_suf, min_b, max_b, as_big =
      int_spec[1], int_spec[2], int_spec[3], int_spec[4], int_spec[5]
    if vname ~= "Int" or not is_bigint(v[1]) then
      return schema_err(path, "expected " .. label .. ", got " .. describe_fln(v))
    end
    local suf = fln_suffix_name(v[2])
    if suf ~= nil and suf ~= want_suf then
      return schema_err(path, "expected " .. label .. " suffix, got mismatched numeric suffix")
    end
    local n = v[1]
    if K.big_compare(n, min_b) < 0 or K.big_compare(n, max_b) > 0 then
      return schema_err(
        path,
        "expected " .. label .. ", an integer from " .. K.big_decimal(min_b) .. " to " .. K.big_decimal(max_b)
      )
    end
    return K.ok(as_big and n or normalize_num(K.Number(n)))
  elseif kind == "unit" then
    return vname == "Unit" and K.ok(true) or schema_err(path, "expected (), got " .. describe_fln(v))
  elseif kind == "bool" then
    return (vname == "Bool" and type(v[1]) == "boolean") and K.ok(v[1])
      or schema_err(path, "expected a boolean, got " .. describe_fln(v))
  elseif kind == "string" then
    return (vname == "String" and type(v[1]) == "string") and K.ok(v[1])
      or schema_err(path, "expected a string, got " .. describe_fln(v))
  elseif kind == "bigint" then
    return (vname == "BigInt" and is_bigint(v[1])) and K.ok(v[1])
      or schema_err(path, "expected a BigInt, got " .. describe_fln(v))
  elseif kind == "number" then
    if vname == "Float" and type(v[1]) == "number" and fln_suffix_name(v[2]) == nil then
      return is_finite(v[1]) and K.ok(v[1]) or schema_err(path, "expected a finite number")
    elseif vname == "Int" and is_bigint(v[1]) and fln_suffix_name(v[2]) == nil then
      local n = K.Number(v[1])
      return is_finite(n) and K.ok(n) or schema_err(path, "expected a finite number")
    end
    return schema_err(path, "expected a finite number, got " .. describe_fln(v))
  elseif kind == "float32" then
    if vname == "Float" and type(v[1]) == "number" then
      local suf = fln_suffix_name(v[2])
      if suf == nil or suf == "F32" then
        local f = K.toFloat32(v[1])
        return is_finite(f) and K.ok(f) or schema_err(path, "expected a finite Float32")
      end
    elseif vname == "Int" and is_bigint(v[1]) and fln_suffix_name(v[2]) == nil then
      local f = K.toFloat32(K.Number(v[1]))
      return is_finite(f) and K.ok(f) or schema_err(path, "expected a finite Float32")
    end
    return schema_err(path, "expected a Float32, got " .. describe_fln(v))
  elseif kind == "never" then
    return schema_err(path, "expected nothing (Never), got " .. describe_fln(v))
  elseif kind == "unknown" then
    return K.ok(v)
  elseif kind == "opaque" then
    return schema_err(path, desc.reason)
  elseif kind == "list" then
    if vname ~= "List" or type(v[1]) ~= "table" then
      return schema_err(path, "expected a list, got " .. describe_fln(v))
    end
    local xs, out = v[1], {}
    for i = 1, #xs do
      local r = decode_fln_node(desc.item, xs[i], at_path(path, i - 1))
      if is_err(r) then
        return r
      end
      out[i] = r[1]
    end
    return K.ok(out)
  elseif kind == "tuple" then
    local n = #desc.items
    if vname ~= "Tuple" or type(v[1]) ~= "table" then
      return schema_err(path, "expected a tuple of " .. tostring(n) .. ", got " .. describe_fln(v))
    end
    local xs, out = v[1], {}
    for i = 1, n do
      if i > #xs then
        return schema_err(at_path(path, i - 1), "a missing tuple item")
      end
      local r = decode_fln_node(desc.items[i], xs[i], at_path(path, i - 1))
      if is_err(r) then
        return r
      end
      out[i] = r[1]
    end
    if #xs > n then
      return schema_err(at_path(path, n), "an extra tuple item")
    end
    return K.ok(out)
  elseif kind == "option" then
    if vname ~= "Constructor" or type(v[2]) ~= "string" or type(v[3]) ~= "table" then
      return schema_err(path, "expected None or Some, got " .. describe_fln(v))
    end
    if v[2] == "None" and #v[3] == 0 then
      return K.ok(K.none)
    elseif v[2] == "Some" and #v[3] == 1 then
      return map_ok(decode_fln_node(desc.item, v[3][1], path), K.some)
    end
    return schema_err(path, "expected None or Some, got " .. v[2])
  elseif kind == "result" then
    if vname ~= "Constructor" or type(v[2]) ~= "string" or type(v[3]) ~= "table" then
      return schema_err(path, "expected Ok or Err, got " .. describe_fln(v))
    end
    if v[2] == "Ok" and #v[3] == 1 then
      return map_ok(decode_fln_node(desc.value, v[3][1], at_path(path, "ok")), K.ok)
    elseif v[2] == "Err" and #v[3] == 1 then
      return map_ok(decode_fln_node(desc.error, v[3][1], at_path(path, "err")), K.err)
    end
    return schema_err(path, "expected Ok or Err, got " .. v[2])
  elseif kind == "record" then
    if vname ~= "Record" or type(v[1]) ~= "table" then
      return schema_err(path, "expected a record, got " .. describe_fln(v))
    end
    local entries = v[1]
    local by_key, order = {}, {}
    for i = 1, #entries do
      local pair = entries[i]
      if type(pair) == "table" and type(pair[1]) == "string" then
        local k = pair[1]
        if by_key[k] == nil then
          order[#order + 1] = k
        end
        by_key[k] = pair[2]
      end
    end
    local out, known = {}, {}
    for i = 1, #desc.fields do
      local name, fschema = desc.fields[i][1], desc.fields[i][2]
      known[name] = true
      if by_key[name] == nil then
        return schema_err(at_path(path, name), "a missing key")
      end
      local r = decode_fln_node(fschema, by_key[name], at_path(path, name))
      if is_err(r) then
        return r
      end
      out[name] = r[1]
    end
    for i = 1, #order do
      local k = order[i]
      if not known[k] then
        return schema_err(at_path(path, k), "an unknown key")
      end
    end
    return K.ok(out)
  elseif kind == "adt" then
    if vname ~= "Constructor" or type(v[2]) ~= "string" or type(v[3]) ~= "table" then
      return schema_err(path, "expected a constructor, got " .. describe_fln(v))
    end
    local cname, args = v[2], v[3]
    local selected = nil
    local names = {}
    for i = 1, #desc.cases do
      names[i] = desc.cases[i].name
      if desc.cases[i].name == cname then
        selected = desc.cases[i]
      end
    end
    if not selected then
      return schema_err(path, "expected one of " .. concat(names, ", "))
    end
    if #args ~= #selected.fields then
      return schema_err(
        path,
        "constructor " .. cname .. " expects " .. tostring(#selected.fields) .. " argument(s), got " .. tostring(#args)
      )
    end
    local out = { _tag = selected.tag }
    for i = 1, #selected.fields do
      local r = decode_fln_node(selected.fields[i], args[i], at_path(path, "_" .. tostring(i - 1)))
      if is_err(r) then
        return r
      end
      out[i] = r[1]
    end
    return K.ok(out)
  elseif kind == "lazy" then
    return decode_fln_node(desc.get(), v, path)
  elseif kind == "literals" then
    local raw = nil
    if vname == "String" and type(v[1]) == "string" then
      raw = v[1]
    elseif vname == "Int" and is_bigint(v[1]) then
      raw = normalize_num(K.Number(v[1]))
    end
    local rvals = desc.runtime_values or desc.values
    if raw ~= nil then
      for i = 1, #desc.values do
        if desc.values[i] == raw then
          return K.ok(rvals[i])
        end
      end
    end
    local shown = {}
    for i = 1, #desc.values do
      shown[i] = K.jsonStringify(desc.values[i])
    end
    return schema_err(path, "expected one of " .. concat(shown, ", "))
  elseif kind == "enum-tags" then
    local names = {}
    for i = 1, #desc.pairs do
      names[i] = desc.pairs[i][1]
    end
    local msg = "expected one of " .. concat(names, ", ")
    if vname ~= "Constructor" or type(v[2]) ~= "string" or type(v[3]) ~= "table" or #v[3] ~= 0 then
      return schema_err(path, msg)
    end
    for i = 1, #desc.pairs do
      if desc.pairs[i][1] == v[2] then
        return K.ok(desc.pairs[i][2])
      end
    end
    return schema_err(path, msg)
  elseif kind == "refined" then
    local r = decode_fln_node(desc.base, v, path)
    if is_err(r) then
      return r
    end
    local checked = schema.value(r[1], path)
    return is_err(checked) and checked or K.ok(r[1])
  end
  return schema_err(path, "schema has no canonical FLN form")
end

local FLN_ENC_SUFFIX = {
  int = nil,
  int8 = "I8",
  int16 = "I16",
  uint8 = "U8",
  uint16 = "U16",
  uint32 = "U32",
}

local function encode_fln_node(schema, v, path)
  local desc = schema.desc
  if desc == nil then
    return schema_err(path, "schema has no canonical FLN form")
  end
  local kind = desc.kind
  if kind == "unit" then
    return v == true and K.ok(K.fln_Unit) or schema_err(path, "expected ()")
  elseif kind == "bool" then
    return type(v) == "boolean" and K.ok(K.fln_Bool(v)) or schema_err(path, "expected a boolean")
  elseif kind == "string" then
    return type(v) == "string" and K.ok(K.fln_String(v)) or schema_err(path, "expected a string")
  elseif kind == "int" or kind == "int8" or kind == "int16" or kind == "uint8" or kind == "uint16" or kind == "uint32" then
    if type(v) ~= "number" or not is_integer_num(v) then
      return schema_err(path, "expected " .. FLN_BOUNDS[kind][1])
    end
    return K.ok(K.fln_Int(K.big_of_int(v))(fln_suffix_opt(FLN_ENC_SUFFIX[kind])))
  elseif kind == "int64" then
    return is_bigint(v) and K.ok(K.fln_Int(v)(fln_suffix_opt("I64"))) or schema_err(path, "expected an Int64")
  elseif kind == "uint64" then
    return is_bigint(v) and K.ok(K.fln_Int(v)(fln_suffix_opt("U64"))) or schema_err(path, "expected a UInt64")
  elseif kind == "bigint" then
    return is_bigint(v) and K.ok(K.fln_BigInt(v)) or schema_err(path, "expected a BigInt")
  elseif kind == "number" then
    if type(v) ~= "number" then
      return schema_err(path, "expected a number")
    elseif not is_finite(v) then
      return schema_err(path, K.show_number(v) .. " has no FLN form")
    end
    return K.ok(K.fln_Float(v)(K.none))
  elseif kind == "float32" then
    if type(v) ~= "number" then
      return schema_err(path, "expected a Float32")
    end
    local f = K.toFloat32(v)
    if not is_finite(f) then
      return schema_err(path, K.show_number(f) .. " has no FLN form")
    end
    return K.ok(K.fln_Float(f)(fln_suffix_opt("F32")))
  elseif kind == "never" then
    return schema_err(path, "expected nothing (Never)")
  elseif kind == "unknown" then
    return K.ok(v)
  elseif kind == "opaque" then
    return schema_err(path, desc.reason)
  elseif kind == "list" then
    if not is_array_like(v) then
      return schema_err(path, "expected a list")
    end
    local out = {}
    for i = 1, #v do
      local r = encode_fln_node(desc.item, v[i], at_path(path, i - 1))
      if is_err(r) then
        return r
      end
      out[i] = r[1]
    end
    return K.ok(K.fln_List(out))
  elseif kind == "tuple" then
    local n = #desc.items
    if not is_array_like(v) or #v < n then
      return schema_err(path, "expected a tuple of " .. tostring(n))
    end
    local out = {}
    for i = 1, n do
      local r = encode_fln_node(desc.items[i], v[i], at_path(path, i - 1))
      if is_err(r) then
        return r
      end
      out[i] = r[1]
    end
    return K.ok(K.fln_Tuple(out))
  elseif kind == "option" then
    if is_none(v) then
      return K.ok(fln_make_ctor("None", {}))
    elseif is_some(v) then
      return map_ok(encode_fln_node(desc.item, v[1], path), function(inner)
        return fln_make_ctor("Some", { inner })
      end)
    end
    return schema_err(path, "expected an Option")
  elseif kind == "result" then
    if is_ok(v) then
      return map_ok(encode_fln_node(desc.value, v[1], at_path(path, "ok")), function(inner)
        return fln_make_ctor("Ok", { inner })
      end)
    elseif is_err(v) then
      return map_ok(encode_fln_node(desc.error, v[1], at_path(path, "err")), function(inner)
        return fln_make_ctor("Err", { inner })
      end)
    end
    return schema_err(path, "expected a Result")
  elseif kind == "record" then
    local count = #desc.fields
    if not is_object_like(v, count == 0) then
      return schema_err(path, "expected a record")
    end
    local out = {}
    for i = 1, count do
      local name, fschema = desc.fields[i][1], desc.fields[i][2]
      if not obj_has(v, name) then
        return schema_err(at_path(path, name), "a missing key")
      end
      local r = encode_fln_node(fschema, obj_get(v, name), at_path(path, name))
      if is_err(r) then
        return r
      end
      out[i] = { name, r[1] }
    end
    return K.ok(K.fln_Record(out))
  elseif kind == "adt" then
    if type(v) ~= "table" or type(v._tag) ~= "string" then
      return schema_err(path, "expected a variant")
    end
    local selected = nil
    for i = 1, #desc.cases do
      if desc.cases[i].tag == v._tag then
        selected = desc.cases[i]
        break
      end
    end
    if not selected then
      return schema_err(path, "expected a variant")
    end
    local args = {}
    for i = 1, #selected.fields do
      local r = encode_fln_node(selected.fields[i], v[i], at_path(path, "_" .. tostring(i - 1)))
      if is_err(r) then
        return r
      end
      args[i] = r[1]
    end
    return K.ok(fln_make_ctor(selected.name, args))
  elseif kind == "lazy" then
    return encode_fln_node(desc.get(), v, path)
  elseif kind == "literals" then
    local rvals = desc.runtime_values or desc.values
    for i = 1, #rvals do
      if K.equals(v, rvals[i]) then
        local w = desc.values[i]
        if type(w) == "string" then
          return K.ok(K.fln_String(w))
        elseif type(w) == "number" then
          return K.ok(K.fln_Int(K.big_of_int(w))(K.none))
        end
      end
    end
    return schema_err(path, "expected an enum literal")
  elseif kind == "enum-tags" then
    for i = 1, #desc.pairs do
      if K.equals(desc.pairs[i][2], v) then
        return K.ok(fln_make_ctor(desc.pairs[i][1], {}))
      end
    end
    return schema_err(path, "expected an enum value")
  elseif kind == "refined" then
    local checked = schema.value(v, path)
    if is_err(checked) then
      return checked
    end
    return encode_fln_node(desc.base, v, path)
  end
  return schema_err(path, "schema has no canonical FLN form")
end

function K.schemaJsonCodec(schema)
  return schema
end

function K.schemaFlnCodec(schema)
  return make_witness(
    "fln",
    function(input, path)
      return decode_fln_node(schema, input, path)
    end,
    function(value, path)
      return encode_fln_node(schema, value, path)
    end,
    schema.value
  )
end
