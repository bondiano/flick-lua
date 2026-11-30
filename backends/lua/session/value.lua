-- Typed printable WireValue encoder for the Lua REPL session driver.
-- Matches `flick_backend::session::protocol::WireValue` (`#1012`) and
-- numeric formatting in `docs/backends/numeric-policy.md`.
local pairs, type = pairs, type
local match, sub = string.match, string.sub
local sort = table.sort

local DEFAULT_LIMITS = {
  max_depth = 16,
  max_list_items = 100,
  max_record_fields = 64,
}

local function constructor_name(tag)
  local name = match(tag, "^([^#]*)#") or match(tag, "([^.]*)$") or tag
  if name == "Success" then
    return "Ok"
  elseif name == "Failure" then
    return "Err"
  end
  return name
end

local function is_bigint_table(v)
  return type(v) == "table" and type(v.sign) == "number" and v._tag == nil
end

local function is_tuple_display(display)
  return type(display) == "string" and sub(display, 1, 1) == "(" and match(display, ",") ~= nil
end

local function format_bigint(v, shape, display, K)
  local kind = shape and shape.kind
  local digits = K.big_decimal(v)
  if kind == "int64" or kind == "uint64" or display == "Int64" or display == "UInt64" then
    return digits
  end
  return digits .. "n"
end

local function make(CBOR)
  local Value = {}

  local encode_inner
  function encode_inner(value, shape, display, limits, depth, seen, K)
    if shape and shape.kind == "opaque" then
      return { kind = "opaque", type_name = shape.name or "Opaque" }
    end
    if depth > limits.max_depth then
      return { kind = "ellipsis" }
    end
    if value == nil then
      if (shape and shape.kind == "unit") or display == "Unit" then
        return { kind = "unit" }
      end
      return { kind = "shown", text = "nil" }
    end
    local t = type(value)
    if t == "boolean" then
      if (shape and shape.kind == "unit") or display == "Unit" then
        return { kind = "unit" }
      end
      return { kind = "bool", value = value }
    end
    if t == "number" then
      return { kind = "number", text = K.show_number(value) }
    end
    if t == "string" then
      return { kind = "string", value = value }
    end
    if t == "function" then
      if (shape and shape.kind == "task") or (type(display) == "string" and sub(display, 1, 4) == "Eff ") then
        return { kind = "task" }
      end
      return { kind = "function" }
    end
    if t ~= "table" then
      return { kind = "opaque", type_name = t }
    end

    if is_bigint_table(value) then
      return { kind = "number", text = format_bigint(value, shape, display, K) }
    end

    if seen[value] then
      return { kind = "cycle" }
    end
    seen[value] = true

    local result
    if type(value._tag) == "string" then
      local name = constructor_name(value._tag)
      local fields = {}
      for i = 1, #value do
        fields[i] = encode_inner(value[i], nil, nil, limits, depth + 1, seen, K)
      end
      result = { kind = "constructor", name = name, fields = CBOR.array(fields) }
    elseif (shape and shape.kind == "tuple") or (shape == nil and is_tuple_display(display)) then
      local elem_shapes = (shape and shape.kind == "tuple") and shape.items or nil
      local n = elem_shapes and #elem_shapes or #value
      local items = {}
      for i = 1, n do
        local elem_shape = elem_shapes and elem_shapes[i] or nil
        items[i] = encode_inner(value[i], elem_shape, nil, limits, depth + 1, seen, K)
      end
      result = { kind = "tuple", items = CBOR.array(items) }
    else
      local is_record = (shape and shape.kind == "record") or false
      if not is_record and not (shape and shape.kind == "list") then
        for k in pairs(value) do
          if type(k) == "string" and sub(k, 1, 1) ~= "$" then
            is_record = true
            break
          end
        end
      end

      if is_record then
        local field_shapes = {}
        local ordered_keys = {}
        local seen_key = {}
        if shape and shape.kind == "record" and type(shape.fields) == "table" then
          for i = 1, #shape.fields do
            local pair = shape.fields[i]
            if type(pair) == "table" and type(pair[1]) == "string" then
              local k = pair[1]
              field_shapes[k] = pair[2]
              if value[k] ~= nil and not seen_key[k] then
                seen_key[k] = true
                ordered_keys[#ordered_keys + 1] = k
              end
            end
          end
        end
        local extra_keys = {}
        for k in pairs(value) do
          if type(k) == "string" and sub(k, 1, 1) ~= "$" and not seen_key[k] then
            extra_keys[#extra_keys + 1] = k
          end
        end
        sort(extra_keys)
        for i = 1, #extra_keys do
          ordered_keys[#ordered_keys + 1] = extra_keys[i]
        end
        local total = #ordered_keys
        local take = total < limits.max_record_fields and total or limits.max_record_fields
        local fields = {}
        for i = 1, take do
          local k = ordered_keys[i]
          local encoded = encode_inner(value[k], field_shapes[k], nil, limits, depth + 1, seen, K)
          fields[i] = CBOR.array({ k, encoded })
        end
        result = { kind = "record", fields = CBOR.array(fields), truncated = total - take }
      else
        local elem_shape = (shape and shape.kind == "list") and shape.elem or nil
        local total = #value
        local take = total < limits.max_list_items and total or limits.max_list_items
        local items = {}
        for i = 1, take do
          items[i] = encode_inner(value[i], elem_shape, nil, limits, depth + 1, seen, K)
        end
        result = { kind = "list", items = CBOR.array(items), truncated = total - take }
      end
    end

    seen[value] = nil
    return result
  end

  function Value.encode(value, descriptor, limits, K)
    local eff = limits or DEFAULT_LIMITS
    if descriptor and descriptor.opaque_name then
      return { kind = "opaque", type_name = descriptor.opaque_name }
    end
    local shape = descriptor and descriptor.shape or nil
    local display = descriptor and descriptor.display or nil
    return encode_inner(value, shape, display, eff, 0, {}, K)
  end

  return Value
end

return make
