-- Pure Lua 5.1 / LuaJIT CBOR codec and 4-byte big-endian frame transport
-- for the Flick REPL session stdio protocol (`flick:backend/session@0.1.0`).
local byte, char, sub = string.byte, string.char, string.sub
local concat = table.concat
local floor, ldexp = math.floor, math.ldexp
local pairs, type, setmetatable, getmetatable = pairs, type, setmetatable, getmetatable

local MAX_FRAME_BYTES = 64 * 1024 * 1024
local ARRAY_MT = {}
local NULL = {}
local BREAK = {}

local CBOR = {
  PROTOCOL_VERSION = 1,
  NULL = NULL,
}

-- Marks `t` as a CBOR array (major type 4) so empty arrays encode as 0x80
-- rather than an empty map 0xa0.
function CBOR.array(t)
  return setmetatable(t or {}, ARRAY_MT)
end

local function is_array(t)
  return getmetatable(t) == ARRAY_MT
end

-- Encoding

local function write_uint(out, major, n)
  local base = major * 32
  if n < 24 then
    out[#out + 1] = char(base + n)
  elseif n < 256 then
    out[#out + 1] = char(base + 24, n)
  elseif n < 65536 then
    out[#out + 1] = char(base + 25, floor(n / 256), n % 256)
  elseif n < 4294967296 then
    local b4 = n % 256
    n = (n - b4) / 256
    local b3 = n % 256
    n = (n - b3) / 256
    local b2 = n % 256
    local b1 = (n - b2) / 256
    out[#out + 1] = char(base + 26, b1, b2, b3, b4)
  else
    local lo = n % 4294967296
    local hi = (n - lo) / 4294967296
    local h4 = hi % 256; hi = (hi - h4) / 256
    local h3 = hi % 256; hi = (hi - h3) / 256
    local h2 = hi % 256; local h1 = (hi - h2) / 256
    local l4 = lo % 256; lo = (lo - l4) / 256
    local l3 = lo % 256; lo = (lo - l3) / 256
    local l2 = lo % 256; local l1 = (lo - l2) / 256
    out[#out + 1] = char(base + 27, h1, h2, h3, h4, l1, l2, l3, l4)
  end
end

local encode_value
function encode_value(out, v)
  if v == nil or v == NULL then
    out[#out + 1] = "\246" -- null (0xf6)
    return
  end
  local t = type(v)
  if t == "boolean" then
    out[#out + 1] = v and "\245" or "\244"
  elseif t == "number" then
    if v >= 0 and v == floor(v) and v < 9007199254740992 then
      write_uint(out, 0, v)
    elseif v < 0 and v == floor(v) and v > -9007199254740992 then
      write_uint(out, 1, -1 - v)
    else
      -- Float values in WireValue travel as decimal strings; fallback encodes
      -- non-integer numbers as strings if ever passed directly.
      local s = tostring(v)
      write_uint(out, 3, #s)
      out[#out + 1] = s
    end
  elseif t == "string" then
    write_uint(out, 3, #v)
    out[#out + 1] = v
  elseif t == "table" then
    if is_array(v) then
      local n = #v
      write_uint(out, 4, n)
      for i = 1, n do
        encode_value(out, v[i])
      end
    else
      local keys = {}
      for k, val in pairs(v) do
        if val ~= nil then
          keys[#keys + 1] = k
        end
      end
      write_uint(out, 5, #keys)
      for i = 1, #keys do
        local k = keys[i]
        encode_value(out, k)
        encode_value(out, v[k])
      end
    end
  else
    error("cannot CBOR-encode Lua value of type " .. t)
  end
end

function CBOR.encode(v)
  local out = {}
  encode_value(out, v)
  return concat(out)
end

-- Decoding

local function read_uint(buf, pos, ai)
  if ai < 24 then
    return ai, pos
  elseif ai == 24 then
    if pos > #buf then error("truncated CBOR uint8") end
    return byte(buf, pos), pos + 1
  elseif ai == 25 then
    if pos + 1 > #buf then error("truncated CBOR uint16") end
    local b1, b2 = byte(buf, pos, pos + 1)
    return b1 * 256 + b2, pos + 2
  elseif ai == 26 then
    if pos + 3 > #buf then error("truncated CBOR uint32") end
    local b1, b2, b3, b4 = byte(buf, pos, pos + 3)
    return ((b1 * 256 + b2) * 256 + b3) * 256 + b4, pos + 4
  elseif ai == 27 then
    if pos + 7 > #buf then error("truncated CBOR uint64") end
    local b1, b2, b3, b4, b5, b6, b7, b8 = byte(buf, pos, pos + 7)
    local hi = ((b1 * 256 + b2) * 256 + b3) * 256 + b4
    local lo = ((b5 * 256 + b6) * 256 + b7) * 256 + b8
    return hi * 4294967296 + lo, pos + 8
  end
  error("invalid CBOR additional info " .. tostring(ai))
end

local function decode_float16(b1, b2)
  local sign = b1 >= 128 and -1 or 1
  local exp = floor((b1 % 128) / 4)
  local mant = (b1 % 4) * 256 + b2
  if exp == 0 then
    return sign * ldexp(mant, -24)
  elseif exp == 31 then
    return mant == 0 and (sign * (1 / 0)) or (0 / 0)
  end
  return sign * ldexp(mant + 1024, exp - 25)
end

local function decode_float32(b1, b2, b3, b4)
  local sign = b1 >= 128 and -1 or 1
  local exp = (b1 % 128) * 2 + floor(b2 / 128)
  local mant = ((b2 % 128) * 256 + b3) * 256 + b4
  if exp == 0 then
    return sign * ldexp(mant, -149)
  elseif exp == 255 then
    return mant == 0 and (sign * (1 / 0)) or (0 / 0)
  end
  return sign * ldexp(mant + 8388608, exp - 150)
end

local function decode_float64(b1, b2, b3, b4, b5, b6, b7, b8)
  local sign = b1 >= 128 and -1 or 1
  local exp = (b1 % 128) * 16 + floor(b2 / 16)
  local mant = ((((((b2 % 16) * 256 + b3) * 256 + b4) * 256 + b5) * 256 + b6) * 256 + b7) * 256 + b8
  if exp == 0 then
    return sign * ldexp(mant, -1074)
  elseif exp == 2047 then
    return mant == 0 and (sign * (1 / 0)) or (0 / 0)
  end
  return sign * ldexp(mant + 4503599627370496, exp - 1075)
end

local decode_item
function decode_item(buf, pos)
  if pos > #buf then
    error("unexpected end of CBOR payload")
  end
  local head = byte(buf, pos)
  pos = pos + 1
  local major = floor(head / 32)
  local ai = head % 32
  if major == 0 then
    return read_uint(buf, pos, ai)
  elseif major == 1 then
    local n
    n, pos = read_uint(buf, pos, ai)
    return -1 - n, pos
  elseif major == 2 or major == 3 then
    if ai == 31 then
      local parts = {}
      while true do
        local item
        item, pos = decode_item(buf, pos)
        if item == BREAK then break end
        parts[#parts + 1] = item
      end
      return concat(parts), pos
    end
    local len
    len, pos = read_uint(buf, pos, ai)
    if pos + len - 1 > #buf then
      error("truncated CBOR string")
    end
    return sub(buf, pos, pos + len - 1), pos + len
  elseif major == 4 then
    local arr = {}
    if ai == 31 then
      while true do
        local item
        item, pos = decode_item(buf, pos)
        if item == BREAK then break end
        arr[#arr + 1] = item
      end
    else
      local len
      len, pos = read_uint(buf, pos, ai)
      for i = 1, len do
        local item
        item, pos = decode_item(buf, pos)
        arr[i] = item
      end
    end
    return arr, pos
  elseif major == 5 then
    local map = {}
    if ai == 31 then
      while true do
        local k
        k, pos = decode_item(buf, pos)
        if k == BREAK then break end
        local v
        v, pos = decode_item(buf, pos)
        if v ~= NULL then
          map[k] = v
        end
      end
    else
      local len
      len, pos = read_uint(buf, pos, ai)
      for _ = 1, len do
        local k, v
        k, pos = decode_item(buf, pos)
        v, pos = decode_item(buf, pos)
        if v ~= NULL then
          map[k] = v
        end
      end
    end
    return map, pos
  elseif major == 6 then
    local _
    _, pos = read_uint(buf, pos, ai)
    return decode_item(buf, pos)
  elseif major == 7 then
    if ai == 20 then return false, pos
    elseif ai == 21 then return true, pos
    elseif ai == 22 or ai == 23 then return NULL, pos
    elseif ai == 24 then return byte(buf, pos), pos + 1
    elseif ai == 25 then
      local b1, b2 = byte(buf, pos, pos + 1)
      return decode_float16(b1, b2), pos + 2
    elseif ai == 26 then
      local b1, b2, b3, b4 = byte(buf, pos, pos + 3)
      return decode_float32(b1, b2, b3, b4), pos + 4
    elseif ai == 27 then
      local b1, b2, b3, b4, b5, b6, b7, b8 = byte(buf, pos, pos + 7)
      return decode_float64(b1, b2, b3, b4, b5, b6, b7, b8), pos + 8
    elseif ai == 31 then
      return BREAK, pos
    end
    return ai, pos
  end
  error("unsupported CBOR major type " .. tostring(major))
end

function CBOR.decode(buf)
  local val, pos = decode_item(buf, 1)
  if pos ~= #buf + 1 then
    error("trailing bytes in CBOR frame")
  end
  return val
end

function CBOR.read_frame(stream)
  local hdr = stream:read(4)
  if not hdr or #hdr == 0 then
    return nil, "eof"
  end
  if #hdr < 4 then
    return nil, "truncated frame header"
  end
  local b1, b2, b3, b4 = byte(hdr, 1, 4)
  local len = ((b1 * 256 + b2) * 256 + b3) * 256 + b4
  if len < 1 or len > MAX_FRAME_BYTES then
    return nil, "invalid frame length " .. tostring(len)
  end
  local payload = stream:read(len)
  if not payload or #payload < len then
    return nil, "eof"
  end
  local ok, decoded = pcall(CBOR.decode, payload)
  if not ok then
    return nil, tostring(decoded)
  end
  return decoded, nil
end

function CBOR.write_frame(stream, value)
  local payload = CBOR.encode(value)
  local len = #payload
  local b4 = len % 256; len = (len - b4) / 256
  local b3 = len % 256; len = (len - b3) / 256
  local b2 = len % 256
  local b1 = (len - b2) / 256
  stream:write(char(b1, b2, b3, b4), payload)
  stream:flush()
end

return CBOR
