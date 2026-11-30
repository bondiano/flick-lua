-- The Lua primitive kernel: `Bytes`, a Lua string of the bytes, and UTF-8,
-- the bytes a string has outside Flick. A Flick string is WTF-8 (see
-- `strings.lua`); UTF-8 is WTF-8 without surrogates.
local _, ns = ...
local K = ns.k

local byte, char, find, gsub, sub = string.byte, string.char, string.find, string.gsub, string.sub
local concat = table.concat
local floor = math.floor
local unpack = unpack

-- How many bytes one `string.char` or `string.byte` call takes or gives,
-- well below the C stack Lua 5.1 lends a call.
local CHUNK = 4096

-- `Bytes.length`.
function K.bytesLength(b)
  return #b
end

-- `Bytes.get`: the byte at `i`, counting from 0, if any.
function K.bytesGet(i, b)
  if i >= 0 and i < #b then
    return K.some(byte(b, i + 1))
  end
  return K.none
end

-- `Bytes.slice`: the bytes in `[start, stop)` when `0 <= start <= stop <= #b`.
function K.bytesSlice(start, stop, b)
  if start < 0 or start > stop or stop > #b then
    return K.none
  end
  return K.some(sub(b, start + 1, stop))
end

-- `Bytes.equal_constant_time`: compares every byte when the lengths match.
function K.bytesEqualConstantTime(a, b)
  local n = #a
  if n ~= #b then
    return false
  end
  local diff = 0
  for i = 1, n do
    diff = K.bor(diff, K.bxor(byte(a, i), byte(b, i)))
  end
  return diff == 0
end

local B64_ALPHA = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
local B64_ENC, B64_DEC = {}, {}
for i = 0, 63 do
  local c = sub(B64_ALPHA, i + 1, i + 1)
  B64_ENC[i] = c
  B64_DEC[byte(c)] = i
end

-- `Bytes.encode_base64url`: URL-safe base64 without padding.
function K.bytesEncodeBase64Url(b)
  local out, n, k = {}, #b, 0
  for i = 1, n, 3 do
    local b1, b2, b3 = byte(b, i, i + 2)
    k = k + 1
    out[k] = B64_ENC[floor(b1 / 4)]
    if b3 then
      out[k + 1] = B64_ENC[(b1 % 4) * 16 + floor(b2 / 16)]
      out[k + 2] = B64_ENC[(b2 % 16) * 4 + floor(b3 / 64)]
      out[k + 3] = B64_ENC[b3 % 64]
      k = k + 3
    elseif b2 then
      out[k + 1] = B64_ENC[(b1 % 4) * 16 + floor(b2 / 16)]
      out[k + 2] = B64_ENC[(b2 % 16) * 4]
      k = k + 2
    else
      out[k + 1] = B64_ENC[(b1 % 4) * 16]
      k = k + 1
    end
  end
  return concat(out)
end

-- `Bytes.decode_base64url`: URL-safe base64 with optional valid padding.
function K.bytesDecodeBase64Url(text)
  local len = #text
  if len == 0 then
    return K.some("")
  end
  local pad = 0
  if byte(text, len) == 61 then
    pad = 1
    if len >= 2 and byte(text, len - 1) == 61 then
      pad = 2
    end
  end
  if pad > 0 then
    if len % 4 ~= 0 then
      return K.none
    end
  elseif len % 4 == 1 then
    return K.none
  end
  local body = len - pad
  local out, k = {}, 0
  for i = 1, body - 3, 4 do
    local v1 = B64_DEC[byte(text, i)]
    local v2 = B64_DEC[byte(text, i + 1)]
    local v3 = B64_DEC[byte(text, i + 2)]
    local v4 = B64_DEC[byte(text, i + 3)]
    if not (v1 and v2 and v3 and v4) then
      return K.none
    end
    k = k + 1
    out[k] = char(v1 * 4 + floor(v2 / 16), (v2 % 16) * 16 + floor(v3 / 4), (v3 % 4) * 64 + v4)
  end
  local rem = body % 4
  if rem == 2 then
    local v1, v2 = B64_DEC[byte(text, body - 1)], B64_DEC[byte(text, body)]
    if not (v1 and v2) then
      return K.none
    end
    out[k + 1] = char(v1 * 4 + floor(v2 / 16))
  elseif rem == 3 then
    local v1 = B64_DEC[byte(text, body - 2)]
    local v2 = B64_DEC[byte(text, body - 1)]
    local v3 = B64_DEC[byte(text, body)]
    if not (v1 and v2 and v3) then
      return K.none
    end
    out[k + 1] = char(v1 * 4 + floor(v2 / 16), (v2 % 16) * 16 + floor(v3 / 4))
  end
  return K.some(concat(out))
end

-- `Bytes.pack_list`: the bytes of a list of integers, or the index and value
-- of the first outside `0..255`.
function K.bytesFromList(xs)
  local parts, n = {}, #xs
  for start = 1, n, CHUNK do
    local stop = start + CHUNK - 1
    if stop > n then
      stop = n
    end
    for i = start, stop do
      local x = xs[i]
      if x < 0 or x > 255 or x ~= floor(x) then
        return K.err({ i - 1, x })
      end
    end
    parts[#parts + 1] = char(unpack(xs, start, stop))
  end
  return K.ok(concat(parts))
end

-- `Bytes.to_list`.
function K.bytesToList(b)
  local out, n = {}, #b
  for start = 1, n, CHUNK do
    local stop = start + CHUNK - 1
    if stop > n then
      stop = n
    end
    local chunk = { byte(b, start, stop) }
    for i = 1, #chunk do
      out[start + i - 1] = chunk[i]
    end
  end
  return out
end

-- `Bytes.encode_utf8`: a lone surrogate, the only WTF-8 that is not UTF-8,
-- as U+FFFD.
function K.bytesEncodeUtf8(s)
  return (gsub(s, "\237[\160-\191][\128-\191]", "\239\191\189"))
end

-- The bytes the second byte of a sequence led by `lead` may be, and how
-- many continuation bytes follow it: what UTF-8 allows, without overlong
-- forms, surrogates or code points past U+10FFFF.
local function second(lead)
  if lead >= 0xC2 and lead <= 0xDF then
    return 0x80, 0xBF, 1
  elseif lead == 0xE0 then
    return 0xA0, 0xBF, 2
  elseif lead == 0xED then
    return 0x80, 0x9F, 2
  elseif lead >= 0xE1 and lead <= 0xEF then
    return 0x80, 0xBF, 2
  elseif lead == 0xF0 then
    return 0x90, 0xBF, 3
  elseif lead >= 0xF1 and lead <= 0xF3 then
    return 0x80, 0xBF, 3
  elseif lead == 0xF4 then
    return 0x80, 0x8F, 3
  end
  return nil
end

-- The end of the sequence that starts at `i` of `s`, and whether it is UTF-8;
-- an ill-formed one ends after its longest well-formed start, which
-- `TextDecoder` replaces by one U+FFFD.
local function sequence(s, i)
  local lead = byte(s, i)
  if lead < 0x80 then
    return i, true
  end
  local low, high, more = second(lead)
  if not low then
    return i, false
  end
  for k = 1, more do
    local b = byte(s, i + k)
    if not b or b < low or b > high then
      return i + k - 1, false
    end
    low, high = 0x80, 0xBF
  end
  return i + more, true
end

-- Whether every byte of `s` is ASCII.
local function ascii(s)
  return not find(s, "[\128-\255]")
end

-- `Bytes.decode_utf8`: the string of valid UTF-8, a byte order mark kept.
function K.bytesDecodeUtf8(b)
  if ascii(b) then
    return K.some(b)
  end
  local i, n = 1, #b
  while i <= n do
    local stop, valid = sequence(b, i)
    if not valid then
      return K.none
    end
    i = stop + 1
  end
  return K.some(b)
end

-- The string of bytes a host gives: UTF-8 as it is, each ill-formed part
-- as U+FFFD, so that every Flick string is WTF-8.
function K.from_host(s)
  if ascii(s) then
    return s
  end
  local out, n, i, len, clean = {}, 0, 1, #s, true
  while i <= len do
    local stop, valid = sequence(s, i)
    n = n + 1
    if valid then
      out[n] = sub(s, i, stop)
    else
      out[n], clean = "\239\191\189", false
    end
    i = stop + 1
  end
  if clean then
    return s
  end
  return concat(out)
end
