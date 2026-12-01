-- The Lua primitive kernel: structural `Schema` combinators (`list`, `option`,
-- `result`, `tuple`, `record`, `adt`, `lazy`, `recursive`, `literals`,
-- `enum_tags`, `refined`) and `Schema.arbitrary`.
--
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k
local SC = K.sc

local sub = string.sub
local concat, sort = table.concat, table.sort
local floor = math.floor
local tostring, type = tostring, type

local JSON_NULL = K.json_null
local is_json_null = K.is_json_null
local json_array = K.json_array
local json_object = K.json_object
local json_put = K.json_put
local json_object_of = K.json_object_of
local schema_err = K.schema_err
local schema_err_issues = K.schema_err_issues

local is_ok = SC.is_ok
local is_err = SC.is_err
local is_some = SC.is_some
local is_none = SC.is_none
local tag_prefix = SC.tag_prefix
local is_array_like = SC.is_array_like
local is_object_like = SC.is_object_like
local obj_has = SC.obj_has
local obj_get = SC.obj_get
local obj_keys = SC.obj_keys
local at_path = SC.at_path
local mismatch = SC.mismatch
local map_ok = SC.map_ok
local normalize_num = SC.normalize_num
local make_witness = SC.make_witness

-- Structural `Schema` combinators.

function K.schemaList(item)
  return make_witness(
    "list",
    function(input, path)
      if not is_array_like(input) then
        return mismatch(path, "an array", input)
      end
      local out = {}
      for i = 1, #input do
        local r = item.decodeAt(input[i], at_path(path, i - 1))
        if is_err(r) then
          return r
        end
        out[i] = r[1]
      end
      return K.ok(out)
    end,
    function(input, path)
      if not is_array_like(input) then
        return mismatch(path, "an array", input)
      end
      local out = {}
      for i = 1, #input do
        local r = item.encodeAt(input[i], at_path(path, i - 1))
        if is_err(r) then
          return r
        end
        out[i] = r[1]
      end
      return K.ok(json_array(out))
    end,
    nil,
    { kind = "list", item = item }
  )
end

function K.schemaOption(item)
  return make_witness(
    "option",
    function(v, path)
      if is_json_null(v) then
        return K.ok(K.none)
      end
      local r = item.decodeAt(v, path)
      if is_ok(r) then
        return K.ok(K.some(r[1]))
      end
      return mismatch(path, "Union", v)
    end,
    function(v, path)
      if is_none(v) then
        return K.ok(JSON_NULL)
      elseif is_some(v) then
        return item.encodeAt(v[1], path)
      end
      return mismatch(path, "an Option", v)
    end,
    nil,
    { kind = "option", item = item }
  )
end

function K.schemaResult(err_schema, val_schema)
  return make_witness(
    "result",
    function(v, path)
      if not is_object_like(v, true) then
        return mismatch(path, "an object with `ok` or `err`", v)
      end
      local has_ok = obj_has(v, "ok")
      local has_err = obj_has(v, "err")
      if not has_ok and not has_err then
        return schema_err_issues({
          { path = at_path(path, "ok"), message = "a missing key" },
          { path = at_path(path, "err"), message = "a missing key" },
        })
      end
      if has_ok and not has_err then
        local decoded = val_schema.decodeAt(obj_get(v, "ok"), at_path(path, "ok"))
        if is_ok(decoded) then
          return K.ok(K.ok(decoded[1]))
        end
        local issues = {}
        local inner = decoded[1][1]
        for i = 1, #inner do
          issues[i] = inner[i]
        end
        issues[#issues + 1] = { path = at_path(path, "ok"), message = "an unknown key" }
        return schema_err_issues(issues)
      end
      if has_err and not has_ok then
        local decoded = err_schema.decodeAt(obj_get(v, "err"), at_path(path, "err"))
        if is_ok(decoded) then
          return K.ok(K.err(decoded[1]))
        end
        local issues = { { path = at_path(path, "err"), message = "an unknown key" } }
        local inner = decoded[1][1]
        for i = 1, #inner do
          issues[#issues + 1] = inner[i]
        end
        return schema_err_issues(issues)
      end
      return mismatch(path, "an object with `ok` or `err`", v)
    end,
    function(v, path)
      if is_ok(v) then
        return map_ok(val_schema.encodeAt(v[1], at_path(path, "ok")), function(w)
          return json_object_of("ok", w)
        end)
      elseif is_err(v) then
        return map_ok(err_schema.encodeAt(v[1], at_path(path, "err")), function(w)
          return json_object_of("err", w)
        end)
      end
      return mismatch(path, "a Result", v)
    end,
    nil,
    { kind = "result", error = err_schema, value = val_schema }
  )
end

function K.schemaField(label, schema)
  return { label, schema }
end

function K.schemaItem(schema)
  return schema
end

function K.schemaTupleOf(items)
  local n = #items
  return make_witness(
    "tuple",
    function(v, path)
      if not is_array_like(v) then
        return mismatch(path, "a tuple of " .. tostring(n), v)
      end
      local out = {}
      for i = 1, n do
        if i > #v then
          return schema_err(at_path(path, i - 1), "a missing key")
        end
        local r = items[i].decodeAt(v[i], at_path(path, i - 1))
        if is_err(r) then
          return r
        end
        out[i] = r[1]
      end
      if #v > n then
        return schema_err(at_path(path, n), "an unknown key")
      end
      return K.ok(out)
    end,
    function(v, path)
      if not is_array_like(v) then
        return mismatch(path, "a tuple of " .. tostring(n), v)
      end
      local out = {}
      for i = 1, n do
        if i > #v then
          return schema_err(at_path(path, i - 1), "a missing key")
        end
        local r = items[i].encodeAt(v[i], at_path(path, i - 1))
        if is_err(r) then
          return r
        end
        out[i] = r[1]
      end
      return K.ok(json_array(out))
    end,
    nil,
    { kind = "tuple", items = items }
  )
end

function K.schemaRecordOf(fields)
  local sorted = {}
  local known = {}
  for i = 1, #fields do
    sorted[i] = fields[i]
    known[fields[i][1]] = true
  end
  sort(sorted, function(a, b)
    return K.compare_strings(a[1], b[1]) < 0
  end)
  local count = #sorted
  return make_witness(
    "record",
    function(v, path)
      if not is_object_like(v, count == 0) then
        return mismatch(path, "an object", v)
      end
      local out = {}
      for i = 1, count do
        local name, item = sorted[i][1], sorted[i][2]
        if not obj_has(v, name) then
          return schema_err(at_path(path, name), "a missing key")
        end
        local r = item.decodeAt(obj_get(v, name), at_path(path, name))
        if is_err(r) then
          return r
        end
        out[name] = r[1]
      end
      local keys = obj_keys(v)
      for i = 1, #keys do
        local k = keys[i]
        if not known[k] then
          return schema_err(at_path(path, k), "an unknown key")
        end
      end
      return K.ok(out)
    end,
    function(v, path)
      if not is_object_like(v, count == 0) then
        return mismatch(path, "an object", v)
      end
      local out = json_object()
      for i = 1, count do
        local name, item = sorted[i][1], sorted[i][2]
        if not obj_has(v, name) then
          return schema_err(at_path(path, name), "a missing key")
        end
        local r = item.encodeAt(obj_get(v, name), at_path(path, name))
        if is_err(r) then
          return r
        end
        json_put(out, name, r[1])
      end
      return K.ok(out)
    end,
    nil,
    { kind = "record", fields = sorted }
  )
end

function K.schemaCase(ctor, fields)
  local cur = ctor
  while type(cur) == "function" do
    cur = cur(true)
  end
  return { tag = cur._tag, name = tag_prefix(cur._tag), fields = fields }
end

function K.schemaAdtOf(name, cases)
  local names = {}
  for i = 1, #cases do
    names[i] = cases[i].name
  end
  local expected_tags = "expected one of " .. concat(names, ", ")
  return make_witness(
    name,
    function(v, path)
      if not is_object_like(v, true) then
        return mismatch(path, "an object with a `_tag`", v)
      end
      local wire_tag = obj_get(v, "_tag")
      local selected = nil
      for i = 1, #cases do
        if cases[i].name == wire_tag then
          selected = cases[i]
          break
        end
      end
      if not selected then
        return schema_err(at_path(path, "_tag"), expected_tags)
      end
      local out = { _tag = selected.tag }
      local cfields = selected.fields
      for i = 1, #cfields do
        local key = "_" .. tostring(i - 1)
        if not obj_has(v, key) then
          return schema_err(at_path(path, key), "a missing key")
        end
        local r = cfields[i].decodeAt(obj_get(v, key), at_path(path, key))
        if is_err(r) then
          return r
        end
        out[i] = r[1]
      end
      return K.ok(out)
    end,
    function(v, path)
      if type(v) ~= "table" or type(v._tag) ~= "string" then
        return mismatch(path, "a " .. name, v)
      end
      local selected = nil
      for i = 1, #cases do
        if cases[i].tag == v._tag then
          selected = cases[i]
          break
        end
      end
      if not selected then
        return mismatch(path, "a " .. name, v)
      end
      local out = json_object_of("_tag", selected.name)
      local cfields = selected.fields
      for i = 1, #cfields do
        local key = "_" .. tostring(i - 1)
        local r = cfields[i].encodeAt(v[i], at_path(path, key))
        if is_err(r) then
          return r
        end
        json_put(out, key, r[1])
      end
      return K.ok(out)
    end,
    nil,
    { kind = "adt", cases = cases }
  )
end

function K.schemaLazyOf(name, get_thunk)
  local target = nil
  local function resolve()
    if target == nil then
      target = get_thunk(true)
    end
    return target
  end
  return make_witness(
    name,
    function(v, path)
      return resolve().decodeAt(v, path)
    end,
    function(v, path)
      return resolve().encodeAt(v, path)
    end,
    nil,
    { kind = "lazy", name = name, get = resolve }
  )
end

function K.schemaRecursive(name, of_fn)
  local made = nil
  local self_schema = K.schemaLazyOf(name, function(_)
    return made
  end)
  made = of_fn(self_schema)
  return made
end

function K.schemaUnboxed(schema)
  return schema
end

function K.schemaOpaque(name, reason)
  return make_witness(
    name,
    function(_, path)
      return schema_err(path, reason)
    end,
    function(_, path)
      return schema_err(path, reason)
    end,
    function(v, _)
      return K.ok(v)
    end,
    { kind = "opaque", reason = reason }
  )
end

function K.schemaRedacted(_)
  return K.schemaOpaque("redacted", "a Redacted value has no JSON form without an explicit policy")
end

function K.schemaLiterals(_, value_fn, values)
  local wires = {}
  local shown = {}
  for i = 1, #values do
    local w = type(value_fn) == "function" and value_fn(values[i]) or values[i]
    wires[i] = w
    shown[i] = K.jsonStringify(w)
  end
  local msg = "expected one of " .. concat(shown, ", ")
  return make_witness(
    "literals",
    function(v, path)
      if type(v) == "string" or type(v) == "number" then
        for i = 1, #wires do
          if v == wires[i] then
            return K.ok(values[i])
          end
        end
      end
      return schema_err(path, msg)
    end,
    function(v, path)
      for i = 1, #values do
        if K.equals(v, values[i]) then
          return K.ok(wires[i])
        end
      end
      return schema_err(path, msg)
    end,
    nil,
    { kind = "literals", values = wires, runtime_values = values }
  )
end

function K.schemaEnumTags(_, pairs_list)
  local names = {}
  for i = 1, #pairs_list do
    names[i] = pairs_list[i][1]
  end
  local msg = "expected one of " .. concat(names, ", ")
  return make_witness(
    "enum-tags",
    function(v, path)
      if not is_object_like(v, true) then
        return mismatch(path, "an object with a `_tag`", v)
      end
      local tag = obj_get(v, "_tag")
      for i = 1, #pairs_list do
        if pairs_list[i][1] == tag then
          return K.ok(pairs_list[i][2])
        end
      end
      return schema_err(at_path(path, "_tag"), msg)
    end,
    function(v, path)
      for i = 1, #pairs_list do
        if K.equals(pairs_list[i][2], v) then
          return K.ok(json_object_of("_tag", pairs_list[i][1]))
        end
      end
      return mismatch(path, "an enum value", v)
    end,
    nil,
    { kind = "enum-tags", pairs = pairs_list }
  )
end

function K.schemaRefinedOf(name, known_opt, base, parse)
  local known_str = is_some(known_opt) and known_opt[1] or nil
  local function check(v, path)
    local valid = base.value(v, path)
    if is_err(valid) then
      return valid
    end
    local parsed = parse(v)
    if is_ok(parsed) then
      return K.ok(v)
    end
    return schema_err(path, "not a valid " .. name)
  end
  return make_witness(
    name,
    function(v, path)
      local decoded = base.decodeAt(v, path)
      if is_err(decoded) then
        return decoded
      end
      return check(decoded[1], path)
    end,
    function(v, path)
      local valid = check(v, path)
      if is_err(valid) then
        return valid
      end
      return base.encodeAt(v, path)
    end,
    check,
    { kind = "refined", name = name, known = known_str, base = base }
  )
end

-- `Schema.arbitrary` (`schemaArbitrary`): matches `runtime/src/rt/effect/Arbitrary.ts`.

local ARB_CHARS = "abcdefghijklmnopqrstuvwxyz0123456789"

local function arb_choice(rng, count)
  return floor(rng() * count)
end

local function arb_word(rng, size)
  local cap = size < 12 and size or 12
  local max_n = (cap + 1) > 1 and (cap + 1) or 1
  local length = arb_choice(rng, max_n)
  local out = {}
  for i = 1, length do
    local idx = arb_choice(rng, 36) + 1
    out[i] = sub(ARB_CHARS, idx, idx)
  end
  return concat(out)
end

local function draw_from_schema(schema, rng, size, depth)
  if depth > 12 then
    return nil
  end
  if schema.gen ~= nil then
    local g = schema.gen
    local val = type(g) == "function" and g(rng) or g.draw(rng)
    return { value = val }
  end
  local node = schema.desc
  if node == nil then
    return nil
  end
  local next_size = (size - 1) > 0 and (size - 1) or 0
  local function next_draw(child)
    return draw_from_schema(child, rng, next_size, depth + 1)
  end
  local span = (size * 4 + 1) > 1 and (size * 4 + 1) or 1
  local kind = node.kind
  if kind == "number" then
    return { value = normalize_num(arb_choice(rng, span) - size) }
  elseif kind == "float32" then
    return { value = K.toFloat32(arb_choice(rng, span) - size) }
  elseif kind == "int" then
    return { value = normalize_num(arb_choice(rng, span) - size) }
  elseif kind == "int8" then
    return { value = arb_choice(rng, 256) - 128 }
  elseif kind == "int16" then
    return { value = arb_choice(rng, 65536) - 32768 }
  elseif kind == "uint8" then
    return { value = arb_choice(rng, 256) }
  elseif kind == "uint16" then
    return { value = arb_choice(rng, 65536) }
  elseif kind == "uint32" then
    return { value = arb_choice(rng, span) }
  elseif kind == "int64" or kind == "bigint" then
    return { value = K.big_of_int(arb_choice(rng, span) - size) }
  elseif kind == "uint64" then
    return { value = K.big_of_int(arb_choice(rng, span)) }
  elseif kind == "string" then
    return { value = arb_word(rng, size) }
  elseif kind == "bool" then
    return { value = rng() < 0.5 }
  elseif kind == "unit" then
    return { value = true }
  elseif kind == "unknown" then
    return { value = JSON_NULL }
  elseif kind == "never" or kind == "opaque" then
    return nil
  elseif kind == "literals" then
    local vs = node.runtime_values or node.values
    if #vs == 0 then
      return nil
    end
    return { value = vs[arb_choice(rng, #vs) + 1] }
  elseif kind == "enum-tags" then
    if #node.pairs == 0 then
      return nil
    end
    return { value = node.pairs[arb_choice(rng, #node.pairs) + 1][2] }
  elseif kind == "option" then
    if size == 0 or rng() < 0.35 then
      return { value = K.none }
    end
    local d = next_draw(node.item)
    return d ~= nil and { value = K.some(d.value) } or nil
  elseif kind == "list" then
    local cap = size < 5 and size or 5
    local max_n = (cap + 1) > 1 and (cap + 1) or 1
    local len = arb_choice(rng, max_n)
    local out = {}
    for i = 1, len do
      local d = next_draw(node.item)
      if d == nil then
        return nil
      end
      out[i] = d.value
    end
    return { value = out }
  elseif kind == "result" then
    local ok_branch = rng() < 0.5
    local d = next_draw(ok_branch and node.value or node.error)
    if d == nil then
      return nil
    end
    return { value = ok_branch and K.ok(d.value) or K.err(d.value) }
  elseif kind == "tuple" then
    local out = {}
    for i = 1, #node.items do
      local d = next_draw(node.items[i])
      if d == nil then
        return nil
      end
      out[i] = d.value
    end
    return { value = out }
  elseif kind == "record" then
    local out = {}
    for i = 1, #node.fields do
      local f = node.fields[i]
      local d = next_draw(f[2])
      if d == nil then
        return nil
      end
      out[f[1]] = d.value
    end
    return { value = out }
  elseif kind == "adt" then
    if #node.cases == 0 then
      return nil
    end
    local selected = node.cases[arb_choice(rng, #node.cases) + 1]
    local out = { _tag = selected.tag }
    for i = 1, #selected.fields do
      local d = next_draw(selected.fields[i])
      if d == nil then
        return nil
      end
      out[i] = d.value
    end
    return { value = out }
  elseif kind == "lazy" then
    return next_draw(node.get())
  elseif kind == "refined" then
    for _ = 1, 100 do
      local d = next_draw(node.base)
      if d ~= nil and is_ok(schema.value(d.value, "")) then
        return d
      end
    end
    return nil
  elseif kind == "transform" and node.refusal == nil then
    local d = next_draw(node.from)
    if d == nil then
      return nil
    end
    local wire = node.from.encode(d.value)
    if is_err(wire) then
      return nil
    end
    local dec = schema.decode(wire[1])
    return is_ok(dec) and { value = dec[1] } or nil
  elseif kind == "entries" then
    for _ = 1, 20 do
      local obj = json_object()
      local count = arb_choice(rng, (size + 1) > 1 and (size + 1) or 1)
      for i = 1, count do
        local d = next_draw(node.value)
        if d == nil then
          return nil
        end
        local wire = node.value.encode(d.value)
        if is_err(wire) then
          return nil
        end
        json_put(obj, "k" .. tostring(i - 1), wire[1])
      end
      local dec = schema.decode(obj)
      if is_ok(dec) then
        return { value = dec[1] }
      end
    end
    return nil
  end
  return nil
end

function K.schemaArbitrary(schema)
  return function(rng)
    local d = draw_from_schema(schema, rng, 4, 0)
    if d == nil then
      K.defect("Schema.arbitrary: this schema needs an explicit generator (Schema.with_generator)")
    end
    return d.value
  end
end
