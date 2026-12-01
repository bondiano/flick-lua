-- The Lua primitive kernel: URI percent-encoding, `JsonPointer` (RFC 6901),
-- `JsonPatch` (RFC 6902 `add`, `remove`, `replace`), and `JsonSchema` pure
-- dialect conversions.
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k

local byte, char, find, gsub, match, sub =
  string.byte, string.char, string.find, string.gsub, string.match, string.sub
local concat, insert, remove, sort = table.concat, table.insert, table.remove, table.sort
local floor = math.floor
local error, pcall, rawequal, tonumber, tostring, type =
  error, pcall, rawequal, tonumber, tostring, type

local is_json_null = K.is_json_null
local json_array = K.json_array
local is_json_array = K.is_json_array
local json_object = K.json_object
local is_json_object = K.is_json_object
local json_put = K.json_put
local json_copy_object = K.json_copy_object
local json_without_key = K.json_without_key
local json_clone = K.json_clone
local hex_digit = K.hex_digit

-- URI percent-encoding helpers & `flick:JsonPointer` (RFC 6901).

local UPPER_HEX = "0123456789ABCDEF"

local function percent_encode(s, keep_byte)
  local utf8 = K.bytesEncodeUtf8(s)
  local out, n = {}, 0
  for i = 1, #utf8 do
    local c = byte(utf8, i)
    n = n + 1
    if keep_byte(c) then
      out[n] = char(c)
    else
      local hi = floor(c / 16) + 1
      local lo = (c % 16) + 1
      out[n] = "%" .. sub(UPPER_HEX, hi, hi) .. sub(UPPER_HEX, lo, lo)
    end
  end
  return concat(out)
end

local URI_KEEP = {}
do
  local safe = ";,/?:@&=+$-_.!~*'()#"
  for i = 1, #safe do
    URI_KEEP[byte(safe, i)] = true
  end
  for c = 48, 57 do
    URI_KEEP[c] = true
  end
  for c = 65, 90 do
    URI_KEEP[c] = true
  end
  for c = 97, 122 do
    URI_KEEP[c] = true
  end
end

local URI_COMP_KEEP = {}
do
  local safe = "-_.!~*'()"
  for i = 1, #safe do
    URI_COMP_KEEP[byte(safe, i)] = true
  end
  for c = 48, 57 do
    URI_COMP_KEEP[c] = true
  end
  for c = 65, 90 do
    URI_COMP_KEEP[c] = true
  end
  for c = 97, 122 do
    URI_COMP_KEEP[c] = true
  end
end

local function encode_uri(s)
  return percent_encode(s, function(c)
    return URI_KEEP[c] == true
  end)
end

local function encode_uri_component(s)
  return percent_encode(s, function(c)
    return URI_COMP_KEEP[c] == true
  end)
end
K.encode_uri_component = encode_uri_component

local function decode_uri_component(s)
  if not find(s, "%", 1, true) then
    return s, true
  end
  local out, n = {}, 0
  local i, len = 1, #s
  while i <= len do
    if byte(s, i) ~= 37 then
      local next_pct = find(s, "%", i, true)
      if not next_pct then
        n = n + 1
        out[n] = sub(s, i)
        break
      end
      n = n + 1
      out[n] = sub(s, i, next_pct - 1)
      i = next_pct
    else
      local run, rn = {}, 0
      while i <= len and byte(s, i) == 37 do
        if i + 2 > len then
          return "", false
        end
        local hi = hex_digit(s, i + 1)
        local lo = hex_digit(s, i + 2)
        if hi < 0 or lo < 0 then
          return "", false
        end
        rn = rn + 1
        run[rn] = char(hi * 16 + lo)
        i = i + 3
      end
      local raw_bytes = concat(run)
      local decoded = K.bytesDecodeUtf8(raw_bytes)
      if decoded == K.none then
        return "", false
      end
      n = n + 1
      out[n] = raw_bytes
    end
  end
  return concat(out), true
end
K.decode_uri_component = decode_uri_component

local function escape_token(token)
  return (gsub((gsub(token, "~", "~0")), "/", "~1"))
end

local function unescape_token(token)
  return (gsub((gsub(token, "~1", "/")), "~0", "~"))
end

local function has_invalid_tilde_escape(pointer)
  local len = #pointer
  local i = 1
  while i <= len do
    local at = find(pointer, "~", i, true)
    if not at then
      return false
    end
    local nxt = byte(pointer, at + 1)
    if nxt ~= 48 and nxt ~= 49 then
      return true
    end
    i = at + 2
  end
  return false
end

local function split_plain(s, sep)
  local sep_len = #sep
  if sep_len == 0 then
    local us = K.units(s)
    local out = {}
    for i = 1, #us do
      out[i] = K.from_units(us, i, i)
    end
    return out
  end
  local out, n, pos = {}, 0, 1
  while true do
    local at = find(s, sep, pos, true)
    if not at then
      n = n + 1
      out[n] = sub(s, pos)
      return out
    end
    n = n + 1
    out[n] = sub(s, pos, at - 1)
    pos = at + sep_len
  end
end
K.split_plain = split_plain

local function decode_uri_fragment(fragment)
  if fragment == "" or fragment == "#" then
    return "", true
  end
  if byte(fragment, 1) ~= 35 then
    return "", false
  end
  local encoded = sub(fragment, 2)
  if K.bytesEncodeUtf8(encoded) ~= encoded then
    return "", false
  end
  local reencoded = gsub((gsub(encode_uri(encoded), "%%25", "%%")), "#", "%%23")
  if reencoded ~= encoded then
    return "", false
  end
  local pointer, ok = decode_uri_component(encoded)
  if not ok or byte(pointer, 1) ~= 47 or has_invalid_tilde_escape(pointer) then
    return "", false
  end
  return pointer, true
end

local JsonPointer = {}
K.JsonPointer = JsonPointer

function JsonPointer.escapeToken(token)
  return escape_token(token)
end

function JsonPointer.unescapeToken(token)
  return unescape_token(token)
end

function JsonPointer.parseUriFragment(fragment)
  local pointer, ok = decode_uri_fragment(fragment)
  if not ok then
    return K.none
  end
  if pointer == "" then
    return K.some({})
  end
  local parts = split_plain(sub(pointer, 2), "/")
  for i = 1, #parts do
    parts[i] = unescape_token(parts[i])
  end
  return K.some(parts)
end

function JsonPointer.formatUriFragment(tokens)
  local out = { "#" }
  for i = 1, #tokens do
    out[i + 1] = "/" .. gsub(encode_uri(escape_token(tokens[i])), "#", "%%23")
  end
  return concat(out)
end

-- `flick:JsonPatch` (RFC 6902 `add`, `remove`, `replace`).

local function json_patch_get(old, new, path, out)
  if is_json_array(old) then
    if is_json_array(new) then
      local lo, ln = #old, #new
      local shared = lo < ln and lo or ln
      for i = 1, shared do
        json_patch_get(old[i], new[i], path .. "/" .. tostring(i - 1), out)
      end
      for i = lo, ln + 1, -1 do
        out[#out + 1] = { op = "remove", path = path .. "/" .. tostring(i - 1) }
      end
      for i = lo + 1, ln do
        out[#out + 1] = { op = "add", path = path .. "/" .. tostring(i - 1), value = new[i] }
      end
      return
    end
  elseif is_json_object(old) then
    if is_json_object(new) then
      if rawequal(old, new) then
        return
      end
      local seen, all = {}, {}
      for i = 1, #old.keys do
        local k = old.keys[i]
        seen[k] = true
        all[#all + 1] = k
      end
      for i = 1, #new.keys do
        local k = new.keys[i]
        if not seen[k] then
          seen[k] = true
          all[#all + 1] = k
        end
      end
      sort(all, function(a, b)
        return K.compare_strings(a, b) < 0
      end)
      for i = 1, #all do
        local k = all[i]
        local at = path .. "/" .. escape_token(k)
        local ov, nv = old.vals[k], new.vals[k]
        if ov ~= nil and nv ~= nil then
          json_patch_get(ov, nv, at, out)
        elseif nv ~= nil then
          out[#out + 1] = { op = "add", path = at, value = nv }
        else
          out[#out + 1] = { op = "remove", path = at }
        end
      end
      return
    end
  elseif type(old) == "number" and type(new) == "number" then
    if (old == new and (old ~= 0 or (1 / old < 0) == (1 / new < 0))) or (old ~= old and new ~= new) then
      return
    end
  elseif (type(old) == "string" or type(old) == "boolean") and old == new then
    return
  elseif is_json_null(old) and is_json_null(new) then
    return
  end
  out[#out + 1] = { op = "replace", path = path, value = new }
end
K.json_patch_get_raw = json_patch_get

local PATCH_ERR_TAG = {}

local function patch_fail(msg)
  error({ [PATCH_ERR_TAG] = msg }, 0)
end

local function parse_patch_array_index(token)
  if token == "0" then
    return 0
  end
  local n = #token
  if n >= 1 then
    local first = byte(token, 1)
    if first >= 49 and first <= 57 then
      local digits_only = true
      for i = 2, n do
        local c = byte(token, i)
        if c < 48 or c > 57 then
          digits_only = false
          break
        end
      end
      if digits_only then
        return tonumber(token) or (1 / 0)
      end
    end
  end
  patch_fail('Invalid array index: "' .. token .. '"')
end

local function apply_patch_op(doc, op)
  local action = op.op
  local path = op.path
  if path == "" then
    if action == "remove" then
      patch_fail("Unsupported operation at the root")
    end
    return json_clone(op.value)
  end
  if byte(path, 1) ~= 47 then
    patch_fail('Invalid JSON Pointer, it must start with "/": ' .. K.jsonStringify(path))
  end
  if has_invalid_tilde_escape(path) then
    patch_fail("Invalid JSON Pointer escape: " .. K.jsonStringify(path))
  end
  local segments = split_plain(sub(path, 2), "/")
  for i = 1, #segments do
    segments[i] = unescape_token(segments[i])
  end
  local function not_found()
    patch_fail('Cannot ' .. action .. ' at "' .. path .. '" (parent not found or not a container).')
  end
  local stack_containers, stack_keys, depth = {}, {}, 0
  local cur = doc
  for i = 1, #segments - 1 do
    local seg = segments[i]
    if is_json_array(cur) then
      local idx = parse_patch_array_index(seg)
      if idx >= #cur then
        not_found()
      end
      depth = depth + 1
      stack_containers[depth] = cur
      stack_keys[depth] = idx + 1
      cur = cur[idx + 1]
    elseif is_json_object(cur) then
      local nxt = cur.vals[seg]
      if nxt == nil then
        not_found()
      end
      depth = depth + 1
      stack_containers[depth] = cur
      stack_keys[depth] = seg
      cur = nxt
    else
      not_found()
    end
  end
  local last = segments[#segments]
  local updated
  if is_json_array(cur) then
    if last == "-" and action ~= "add" then
      patch_fail('"-" is not valid for ' .. action .. ' at "' .. path .. '".')
    end
    local idx = last == "-" and #cur or parse_patch_array_index(last)
    local limit = action == "add" and #cur or (#cur - 1)
    if idx > limit then
      patch_fail('Array index out of bounds at "' .. path .. '".')
    end
    local out = {}
    for i = 1, #cur do
      out[i] = cur[i]
    end
    if action == "add" then
      insert(out, idx + 1, json_clone(op.value))
    elseif action == "remove" then
      remove(out, idx + 1)
    else
      out[idx + 1] = json_clone(op.value)
    end
    updated = json_array(out)
  elseif is_json_object(cur) then
    if action ~= "add" and cur.vals[last] == nil then
      patch_fail('Property "' .. last .. '" does not exist at "' .. path .. '".')
    end
    if action == "remove" then
      updated = json_without_key(cur, last)
    else
      updated = json_put(json_copy_object(cur), last, json_clone(op.value))
    end
  else
    not_found()
  end
  for d = depth, 1, -1 do
    local parent = stack_containers[d]
    local key = stack_keys[d]
    if is_json_array(parent) then
      local out = {}
      for i = 1, #parent do
        out[i] = parent[i]
      end
      out[key] = updated
      updated = json_array(out)
    else
      updated = json_put(json_copy_object(parent), key, updated)
    end
  end
  return updated
end

local function try_apply_patch(ops, doc)
  local ok, res = pcall(function()
    local cur = doc
    for i = 1, #ops do
      cur = apply_patch_op(cur, ops[i])
    end
    return cur
  end)
  if ok then
    return res, nil
  end
  if type(res) == "table" and res[PATCH_ERR_TAG] ~= nil then
    return nil, res[PATCH_ERR_TAG]
  end
  error(res, 0)
end
K.try_apply_patch = try_apply_patch

local JsonPatch = {}
K.JsonPatch = JsonPatch

function JsonPatch.flickGet(old, new)
  local ops = {}
  json_patch_get(old, new, "", ops)
  local out = {}
  for i = 1, #ops do
    local op = ops[i]
    if op.op == "remove" then
      out[i] = K.patch_remove(op.path)
    elseif op.op == "add" then
      out[i] = K.patch_add(op.path)(op.value)
    else
      out[i] = K.patch_replace(op.path)(op.value)
    end
  end
  return out
end

local function tag_prefix(tag)
  return type(tag) == "string" and (match(tag, "^([^#]*)#") or tag) or ""
end

function JsonPatch.flickApply(patch, doc)
  local ops = {}
  for i = 1, #patch do
    local item = patch[i]
    local name = tag_prefix(item._tag)
    if name == "Remove" then
      ops[i] = { op = "remove", path = item[1] }
    elseif name == "Add" then
      ops[i] = { op = "add", path = item[1], value = item[2] }
    else
      ops[i] = { op = "replace", path = item[1], value = item[2] }
    end
  end
  local updated, failure = try_apply_patch(ops, doc)
  if failure ~= nil then
    local perr = K.patch_error and K.patch_error(failure) or { _tag = "PatchError", [1] = failure }
    return K.err(perr)
  end
  return K.ok(updated)
end

-- `flick:JsonSchema` pure dialect conversions.

local JsonSchema = {}
K.JsonSchema = JsonSchema

JsonSchema.META_SCHEMA_URI_DRAFT_04 = "http://json-schema.org/draft-04/schema#"
JsonSchema.META_SCHEMA_URI_DRAFT_07 = "http://json-schema.org/draft-07/schema#"
JsonSchema.META_SCHEMA_URI_DRAFT_2020_12 = "https://json-schema.org/draft/2020-12/schema"

local function as_defs(v)
  if is_json_object(v) then
    return v
  end
  return json_object()
end

local function rewrite_refs(v, from_prefix, to_prefix)
  if is_json_array(v) then
    local out = {}
    for i = 1, #v do
      out[i] = rewrite_refs(v[i], from_prefix, to_prefix)
    end
    return json_array(out)
  elseif not is_json_object(v) then
    return v
  end
  local out = json_object()
  local flen = #from_prefix
  for i = 1, #v.keys do
    local k = v.keys[i]
    local item = v.vals[k]
    if k == "$ref" and type(item) == "string" and sub(item, 1, flen) == from_prefix then
      json_put(out, k, to_prefix .. sub(item, flen + 1))
    else
      json_put(out, k, rewrite_refs(item, from_prefix, to_prefix))
    end
  end
  return out
end

local function convert_openapi_nullable(v)
  if is_json_array(v) then
    local out = {}
    for i = 1, #v do
      out[i] = convert_openapi_nullable(v[i])
    end
    return json_array(out)
  elseif not is_json_object(v) then
    return v
  end
  local stripped = json_without_key(v, "nullable")
  local ty = stripped.vals["type"]
  if v.vals["nullable"] == true and type(ty) == "string" then
    local out = json_copy_object(stripped)
    json_put(out, "type", json_array({ ty, "null" }))
    return out
  end
  local out = json_object()
  for i = 1, #stripped.keys do
    local k = stripped.keys[i]
    json_put(out, k, convert_openapi_nullable(stripped.vals[k]))
  end
  return out
end

function JsonSchema.flickFromSchemaDraft07(schema)
  local source = as_defs(schema)
  return {
    dialect = "draft-2020-12",
    root = rewrite_refs(json_without_key(source, "definitions"), "#/definitions/", "#/$defs/"),
    definitions = as_defs(rewrite_refs(source.vals["definitions"], "#/definitions/", "#/$defs/")),
  }
end

function JsonSchema.flickFromSchemaDraft2020_12(schema)
  local source = as_defs(schema)
  return {
    dialect = "draft-2020-12",
    root = json_without_key(source, "$defs"),
    definitions = as_defs(source.vals["$defs"]),
  }
end

function JsonSchema.flickFromSchemaOpenApi3_1(schema)
  return {
    dialect = "draft-2020-12",
    root = schema,
    definitions = json_object(),
  }
end

function JsonSchema.flickFromSchemaOpenApi3_0(schema)
  return {
    dialect = "draft-2020-12",
    root = convert_openapi_nullable(schema),
    definitions = json_object(),
  }
end

local function to_legacy_draft(document, dialect, meta_uri)
  if document.dialect ~= "draft-2020-12" then
    K.defect("expected a draft-2020-12 document, got " .. tostring(document.dialect))
  end
  local converted = rewrite_refs(document.root, "#/$defs/", "#/definitions/")
  local root = converted
  if is_json_object(converted) and type(converted.vals["$schema"]) == "string" then
    root = json_copy_object(converted)
    json_put(root, "$schema", meta_uri)
  end
  return {
    dialect = dialect,
    root = root,
    definitions = as_defs(rewrite_refs(document.definitions, "#/$defs/", "#/definitions/")),
  }
end

function JsonSchema.flickToDocumentDraft07(document)
  return to_legacy_draft(document, "draft-07", JsonSchema.META_SCHEMA_URI_DRAFT_07)
end

function JsonSchema.flickToDocumentDraft04(document)
  return to_legacy_draft(document, "draft-04", JsonSchema.META_SCHEMA_URI_DRAFT_04)
end

function JsonSchema.toMultiDocumentOpenApi3_1(document)
  local schemas = {}
  for i = 1, #document.schemas do
    schemas[i] = rewrite_refs(document.schemas[i], "#/$defs/", "#/components/schemas/")
  end
  return {
    dialect = "openapi-3.1",
    schemas = schemas,
    definitions = as_defs(rewrite_refs(document.definitions, "#/$defs/", "#/components/schemas/")),
  }
end
