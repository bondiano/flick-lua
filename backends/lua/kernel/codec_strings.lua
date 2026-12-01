-- The Lua primitive kernel: `flick:Schema` string, number-string, base64,
-- base64url, hex, URI component, JSON-in-string, split, `Natural`, `Port`,
-- and `Char` codecs.
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k
local Schema = K.Schema
local SC = K.sc

local byte, char, find, gsub, lower, sub, upper =
  string.byte, string.char, string.find, string.gsub, string.lower, string.sub, string.upper
local concat = table.concat
local floor = math.floor
local type = type

local json_object = K.json_object
local json_put = K.json_put
local json_object_of = K.json_object_of
local schema_err = K.schema_err

local is_err = SC.is_err
local is_some = SC.is_some
local is_finite = SC.is_finite
local is_integer_num = SC.is_integer_num
local is_array_like = SC.is_array_like
local at_path = SC.at_path
local mismatch = SC.mismatch
local normalize_num = SC.normalize_num
local make_witness = SC.make_witness

-- String, number-string, base64, hex, URI, and split codecs.

local function ascii_case_codec(name, to_fn, back_fn)
  return make_witness(
    name,
    function(v, path)
      if type(v) ~= "string" then
        return mismatch(path, "a string", v)
      end
      return K.ok(to_fn(v))
    end,
    function(v, path)
      if type(v) ~= "string" then
        return mismatch(path, "a string", v)
      end
      return K.ok(back_fn(v))
    end,
    nil,
    { kind = "string" }
  )
end

local function snake_to_camel(s)
  return (gsub(s, "_+([a-zA-Z0-9])", function(c)
    return upper(c)
  end))
end

local function camel_to_snake(s)
  local step1 = gsub(s, "([A-Z]+)([A-Z][a-z])", "%1_%2")
  local step2 = gsub(step1, "([a-z0-9])([A-Z])", "%1_%2")
  return lower(step2)
end

Schema.Trim = make_witness(
  "trim",
  function(v, path)
    if type(v) ~= "string" then
      return mismatch(path, "a string that will be decoded as a trimmed string", v)
    end
    return K.ok(K.trim(v))
  end,
  function(v, path)
    if type(v) ~= "string" then
      return mismatch(path, "a string", v)
    end
    if K.trim(v) ~= v then
      return schema_err(path, "expected a trimmed string, got string")
    end
    return K.ok(v)
  end,
  nil,
  { kind = "transform", from = K.schemaString, refusal = "a fallible transformation has no JSON Schema form" }
)

Schema.flickToLowerCase = ascii_case_codec("to-lower", lower, function(s) return s end)
Schema.flickToUpperCase = ascii_case_codec("to-upper", upper, function(s) return s end)
Schema.flickCapitalize = ascii_case_codec("capitalize", function(s)
  return #s == 0 and "" or (upper(sub(s, 1, 1)) .. sub(s, 2))
end, function(s) return s end)
Schema.flickUncapitalize = ascii_case_codec("uncapitalize", function(s)
  return #s == 0 and "" or (lower(sub(s, 1, 1)) .. sub(s, 2))
end, function(s) return s end)
Schema.flickSnakeToCamel = ascii_case_codec("snake-to-camel", snake_to_camel, camel_to_snake)

local function js_number_of_string(s)
  local opt = K.stringToNumber(s)
  if is_some(opt) then
    return opt[1]
  end
  if K.trim(s) == "" then
    return 0
  end
  return 0 / 0
end

Schema.NumberFromString = make_witness(
  "number-from-string",
  function(v, path)
    if type(v) ~= "string" then
      return mismatch(path, "a string that will be decoded as a number", v)
    end
    return K.ok(js_number_of_string(v))
  end,
  function(v, path)
    if type(v) ~= "number" then
      return mismatch(path, "a number", v)
    end
    return K.ok(v == 0 and "0" or K.show_number(v))
  end,
  nil,
  { kind = "string" }
)

Schema.flickFiniteFromString = make_witness(
  "finite-from-string",
  function(v, path)
    if type(v) ~= "string" then
      return mismatch(path, "a string that will be decoded as a finite number", v)
    end
    local n = js_number_of_string(v)
    return is_finite(n) and K.ok(n) or schema_err(path, "expected a finite number, got " .. K.show_number(n))
  end,
  function(v, path)
    if type(v) ~= "number" or not is_finite(v) then
      return schema_err(path, "expected a finite number")
    end
    return K.ok(v == 0 and "0" or K.show_number(v))
  end,
  nil,
  { kind = "transform", from = K.schemaString, refusal = "a fallible transformation has no JSON Schema form" }
)

Schema.BooleanFromBit = make_witness(
  "bool-from-bit",
  function(v, path)
    if v == 0 then
      return K.ok(false)
    elseif v == 1 then
      return K.ok(true)
    end
    return mismatch(path, "Union", v)
  end,
  function(v, path)
    if type(v) ~= "boolean" then
      return mismatch(path, "a boolean", v)
    end
    return K.ok(v and 1 or 0)
  end,
  nil,
  { kind = "literals", values = { 0, 1 }, union = true }
)

local STD_B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
local STD_B64_ENC, STD_B64_DEC = {}, {}
for i = 0, 63 do
  local c = sub(STD_B64, i + 1, i + 1)
  STD_B64_ENC[i] = c
  STD_B64_DEC[byte(c)] = i
end

local function encode_base64_std(b)
  local out, n, k = {}, #b, 0
  for i = 1, n, 3 do
    local b1, b2, b3 = byte(b, i, i + 2)
    out[k + 1] = STD_B64_ENC[floor(b1 / 4)]
    if b3 then
      out[k + 2] = STD_B64_ENC[(b1 % 4) * 16 + floor(b2 / 16)]
      out[k + 3] = STD_B64_ENC[(b2 % 16) * 4 + floor(b3 / 64)]
      out[k + 4] = STD_B64_ENC[b3 % 64]
    elseif b2 then
      out[k + 2] = STD_B64_ENC[(b1 % 4) * 16 + floor(b2 / 16)]
      out[k + 3] = STD_B64_ENC[(b2 % 16) * 4]
      out[k + 4] = "="
    else
      out[k + 2] = STD_B64_ENC[(b1 % 4) * 16]
      out[k + 3] = "="
      out[k + 4] = "="
    end
    k = k + 4
  end
  return concat(out)
end

local function decode_base64_std(s)
  local clean = gsub(s, "[\r\n]", "")
  local len = #clean
  if len == 0 then
    return "", true
  end
  if len % 4 ~= 0 then
    return "", false
  end
  local pad = 0
  if byte(clean, len) == 61 then
    pad = 1
    if byte(clean, len - 1) == 61 then
      pad = 2
    end
  end
  local body = len - pad
  local out, k = {}, 0
  for i = 1, body - 3, 4 do
    local v1, v2, v3, v4 =
      STD_B64_DEC[byte(clean, i)],
      STD_B64_DEC[byte(clean, i + 1)],
      STD_B64_DEC[byte(clean, i + 2)],
      STD_B64_DEC[byte(clean, i + 3)]
    if not (v1 and v2 and v3 and v4) then
      return "", false
    end
    k = k + 1
    out[k] = char(v1 * 4 + floor(v2 / 16), (v2 % 16) * 16 + floor(v3 / 4), (v3 % 4) * 64 + v4)
  end
  if pad == 2 then
    local v1, v2 = STD_B64_DEC[byte(clean, body - 1)], STD_B64_DEC[byte(clean, body)]
    if not (v1 and v2) or (v2 % 16) ~= 0 then
      return "", false
    end
    out[k + 1] = char(v1 * 4 + floor(v2 / 16))
  elseif pad == 1 then
    local v1, v2, v3 =
      STD_B64_DEC[byte(clean, body - 2)],
      STD_B64_DEC[byte(clean, body - 1)],
      STD_B64_DEC[byte(clean, body)]
    if not (v1 and v2 and v3) or (v3 % 4) ~= 0 then
      return "", false
    end
    out[k + 1] = char(v1 * 4 + floor(v2 / 16), (v2 % 16) * 16 + floor(v3 / 4))
  end
  return concat(out), true
end

local function decode_base64_url(s)
  local clean = gsub(s, "[\r\n]", "")
  local opt = K.bytesDecodeBase64Url(clean)
  if is_some(opt) then
    return opt[1], true
  end
  return "", false
end

local HEX_LOWER = "0123456789abcdef"

local function encode_hex(b)
  local out = {}
  for i = 1, #b do
    local c = byte(b, i)
    local hi, lo = floor(c / 16) + 1, (c % 16) + 1
    out[i] = sub(HEX_LOWER, hi, hi) .. sub(HEX_LOWER, lo, lo)
  end
  return concat(out)
end

local function hex_val(c)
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

local function decode_hex(s)
  if #s % 2 ~= 0 then
    return "", false
  end
  local out, k = {}, 0
  for i = 1, #s, 2 do
    local hi, lo = hex_val(byte(s, i)), hex_val(byte(s, i + 1))
    if hi < 0 or lo < 0 then
      return "", false
    end
    k = k + 1
    out[k] = char(hi * 16 + lo)
  end
  return concat(out), true
end

local function make_text_bytes_codec(name, expected_desc, read_fn, write_fn)
  return make_witness(
    name,
    function(v, path)
      if type(v) ~= "string" then
        return mismatch(path, expected_desc, v)
      end
      local raw, ok = read_fn(v)
      if not ok then
        return schema_err(path, "an invalid value")
      end
      return K.ok(K.from_host(raw))
    end,
    function(v, path)
      if type(v) ~= "string" then
        return mismatch(path, "a string", v)
      end
      return K.ok(write_fn(K.bytesEncodeUtf8(v)))
    end,
    nil,
    { kind = "transform", from = K.schemaString, refusal = "a fallible transformation has no JSON Schema form" }
  )
end

local function make_byte_list_codec(name, expected_desc, read_fn, write_fn)
  return make_witness(
    name,
    function(v, path)
      if type(v) ~= "string" then
        return mismatch(path, expected_desc, v)
      end
      local raw, ok = read_fn(v)
      if not ok then
        return schema_err(path, "an invalid value")
      end
      return K.ok(K.bytesToList(raw))
    end,
    function(v, path)
      if not is_array_like(v) then
        return mismatch(path, "an array", v)
      end
      local packed = K.bytesFromList(v)
      if is_err(packed) then
        local bad = packed[1]
        return schema_err(at_path(path, bad[1]), "expected an integer from 0 to 255")
      end
      return K.ok(write_fn(packed[1]))
    end,
    nil,
    { kind = "transform", from = K.schemaString, refusal = "a fallible transformation has no JSON Schema form" }
  )
end

Schema.flickStringFromBase64 = make_text_bytes_codec(
  "base64-string",
  "a base64 encoded string that will be decoded as a UTF-8 string",
  decode_base64_std,
  encode_base64_std
)
Schema.flickStringFromBase64Url = make_text_bytes_codec(
  "base64url-string",
  "a base64 (URL) encoded string that will be decoded as a UTF-8 string",
  decode_base64_url,
  K.bytesEncodeBase64Url
)
Schema.flickStringFromHex = make_text_bytes_codec(
  "hex-string",
  "a hex encoded string that will be decoded as a UTF-8 string",
  decode_hex,
  encode_hex
)
Schema.flickBytesFromBase64 = make_byte_list_codec(
  "bytes-base64",
  "a base64 encoded string that will be decoded as Uint8Array",
  decode_base64_std,
  encode_base64_std
)
Schema.flickBytesFromBase64Url = make_byte_list_codec(
  "bytes-base64url",
  "a base64 (URL) encoded string that will be decoded as a Uint8Array",
  decode_base64_url,
  K.bytesEncodeBase64Url
)
Schema.flickBytesFromHex = make_byte_list_codec(
  "bytes-hex",
  "a hex encoded string that will be decoded as a Uint8Array",
  decode_hex,
  encode_hex
)

Schema.flickStringFromUriComponent = make_witness(
  "uri-component",
  function(v, path)
    if type(v) ~= "string" then
      return mismatch(path, "a URI component encoded string that will be decoded as a UTF-8 string", v)
    end
    local dec, ok = K.decode_uri_component(v)
    return ok and K.ok(dec) or schema_err(path, "an invalid value")
  end,
  function(v, path)
    if type(v) ~= "string" then
      return mismatch(path, "a string", v)
    end
    return K.ok(K.encode_uri_component(v))
  end,
  nil,
  { kind = "transform", from = K.schemaString, refusal = "a fallible transformation has no JSON Schema form" }
)

function Schema.flickFromJsonString(inner)
  return make_witness(
    "json-string",
    function(v, path)
      if type(v) ~= "string" then
        return mismatch(path, "a string that will be decoded as JSON", v)
      end
      local parsed, reason = K.parse_json_raw(v)
      if reason ~= nil then
        return schema_err(path, "an invalid value")
      end
      return inner.decodeAt(parsed, path)
    end,
    function(v, path)
      local enc = inner.encodeAt(v, path)
      if is_err(enc) then
        return enc
      end
      return K.ok(K.jsonStringify(enc[1]))
    end,
    nil,
    { kind = "transform", from = K.schemaString, refusal = "a fallible transformation has no JSON Schema form" }
  )
end

function Schema.flickSplit(separator)
  return make_witness(
    "split",
    function(v, path)
      if type(v) ~= "string" then
        return mismatch(path, "a string", v)
      end
      if v == "" then
        return K.ok({})
      end
      return K.ok(K.split_plain(v, separator))
    end,
    function(v, path)
      if not is_array_like(v) then
        return mismatch(path, "an array", v)
      end
      if #v == 0 then
        return K.ok("")
      end
      local acc = v[1]
      for i = 2, #v do
        acc = K.concat(K.concat(acc, separator), v[i])
      end
      return K.ok(acc)
    end,
    nil,
    { kind = "string" }
  )
end

function Schema.flickSplitKeyValue(separator, kv_sep)
  return make_witness(
    "split-kv",
    function(v, path)
      if type(v) ~= "string" then
        return mismatch(path, "a string", v)
      end
      local parts = K.split_plain(v, separator)
      local obj = json_object()
      for i = 1, #parts do
        local p = parts[i]
        local k, val, found
        if kv_sep == "" then
          local units = K.split_plain(p, "")
          k, val, found = units[1] or "", units[2] or "", #units > 1
        else
          local at = find(p, kv_sep, 1, true)
          if at then
            k, val, found = sub(p, 1, at - 1), sub(p, at + #kv_sep), true
          end
        end
        if found and k ~= "" and val ~= "" then
          json_put(obj, k, val)
        end
      end
      local out = {}
      for i = 1, #obj.keys do
        local k = obj.keys[i]
        out[i] = { k, obj.vals[k] }
      end
      return K.ok(out)
    end,
    function(v, path)
      if not is_array_like(v) then
        return mismatch(path, "an array", v)
      end
      local parts = {}
      for i = 1, #v do
        local pair = v[i]
        parts[i] = K.concat(K.concat(pair[1], kv_sep), pair[2])
      end
      if #parts == 0 then
        return K.ok("")
      end
      local acc = parts[1]
      for i = 2, #parts do
        acc = K.concat(K.concat(acc, separator), parts[i])
      end
      return K.ok(acc)
    end,
    nil,
    { kind = "transform", from = K.schemaString, refusal = "a fallible transformation has no JSON Schema form" }
  )
end

local check_natural = function(v, path)
  if type(v) ~= "number" then
    return mismatch(path, "a number", v)
  end
  if is_integer_num(v) and v >= 0 and v <= 9007199254740991 then
    return K.ok(normalize_num(v))
  end
  return schema_err(path, "expected a non-negative safe integer")
end
Schema.Natural = make_witness(
  "natural",
  check_natural,
  check_natural,
  check_natural,
  {
    kind = "custom-json",
    make = function(_, _)
      return json_object_of("type", "integer", "minimum", 0)
    end,
  }
)

local check_port = function(v, path)
  if type(v) ~= "number" then
    return mismatch(path, "a number", v)
  end
  if is_integer_num(v) and v >= 0 and v <= 65535 then
    return K.ok(normalize_num(v))
  end
  return schema_err(path, "expected a port number")
end
Schema.Port = make_witness(
  "port",
  check_port,
  check_port,
  check_port,
  {
    kind = "custom-json",
    make = function(_, _)
      return json_object_of("type", "integer", "minimum", 0, "maximum", 65535)
    end,
  }
)

local check_char = function(v, path)
  if type(v) ~= "string" then
    return mismatch(path, "a string", v)
  end
  if K.length(v) == 1 then
    return K.ok(v)
  end
  return schema_err(path, "expected a single character")
end
Schema.Char = make_witness(
  "char",
  check_char,
  check_char,
  check_char,
  {
    kind = "custom-json",
    make = function(_, _)
      return json_object_of("type", "string", "minLength", 1, "maxLength", 1)
    end,
  }
)

