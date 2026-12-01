-- The Lua primitive kernel: `Codec.string_tree`, annotations, `flip`,
-- `to_schema`, `wire_schema`, decode/encode fallbacks, XML encoder, and
-- `Differ` (`Schema.toDifferJsonPatch`).
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k
local Schema = K.Schema
local Differ = K.Differ
local SC = K.sc

local find, gsub, lower, rep = string.find, string.gsub, string.lower, string.rep
local concat, sort = table.concat, table.sort
local tostring, type = tostring, type

local JSON_NULL = K.json_null
local is_json_null = K.is_json_null
local json_array = K.json_array
local is_json_array = K.is_json_array
local json_object = K.json_object
local is_json_object = K.is_json_object
local json_put = K.json_put
local json_object_of = K.json_object_of
local schema_err = K.schema_err

local is_ok = SC.is_ok
local is_err = SC.is_err
local is_some = SC.is_some
local is_array_like = SC.is_array_like
local is_object_like = SC.is_object_like
local obj_has = SC.obj_has
local obj_get = SC.obj_get
local obj_keys = SC.obj_keys
local at_path = SC.at_path
local mismatch = SC.mismatch
local make_witness = SC.make_witness
local is_digit_string = SC.is_digit_string
local check_int32 = SC.check_int32
local rooted_result = SC.rooted_result

-- `Codec.string_tree` (`Schema.flickStringTree`).

local function decode_string_tree(s, input, path)
  local desc = s.desc
  if desc == nil then
    return schema_err(path, "unsupported string_tree schema")
  end
  local kind = desc.kind
  if kind == "lazy" then
    return decode_string_tree(desc.get(), input, path)
  elseif kind == "refined" then
    local r = decode_string_tree(desc.base, input, path)
    if is_err(r) then
      return r
    end
    return s.value(r[1], path)
  elseif kind == "string" then
    return type(input) == "string" and K.ok(input) or mismatch(path, "a string", input)
  elseif kind == "bool" then
    if input == "true" or input == "false" then
      return K.ok(input == "true")
    end
    return mismatch(path, "Union", input)
  elseif kind == "bigint" then
    if type(input) ~= "string" then
      return mismatch(path, "a string", input)
    elseif not is_digit_string(input) then
      return mismatch(path, "a string representing a bigint", input)
    end
    return K.ok(K.big_parse(input))
  elseif kind == "number" or kind == "int" then
    if type(input) ~= "string" then
      return mismatch(path, "Union", input)
    end
    local n = nil
    if input == "NaN" then
      n = 0 / 0
    elseif input == "Infinity" then
      n = 1 / 0
    elseif input == "-Infinity" then
      n = -1 / 0
    else
      local opt = K.stringToNumber(input)
      if is_some(opt) and K.trim(input) == input then
        n = opt[1]
      end
    end
    if n == nil then
      return schema_err(path, "expected a string representing a finite number")
    end
    if kind == "int" then
      return check_int32(n, path)
    end
    return K.ok(n)
  elseif kind == "list" then
    if not is_array_like(input) then
      return mismatch(path, "a list", input)
    end
    local out = {}
    for i = 1, #input do
      local r = decode_string_tree(desc.item, input[i], at_path(path, i - 1))
      if is_err(r) then
        return r
      end
      out[i] = r[1]
    end
    return K.ok(out)
  elseif kind == "tuple" then
    local n = #desc.items
    if not is_array_like(input) then
      return mismatch(path, "a tuple of " .. tostring(n), input)
    end
    local out = {}
    for i = 1, n do
      if i > #input then
        return schema_err(at_path(path, i - 1), "a missing key")
      end
      local r = decode_string_tree(desc.items[i], input[i], at_path(path, i - 1))
      if is_err(r) then
        return r
      end
      out[i] = r[1]
    end
    if #input > n then
      return schema_err(at_path(path, n), "an unknown key")
    end
    return K.ok(out)
  elseif kind == "record" then
    local count = #desc.fields
    if not is_object_like(input, count == 0) then
      return mismatch(path, "a record", input)
    end
    local out, known = {}, {}
    for i = 1, count do
      local name, fschema = desc.fields[i][1], desc.fields[i][2]
      known[name] = true
      if not obj_has(input, name) then
        return schema_err(at_path(path, name), "a missing key")
      end
      local r = decode_string_tree(fschema, obj_get(input, name), at_path(path, name))
      if is_err(r) then
        return r
      end
      out[name] = r[1]
    end
    local keys = obj_keys(input)
    for i = 1, #keys do
      if not known[keys[i]] then
        return schema_err(at_path(path, keys[i]), "an unknown key")
      end
    end
    return K.ok(out)
  end
  return schema_err(path, "unsupported string_tree schema")
end

local function encode_string_tree(s, v, path)
  local desc = s.desc
  if desc == nil then
    return schema_err(path, "unsupported string_tree schema")
  end
  local kind = desc.kind
  if kind == "lazy" then
    return encode_string_tree(desc.get(), v, path)
  elseif kind == "refined" then
    return encode_string_tree(desc.base, v, path)
  elseif kind == "string" then
    return K.ok(v)
  elseif kind == "number" or kind == "int" then
    return K.ok(v == 0 and "0" or K.show_number(v))
  elseif kind == "bool" then
    return K.ok(v and "true" or "false")
  elseif kind == "bigint" then
    return K.ok(K.big_decimal(v))
  elseif kind == "list" then
    local out = {}
    for i = 1, #v do
      local r = encode_string_tree(desc.item, v[i], at_path(path, i - 1))
      if is_err(r) then
        return r
      end
      out[i] = r[1]
    end
    return K.ok(json_array(out))
  elseif kind == "tuple" then
    local out = {}
    for i = 1, #desc.items do
      local r = encode_string_tree(desc.items[i], v[i], at_path(path, i - 1))
      if is_err(r) then
        return r
      end
      out[i] = r[1]
    end
    return K.ok(json_array(out))
  elseif kind == "record" then
    local out = json_object()
    for i = 1, #desc.fields do
      local name, fschema = desc.fields[i][1], desc.fields[i][2]
      local r = encode_string_tree(fschema, obj_get(v, name), at_path(path, name))
      if is_err(r) then
        return r
      end
      json_put(out, name, r[1])
    end
    return K.ok(out)
  end
  return schema_err(path, "unsupported string_tree schema")
end

function Schema.flickStringTree(s)
  return make_witness(
    "string-tree",
    function(input, path)
      return decode_string_tree(s, input, path)
    end,
    function(value, path)
      return encode_string_tree(s, value, path)
    end,
    nil,
    { kind = "opaque", reason = "a fallible transformation has no JSON Schema form" }
  )
end

-- Annotations, `flip`, `to_schema`, `wire_schema`, fallbacks, XML encoder, and `Differ`.

function Schema.flickAnnotate(annotations, codec)
  local prev = codec.annotations or { title = K.none, description = K.none }
  local title = is_some(annotations.title) and annotations.title or prev.title
  local desc = is_some(annotations.description) and annotations.description or prev.description
  local wrapped = make_witness(codec.kind, codec.decodeAt, codec.encodeAt, codec.value, codec.desc)
  wrapped.annotations = { title = title, description = desc }
  wrapped.gen = codec.gen
  wrapped.block_meta = codec.block_meta
  wrapped.entry_meta = codec.entry_meta
  return wrapped
end

function Schema.flickResolveAnnotations(codec)
  return (type(codec) == "table" and codec.annotations) or { title = K.none, description = K.none }
end

function Schema.flip(codec)
  if type(codec) == "table" and codec.flipped_from ~= nil then
    return codec.flipped_from
  end
  local w = make_witness(
    "flipped",
    codec.encodeAt,
    codec.decodeAt,
    nil,
    { kind = "opaque", reason = "unsupported codec" }
  )
  w.flipped_from = codec
  return w
end

function Schema.flickToType(codec)
  return codec
end

function Schema.flickToEncoded(codec)
  local check = function(v, path)
    local r = codec.decodeAt(v, path)
    if is_err(r) then
      return r
    end
    return K.ok(v)
  end
  return make_witness("wire-schema", check, check, check, codec.desc)
end

function Schema.flickCatchDecoding(handler, codec)
  return make_witness(
    "catch-decoding",
    function(input, path)
      local r = codec.decodeAt(input, path)
      if is_ok(r) then
        return r
      end
      return rooted_result(handler(r[1]), path)
    end,
    codec.encodeAt,
    codec.value,
    { kind = "transform", from = codec, refusal = "a decoding fallback accepts input the wire schema does not state" }
  )
end

function Schema.flickCatchEncoding(handler, codec)
  return make_witness(
    "catch-encoding",
    codec.decodeAt,
    function(value, path)
      local r = codec.encodeAt(value, path)
      if is_ok(r) then
        return r
      end
      return rooted_result(handler(r[1]), path)
    end,
    codec.value,
    codec.desc
  )
end

local function xml_safe_name(name)
  local safe = name
  if not find(safe, "^[A-Za-z_]") then
    safe = "_" .. safe
  end
  safe = gsub(safe, "[^A-Za-z0-9._-]", "_")
  if find(lower(safe), "^xml") then
    safe = "_" .. safe
  end
  return safe
end

local function xml_escape_text(s)
  return (gsub((gsub((gsub(s, "&", "&amp;")), "<", "&lt;")), ">", "&gt;"))
end

local function xml_escape_attr(s)
  return (gsub((gsub((gsub((gsub(s, "&", "&amp;")), '"', "&quot;")), "<", "&lt;")), ">", "&gt;"))
end

local function xml_write_node(lines, name, node, depth, original)
  local safe = xml_safe_name(name)
  local attrs = ""
  if safe ~= name or (original ~= "" and original ~= name) then
    local orig = original ~= "" and original or name
    attrs = ' data-name="' .. xml_escape_attr(orig) .. '"'
  end
  local indent = rep("  ", depth)
  if is_json_null(node) then
    lines[#lines + 1] = indent .. "<" .. safe .. attrs .. "/>"
  elseif is_json_array(node) then
    if #node == 0 then
      lines[#lines + 1] = indent .. "<" .. safe .. attrs .. "/>"
      return
    end
    lines[#lines + 1] = indent .. "<" .. safe .. attrs .. ">"
    for i = 1, #node do
      xml_write_node(lines, "item", node[i], depth + 1, "")
    end
    lines[#lines + 1] = indent .. "</" .. safe .. ">"
  elseif is_json_object(node) then
    if #node.keys == 0 then
      lines[#lines + 1] = indent .. "<" .. safe .. attrs .. "/>"
      return
    end
    lines[#lines + 1] = indent .. "<" .. safe .. attrs .. ">"
    local sorted_k = {}
    for i = 1, #node.keys do
      sorted_k[i] = node.keys[i]
    end
    sort(sorted_k, function(a, b)
      return K.compare_strings(a, b) < 0
    end)
    for i = 1, #sorted_k do
      local k = sorted_k[i]
      xml_write_node(lines, xml_safe_name(k), node.vals[k], depth + 1, k)
    end
    lines[#lines + 1] = indent .. "</" .. safe .. ">"
  else
    local text = type(node) == "string" and node
      or type(node) == "boolean" and (node and "true" or "false")
      or type(node) == "number" and (node == 0 and "0" or K.show_number(node))
      or tostring(node)
    lines[#lines + 1] = indent .. "<" .. safe .. attrs .. ">" .. xml_escape_text(text) .. "</" .. safe .. ">"
  end
end

function Schema.flickToEncoderXml(codec, value)
  local enc = K.codecEncodeResult(codec, value)
  if is_err(enc) then
    K.rt_fail(enc[1])
  end
  local root = "root"
  local ann = type(codec) == "table" and codec.annotations or nil
  if ann ~= nil and is_some(ann.title) then
    root = ann.title[1]
  end
  local lines = {}
  xml_write_node(lines, root, enc[1], 0, "")
  return concat(lines, "\n")
end

local function format_schema_issues(err_val)
  local issues = err_val[1]
  local parts = {}
  for i = 1, #issues do
    parts[i] = issues[i].path .. ": " .. issues[i].message
  end
  return concat(parts, "; ")
end

function Schema.toDifferJsonPatch(codec)
  local function must_encode(v)
    local r = K.codecEncodeResult(codec, v)
    if is_err(r) then
      K.defect(format_schema_issues(r[1]))
    end
    return r[1]
  end
  return {
    empty = json_array({}),
    diff = function(old_v, new_v)
      local ops = {}
      K.json_patch_get_raw(must_encode(old_v), must_encode(new_v), "", ops)
      local out = {}
      for i = 1, #ops do
        local op = ops[i]
        if op.op == "remove" then
          out[i] = json_object_of("op", "remove", "path", op.path)
        else
          out[i] = json_object_of("op", op.op, "path", op.path, "value", op.value)
        end
      end
      return json_array(out)
    end,
    combine = function(first, second)
      return json_array(K.list_concat(first, second))
    end,
    patch = function(old_v, patch_json)
      if not is_array_like(patch_json) then
        K.defect("expected JSON Patch array")
      end
      if #patch_json == 0 then
        return old_v
      end
      local ops = {}
      for i = 1, #patch_json do
        local item = patch_json[i]
        if not is_json_object(item) then
          K.defect("expected JSON Patch operation object")
        end
        local op_name = item.vals["op"]
        local op_path = item.vals["path"]
        local op_val = item.vals["value"]
        if op_val == nil then
          op_val = JSON_NULL
        end
        ops[i] = { op = op_name, path = op_path, value = op_val }
      end
      local patched, failure = K.try_apply_patch(ops, must_encode(old_v))
      if failure ~= nil then
        K.defect("Error: " .. failure)
      end
      local dec = K.codecDecodeResult(codec, patched)
      if is_err(dec) then
        K.defect(format_schema_issues(dec[1]))
      end
      return dec[1]
    end,
  }
end

function Differ.flickEmpty(d)
  return d.empty
end

function Differ.flickDiff(old_v, new_v, d)
  return d.diff(old_v, new_v)
end

function Differ.flickCombine(first, second, d)
  return d.combine(first, second)
end

function Differ.flickPatch(old_v, patch_v, d)
  return d.patch(old_v, patch_v)
end
