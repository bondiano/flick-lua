-- The Lua primitive kernel: lists, record rows, and the tests a test module
-- builds. A list is a table of its elements from 1; no element is `nil`
-- (`Unit` is `true`), so `#` is its length. A record is a table of its
-- labels.
local _, ns = ...
local K = ns.k

local error, pairs, type = error, pairs, type
local co_create, co_resume, co_yield = coroutine.create, coroutine.resume, coroutine.yield
local floor = math.floor
local sort = table.sort

-- `identity` and `NonEmpty` helpers (`flick:rt`).
function K.identity(x)
  return x
end

function K.listSingleton(x)
  return { x }
end

function K.nonEmptyFromList(xs)
  if #xs > 0 then
    return K.some(xs)
  end
  return K.none
end

function K.nonEmptyCons(x, xs)
  local out = { x }
  for i = 1, #xs do
    out[i + 1] = xs[i]
  end
  return out
end

function K.nonEmptyHead(xs)
  return xs[1]
end

-- `List.length`.
function K.listLength(xs)
  return #xs
end

-- `List.get`: the element at `i`, counting from 0, if any.
function K.listGet(i, xs)
  if i >= 0 and i < #xs and floor(i) == i then
    return K.some(xs[i + 1])
  end
  return K.none
end

-- `List.initialize`: `[f 0, …, f (n - 1)]`, calling `f` in that order.
function K.listInitialize(n, f)
  local out = {}
  for i = 0, n - 1 do
    out[i + 1] = f(i)
  end
  return out
end

-- `++` on lists.
function K.list_concat(xs, ys)
  local out, n = {}, #xs
  for i = 1, n do
    out[i] = xs[i]
  end
  for i = 1, #ys do
    out[n + i] = ys[i]
  end
  return out
end

-- Record rows. Each function takes the dictionaries of its constraints
-- first; only `Project`'s holds what it needs, the labels of the narrower
-- record.

local function copy(r)
  local out = {}
  for label, value in pairs(r) do
    out[label] = value
  end
  return out
end

-- `Record.get`.
function K.recordGet(_, label, r)
  return r[label]
end

-- `Record.extend`.
function K.recordExtend(_, _, label, value, r)
  local out = copy(r)
  out[label] = value
  return out
end

-- `Record.remove`.
function K.recordRemove(_, label, r)
  local out = copy(r)
  out[label] = nil
  return out
end

-- `Record.project`: the fields of the labels the dictionary lists.
function K.recordProject(labels, r)
  local out = {}
  for i = 1, #labels do
    out[labels[i]] = r[labels[i]]
  end
  return out
end

-- `Record.merge_disjoint`.
function K.recordMergeDisjoint(_, a, b)
  local out = copy(a)
  for label, value in pairs(b) do
    out[label] = value
  end
  return out
end

-- `Record.labels`: in canonical order, by UTF-16 code units.
function K.recordLabels(_, r)
  local out = {}
  for label in pairs(r) do
    out[#out + 1] = label
  end
  sort(out, function(a, b)
    return K.compare_strings(a, b) < 0
  end)
  return out
end

-- `Test.test`, `Test.group`, `Test.skip` and `Test.only`: the tree the
-- runner walks, as the JS runtime's `testing.ts` builds it.

function K.testPure(name, body)
  return { kind = "pure", name = name, body = body }
end

-- An effect test: the runner reports it skipped and never runs its task,
-- which the backend does not generate.
function K.testEffect(name)
  return { kind = "effect", name = name }
end

function K.testGroup(name, tests)
  return { kind = "group", name = name, tests = tests }
end

local function marked(test, mode)
  local out = {}
  for key, value in pairs(test) do
    out[key] = value
  end
  out.mode = mode
  return out
end

function K.testSkip(test)
  return marked(test, "skip")
end

function K.testOnly(test)
  return marked(test, "only")
end

-- `Record` dictionary helpers (`flick:Record`).
K.Record = {
  fromEntries = function(entries)
    local out = {}
    for i = 1, #entries do
      local pair = entries[i]
      out[pair[1]] = pair[2]
    end
    return out
  end,
  get = function(key, rec)
    local v = rec[key]
    if v ~= nil then
      return K.some(v)
    end
    return K.none
  end,
}

-- Lazy, restartable sequences (`Seq`, `flick:rt`).
-- A `Seq` is either a `List` (dense 1-indexed table) or `{ _seq = open }`,
-- where `open()` returns a fresh pull function returning `SEQ_DONE` at end.

local SEQ_DONE = {}
local SEQ_SKIP = {}
local GEN_YIELD = {}
K.seqDone = SEQ_DONE
K.seqSkip = SEQ_SKIP

local function seq_is_none(opt)
  return opt == K.none or (type(opt) == "table" and K.none ~= nil and opt._tag == K.none._tag)
end

local function seq_trunc(n)
  if n ~= n then
    return 0
  end
  if n >= 0 then
    return floor(n)
  end
  return -floor(-n)
end
K.seqTrunc = seq_trunc

local function empty_iter()
  return SEQ_DONE
end

local function make_seq(open)
  return { _seq = open }
end

local function open_seq(s)
  if type(s) == "table" and s._seq ~= nil then
    return s._seq()
  end
  local i, n = 0, #s
  return function()
    i = i + 1
    if i <= n then
      return s[i]
    end
    return SEQ_DONE
  end
end
K.seqOpen = open_seq

function K.seqStep(open_src, step_fn, limit)
  local has_limit = limit ~= nil
  local max_items = has_limit and seq_trunc(limit) or 0
  return make_seq(function()
    if has_limit and not (max_items > 0) then
      return empty_iter
    end
    local next_x = nil
    local count = 0
    local done = false
    return function()
      if done then
        return SEQ_DONE
      end
      if next_x == nil then
        next_x = open_seq(open_src())
      end
      while true do
        local x = next_x()
        if x == SEQ_DONE then
          done = true
          return SEQ_DONE
        end
        local v = step_fn(x)
        if v ~= SEQ_SKIP then
          if has_limit then
            count = count + 1
            if count >= max_items then
              done = true
            end
          end
          return v
        end
      end
    end
  end)
end

function K.seqGen(gen, limit, sync)
  local has_limit = limit ~= nil
  local max_items = has_limit and seq_trunc(limit) or 0
  local captured_ctx = nil
  if sync and K.rt_state_get ~= nil then
    captured_ctx = (K.rt_state_get())
  end
  return make_seq(function()
    if has_limit and not (max_items > 0) then
      return empty_iter
    end
    local co = nil
    local count = 0
    local done = false
    local step_ctx = captured_ctx
    local function yield_item(v)
      co_yield(GEN_YIELD, v)
    end
    return function()
      if done then
        return SEQ_DONE
      end
      if co == nil then
        co = co_create(function()
          gen(yield_item)
        end)
      end
      local prev_ctx, prev_owner, prev_ev, prev_pd
      if K.rt_state_get ~= nil then
        prev_ctx, prev_owner, prev_ev, prev_pd = K.rt_state_get()
        if sync then
          K.rt_state_set(step_ctx, prev_owner, prev_ev, prev_pd + 1)
        else
          K.rt_state_set(prev_ctx, prev_owner, prev_ev, prev_pd + 1)
        end
      end
      local ok, tag, val = co_resume(co)
      if K.rt_state_set ~= nil then
        if sync then
          step_ctx = (K.rt_state_get())
        end
        K.rt_state_set(prev_ctx, prev_owner, prev_ev, prev_pd)
      end
      if not ok then
        done = true
        error(tag, 0)
      end
      if tag == GEN_YIELD then
        if has_limit then
          count = count + 1
          if count >= max_items then
            done = true
          end
        end
        return val
      end
      done = true
      return SEQ_DONE
    end
  end)
end

function K.seqOfList(xs)
  return xs
end

function K.seqFrom(n)
  return make_seq(function()
    local i, done = n, false
    return function()
      if done then
        return SEQ_DONE
      end
      local v = i
      if i + 1 == i then
        done = true
      else
        i = i + 1
      end
      return v
    end
  end)
end

function K.seqRangeBy(start, finish, step)
  return make_seq(function()
    if step == 0 or step ~= step then
      return empty_iter
    end
    local i, done = start, false
    return function()
      if done then
        return SEQ_DONE
      end
      if step > 0 then
        if not (i < finish) then
          done = true
          return SEQ_DONE
        end
      else
        if not (i > finish) then
          done = true
          return SEQ_DONE
        end
      end
      local v = i
      if i + step == i then
        done = true
      else
        i = i + step
      end
      return v
    end
  end)
end

function K.seqRange(start, finish)
  return K.seqRangeBy(start, finish, 1)
end

function K.seqRangeTo(start, finish)
  return make_seq(function()
    local i, done = start, false
    return function()
      if done or not (i <= finish) then
        done = true
        return SEQ_DONE
      end
      local v = i
      if i == finish or i + 1 == i then
        done = true
      else
        i = i + 1
      end
      return v
    end
  end)
end

function K.seqIterate(f, x)
  return make_seq(function()
    local started, v = false, x
    return function()
      if not started then
        started = true
        return v
      end
      v = f(v)
      return v
    end
  end)
end

function K.seqRepeat(x)
  return make_seq(function()
    return function()
      return x
    end
  end)
end

function K.seqCycle(xs)
  return make_seq(function()
    local n = #xs
    if n == 0 then
      return empty_iter
    end
    local i = 0
    return function()
      i = i + 1
      if i > n then
        i = 1
      end
      return xs[i]
    end
  end)
end

function K.seqUnfold(f, s)
  return make_seq(function()
    local state, done = s, false
    return function()
      if done then
        return SEQ_DONE
      end
      local o = f(state)
      if seq_is_none(o) then
        done = true
        return SEQ_DONE
      end
      local pair = o[1]
      state = pair[2]
      return pair[1]
    end
  end)
end

function K.seqAppend(xs, ys)
  return make_seq(function()
    local first = open_seq(xs)
    local second = nil
    return function()
      if first ~= nil then
        local x = first()
        if x ~= SEQ_DONE then
          return x
        end
        first = nil
        second = open_seq(ys)
      end
      return second()
    end
  end)
end

function K.seqMap2(f, xs, ys)
  return make_seq(function()
    local next_x = open_seq(xs)
    local next_y = nil
    local cur_x = nil
    return function()
      while true do
        if next_y == nil then
          cur_x = next_x()
          if cur_x == SEQ_DONE then
            return SEQ_DONE
          end
          next_y = open_seq(ys)
        end
        local y = next_y()
        if y ~= SEQ_DONE then
          return f(cur_x)(y)
        end
        next_y = nil
      end
    end
  end)
end

function K.seqMap(f, xs)
  return make_seq(function()
    local next_x = open_seq(xs)
    return function()
      local x = next_x()
      if x == SEQ_DONE then
        return SEQ_DONE
      end
      return f(x)
    end
  end)
end

function K.seqFilter(p, xs)
  return make_seq(function()
    local next_x = open_seq(xs)
    return function()
      while true do
        local x = next_x()
        if x == SEQ_DONE then
          return SEQ_DONE
        end
        if p(x) then
          return x
        end
      end
    end
  end)
end

function K.seqFilterMap(f, xs)
  return make_seq(function()
    local next_x = open_seq(xs)
    return function()
      while true do
        local x = next_x()
        if x == SEQ_DONE then
          return SEQ_DONE
        end
        local o = f(x)
        if not seq_is_none(o) then
          return o[1]
        end
      end
    end
  end)
end

function K.seqFlatMap(f, xs)
  return make_seq(function()
    local next_x = open_seq(xs)
    local inner = nil
    return function()
      while true do
        if inner ~= nil then
          local y = inner()
          if y ~= SEQ_DONE then
            return y
          end
          inner = nil
        end
        local x = next_x()
        if x == SEQ_DONE then
          return SEQ_DONE
        end
        inner = open_seq(f(x))
      end
    end
  end)
end

function K.seqTake(n, xs)
  return make_seq(function()
    local left = seq_trunc(n)
    if not (left > 0) then
      return empty_iter
    end
    local next_x = open_seq(xs)
    return function()
      if left <= 0 then
        return SEQ_DONE
      end
      local x = next_x()
      if x == SEQ_DONE then
        left = 0
        return SEQ_DONE
      end
      left = left - 1
      return x
    end
  end)
end

function K.seqTakeWhile(p, xs)
  return make_seq(function()
    local next_x = open_seq(xs)
    local done = false
    return function()
      if done then
        return SEQ_DONE
      end
      local x = next_x()
      if x == SEQ_DONE or not p(x) then
        done = true
        return SEQ_DONE
      end
      return x
    end
  end)
end

function K.seqDrop(n, xs)
  return make_seq(function()
    local skip = seq_trunc(n)
    local next_x = open_seq(xs)
    return function()
      while skip > 0 do
        local x = next_x()
        if x == SEQ_DONE then
          skip = 0
          return SEQ_DONE
        end
        skip = skip - 1
      end
      return next_x()
    end
  end)
end

function K.seqDropWhile(p, xs)
  return make_seq(function()
    local next_x = open_seq(xs)
    local dropping = true
    return function()
      while dropping do
        local x = next_x()
        if x == SEQ_DONE then
          dropping = false
          return SEQ_DONE
        end
        if not p(x) then
          dropping = false
          return x
        end
      end
      return next_x()
    end
  end)
end

function K.seqZipWith(f, xs, ys)
  return make_seq(function()
    local next_x = open_seq(xs)
    local next_y = open_seq(ys)
    local done = false
    return function()
      if done then
        return SEQ_DONE
      end
      local x = next_x()
      if x == SEQ_DONE then
        done = true
        return SEQ_DONE
      end
      local y = next_y()
      if y == SEQ_DONE then
        done = true
        return SEQ_DONE
      end
      return f(x)(y)
    end
  end)
end

function K.seqZip(xs, ys)
  return make_seq(function()
    local next_x = open_seq(xs)
    local next_y = open_seq(ys)
    local done = false
    return function()
      if done then
        return SEQ_DONE
      end
      local x = next_x()
      if x == SEQ_DONE then
        done = true
        return SEQ_DONE
      end
      local y = next_y()
      if y == SEQ_DONE then
        done = true
        return SEQ_DONE
      end
      return { x, y }
    end
  end)
end

function K.seqEnumerate(xs)
  return K.seqZip(K.seqFrom(0), xs)
end

function K.seqScan(f, init, xs)
  return make_seq(function()
    local started, acc, next_x = false, init, nil
    return function()
      if not started then
        started = true
        return acc
      end
      if next_x == nil then
        next_x = open_seq(xs)
      end
      local x = next_x()
      if x == SEQ_DONE then
        return SEQ_DONE
      end
      acc = f(acc)(x)
      return acc
    end
  end)
end

function K.seqChunks(n, xs)
  return make_seq(function()
    if not (n > 0) then
      return empty_iter
    end
    local next_x = open_seq(xs)
    local done = false
    return function()
      if done then
        return SEQ_DONE
      end
      local chunk, len = {}, 0
      while len < n do
        local x = next_x()
        if x == SEQ_DONE then
          done = true
          break
        end
        len = len + 1
        chunk[len] = x
      end
      if len == 0 then
        return SEQ_DONE
      end
      return chunk
    end
  end)
end

function K.seqWindows(n, xs)
  return make_seq(function()
    if not (n > 0) then
      return empty_iter
    end
    local next_x = open_seq(xs)
    local win, len, done = {}, 0, false
    return function()
      if done then
        return SEQ_DONE
      end
      if len == n then
        local x = next_x()
        if x == SEQ_DONE then
          done = true
          return SEQ_DONE
        end
        for i = 1, n - 1 do
          win[i] = win[i + 1]
        end
        win[n] = x
      else
        while len < n do
          local x = next_x()
          if x == SEQ_DONE then
            done = true
            return SEQ_DONE
          end
          len = len + 1
          win[len] = x
        end
      end
      local out = {}
      for i = 1, n do
        out[i] = win[i]
      end
      return out
    end
  end)
end

function K.seqToList(xs)
  local next_x = open_seq(xs)
  local out, n = {}, 0
  while true do
    local x = next_x()
    if x == SEQ_DONE then
      return out
    end
    n = n + 1
    out[n] = x
  end
end

function K.seqFold(f, init, xs)
  local next_x = open_seq(xs)
  local acc = init
  while true do
    local x = next_x()
    if x == SEQ_DONE then
      return acc
    end
    acc = f(acc)(x)
  end
end

function K.seqAny(p, xs)
  local next_x = open_seq(xs)
  while true do
    local x = next_x()
    if x == SEQ_DONE then
      return false
    end
    if p(x) then
      return true
    end
  end
end

function K.seqAll(p, xs)
  local next_x = open_seq(xs)
  while true do
    local x = next_x()
    if x == SEQ_DONE then
      return true
    end
    if not p(x) then
      return false
    end
  end
end

function K.seqFind(p, xs)
  local next_x = open_seq(xs)
  while true do
    local x = next_x()
    if x == SEQ_DONE then
      return K.none
    end
    if p(x) then
      return K.some(x)
    end
  end
end

function K.seqFirst(xs)
  local next_x = open_seq(xs)
  local x = next_x()
  if x == SEQ_DONE then
    return K.none
  end
  return K.some(x)
end

function K.seqEachEffect(f, xs)
  local next_x = open_seq(xs)
  while true do
    local x = next_x()
    if x == SEQ_DONE then
      return true
    end
    f(x)
  end
end

function K.seqFoldEffect(f, init, xs)
  local next_x = open_seq(xs)
  local acc = init
  while true do
    local x = next_x()
    if x == SEQ_DONE then
      return acc
    end
    acc = f(acc)(x)
  end
end
