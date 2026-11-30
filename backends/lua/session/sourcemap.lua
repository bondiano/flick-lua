-- Version 3 source-map VLQ decoder and traceback rewriter for Lua REPL chunks.
-- Maps generated `<chunk>.lua:<line>` positions to `<repl:N>:<line>` via the
-- emitted `<chunk>.lua.map` files.
local byte, find, gsub, match, sub = string.byte, string.find, string.gsub, string.match, string.sub
local concat = table.concat
local floor = math.floor
local open = io.open
local tonumber = tonumber

local B64 = {}
do
  local alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
  for i = 1, #alphabet do
    B64[byte(alphabet, i)] = i - 1
  end
end

local function unescape_json(s)
  return (gsub(s, '\\(["\\/bfnrt])', function(c)
    if c == "n" then return "\n"
    elseif c == "r" then return "\r"
    elseif c == "t" then return "\t"
    elseif c == "b" then return "\b"
    elseif c == "f" then return "\f"
    end
    return c
  end))
end

local function extract_json_string(text, key)
  local pat = '"' .. key .. '"%s*:%s*"'
  local _, start = find(text, pat)
  if not start then return nil end
  local i = start + 1
  local out = {}
  while i <= #text do
    local c = sub(text, i, i)
    if c == "\\" and i < #text then
      out[#out + 1] = sub(text, i, i + 1)
      i = i + 2
    elseif c == '"' then
      return unescape_json(concat(out))
    else
      out[#out + 1] = c
      i = i + 1
    end
  end
  return nil
end

local function extract_sources(text)
  local _, start = find(text, '"sources"%s*:%s*%[')
  if not start then return {} end
  local sources = {}
  local i = start + 1
  while i <= #text do
    local c = sub(text, i, i)
    if c == "]" then
      break
    elseif c == '"' then
      i = i + 1
      local out = {}
      while i <= #text do
        local ch = sub(text, i, i)
        if ch == "\\" and i < #text then
          out[#out + 1] = sub(text, i, i + 1)
          i = i + 2
        elseif ch == '"' then
          sources[#sources + 1] = unescape_json(concat(out))
          i = i + 1
          break
        else
          out[#out + 1] = ch
          i = i + 1
        end
      end
    else
      i = i + 1
    end
  end
  return sources
end

local function decode_vlq(segment)
  local values = {}
  local value, shift = 0, 1
  for i = 1, #segment do
    local digit = B64[byte(segment, i)]
    if not digit then break end
    value = value + (digit % 32) * shift
    if digit >= 32 then
      shift = shift * 32
    else
      local signed
      if value % 2 == 1 then
        signed = -floor(value / 2)
      else
        signed = floor(value / 2)
      end
      values[#values + 1] = signed
      value, shift = 0, 1
    end
  end
  return values
end

local function parse_map(text)
  local sources = extract_sources(text)
  local mappings = extract_json_string(text, "mappings")
  if not mappings then return nil end
  local line_map = {}
  local src_idx, src_line = 0, 0
  local gen_line = 1
  local pos, len = 1, #mappings
  while pos <= len + 1 do
    local semi = find(mappings, ";", pos, true)
    local line_str = semi and sub(mappings, pos, semi - 1) or sub(mappings, pos)
    if #line_str > 0 then
      local spos = 1
      while spos <= #line_str do
        local comma = find(line_str, ",", spos, true)
        local seg = comma and sub(line_str, spos, comma - 1) or sub(line_str, spos)
        if #seg > 0 then
          local v = decode_vlq(seg)
          if v[2] and v[3] then
            src_idx = src_idx + v[2]
            src_line = src_line + v[3]
            if not line_map[gen_line] then
              local name = sources[src_idx + 1]
              if name then
                line_map[gen_line] = name .. ":" .. tostring(src_line + 1)
              end
            end
          end
        end
        if not comma then break end
        spos = comma + 1
      end
    end
    if not semi then break end
    gen_line = gen_line + 1
    pos = semi + 1
  end
  return line_map
end

local cache = {}

local function load_line_map(chunk_path)
  local cached = cache[chunk_path]
  if cached ~= nil then
    return cached or nil
  end
  local f = open(chunk_path .. ".map", "r")
  if not f then
    cache[chunk_path] = false
    return nil
  end
  local text = f:read("*a")
  f:close()
  local parsed = text and parse_map(text) or false
  cache[chunk_path] = parsed
  return parsed or nil
end

local function map_location(path, line_str)
  local clean = sub(path, 1, 1) == "@" and sub(path, 2) or path
  local line_map = load_line_map(clean)
  if not line_map then
    return path .. ":" .. line_str
  end
  local line = tonumber(line_str)
  if not line then
    return path .. ":" .. line_str
  end
  if line_map[line] then
    return line_map[line]
  end
  -- Walk backward to the nearest mapped statement start when Lua reports a
  -- continuation line inside a multi-line expression.
  for prev = line - 1, 1, -1 do
    if line_map[prev] then
      return line_map[prev]
    end
  end
  return path .. ":" .. line_str
end

local function is_internal_frame(line)
  return find(line, "_flick/repl-", 1, true) ~= nil
    or find(line, "_flick/lua-kernel/core.lua", 1, true) ~= nil
    or match(line, "^%s*%[C%]: in function 'xpcall'") ~= nil
    or match(line, "^%s*%[C%]: in function 'error'") ~= nil
    or match(line, "^%s*%[C%]: %?$") ~= nil
end

local SourceMap = {}

function SourceMap.rewrite_traceback(tb)
  local out = {}
  local pos = 1
  local len = #tb
  while pos <= len do
    local nl = find(tb, "\n", pos, true)
    local line = nl and sub(tb, pos, nl - 1) or sub(tb, pos)
    if #out == 0 or not is_internal_frame(line) then
      local mapped = gsub(line, "([@%w%._/%-]+%.lua):(%d+)", map_location)
      out[#out + 1] = mapped
    end
    if not nl then break end
    pos = nl + 1
  end
  -- Drop trailing empty "stack traceback:" header if every frame was filtered.
  if #out > 1 and out[#out] == "stack traceback:" then
    out[#out] = nil
  end
  return concat(out, "\n")
end

return SourceMap
