-- Persistent Lua 5.1 / LuaJIT REPL session driver.
-- Speaks the versioned framed CBOR stdio protocol (`flick:backend/session@0.1.0`),
-- loads incremental phrase chunks into a persistent session namespace table `ns`,
-- captures `print`/`io.write` stdout per phrase, catches runtime errors via
-- `xpcall` + source-mapped tracebacks, and encodes results as `#1012` WireValue.
local proto_in = io.stdin
local proto_out = io.stdout
local raw_stderr = io.stderr

local CBOR = assert(loadfile("_flick/repl-cbor.lua"))()
local make_value = assert(loadfile("_flick/repl-value.lua"))()
local Value = make_value(CBOR)
local SourceMap = assert(loadfile("_flick/repl-sourcemap.lua"))()

local protocol_version = CBOR.PROTOCOL_VERSION
if arg then
  for i = 1, #arg do
    if arg[i] == "--protocol-version" and arg[i + 1] then
      local parsed = tonumber(arg[i + 1])
      if parsed then
        protocol_version = parsed
      end
    end
  end
end

-- Per-phrase stdout/stderr capture; never lets user output corrupt framed stdout.
local active_capture = nil

local function capture_stdout(text)
  if active_capture then
    active_capture.stdout[#active_capture.stdout + 1] = text
  else
    raw_stderr:write(text)
  end
end

_G.print = function(...)
  local n = select("#", ...)
  local parts = {}
  for i = 1, n do
    parts[i] = tostring(select(i, ...))
  end
  capture_stdout(table.concat(parts, "\t") .. "\n")
end

io.write = function(...)
  local n = select("#", ...)
  local parts = {}
  for i = 1, n do
    parts[i] = tostring(select(i, ...))
  end
  capture_stdout(table.concat(parts))
  return io.stdout
end

-- Persistent session namespace and Lua primitive kernel.
local ns = {}
local KERNEL_CHUNKS = {
  "core",
  "strings",
  "lists",
  "bytes",
  "numbers",
  "bigint",
  "widths",
  "testing",
  "ffi",
  "cause",
  "runtime",
  "stdlib_rt",
  "sched",
  "json",
  "json_patch",
  "schema_core",
  "schema",
  "schema_fln",
  "codec",
  "schema_export",
  "codec_strings",
  "codec_more",
}
for i = 1, #KERNEL_CHUNKS do
  assert(loadfile("_flick/lua-kernel/" .. KERNEL_CHUNKS[i] .. ".lua"))(nil, ns)
end

local loaded = {}
local ran_deps = {}

local function send(message)
  CBOR.write_frame(proto_out, message)
end

local function error_handler(err)
  local tb = debug.traceback(tostring(err), 2)
  return SourceMap.rewrite_traceback(tb)
end

local function load_deps(path)
  local f = io.open(path .. ".deps", "r")
  if not f then
    return {}, nil
  end
  local deps = {}
  for line in f:lines() do
    local dep_path = string.match(line, "^%s*(.-)%s*$")
    if dep_path ~= "" and not ran_deps[dep_path] then
      local chunk, err = loadfile(dep_path)
      if not chunk then
        f:close()
        return nil, SourceMap.rewrite_traceback(tostring(err))
      end
      deps[#deps + 1] = { path = dep_path, fn = chunk }
    end
  end
  f:close()
  return deps, nil
end

local function handle_load(msg)
  local deps, dep_err = load_deps(msg.path)
  if dep_err then
    send({ op = "error", message = dep_err })
    return
  end
  local chunk, err = loadfile(msg.path)
  if not chunk then
    send({ op = "error", message = SourceMap.rewrite_traceback(tostring(err)) })
    return
  end
  loaded[msg.phrase_id] = {
    chunk = chunk,
    path = msg.path,
    module = msg.module,
    deps = deps,
    ran = false,
  }
  send({ op = "loaded", phrase_id = msg.phrase_id })
end

local function handle_eval(msg)
  local started = os.clock()
  local rec = loaded[msg.phrase_id]
  if not rec then
    send({ op = "error", message = "phrase " .. tostring(msg.phrase_id) .. " was not loaded before eval" })
    return
  end

  local cap = { stdout = {}, stderr = {} }
  active_capture = cap

  local outcome
  local ok, err = xpcall(function()
    for i = 1, #rec.deps do
      local dep = rec.deps[i]
      if not ran_deps[dep.path] then
        dep.fn(nil, ns)
        ran_deps[dep.path] = true
      end
    end
    if not rec.ran then
      rec.chunk(nil, ns)
      rec.ran = true
    end

    local mod = ns[rec.module]
    if msg.entry == nil then
      outcome = { status = "declaration" }
      return
    end
    if type(mod) ~= "table" or mod[msg.entry] == nil then
      outcome = {
        status = "fault",
        message = "export `" .. tostring(msg.entry) .. "` not found in " .. tostring(msg.module),
      }
      return
    end

    local raw = mod[msg.entry]
    local action = msg.action
    if action == "let_bang" then
      local val = raw
      if (msg.entry == "__repl_eval_let_bang" or msg.is_task) and type(raw) == "function" then
        val = raw(true)
      end
      local commit = mod.__repl_let_bang_commit
      if type(commit) == "function" then
        commit(val)
      end
      outcome = { status = "declaration" }
      return
    end

    local val = raw
    if (msg.entry == "__repl_eval_it" or msg.is_task) and type(raw) == "function" then
      val = raw(true)
    end

    local wire_value = nil
    if msg.show_entry and type(mod[msg.show_entry]) == "function" then
      local shown = mod[msg.show_entry](val)
      if type(shown) == "string" then
        wire_value = { kind = "shown", text = shown }
      end
    end
    if wire_value == nil then
      wire_value = Value.encode(val, msg.expected_type, msg.limits, ns.k)
    end
    outcome = { status = "value", value = wire_value }
  end, error_handler)

  active_capture = nil

  if not ok then
    ns[rec.module] = nil
    outcome = { status = "fault", message = tostring(err) }
  end

  local elapsed_ms = math.floor((os.clock() - started) * 1000 + 0.5)
  send({
    op = "result",
    phrase_id = msg.phrase_id,
    outcome = outcome,
    stdout = table.concat(cap.stdout),
    stderr = table.concat(cap.stderr),
    elapsed_ms = elapsed_ms,
  })
end

while true do
  local msg, err = CBOR.read_frame(proto_in)
  if err == "eof" then
    os.exit(0)
  elseif err then
    send({ op = "error", message = err })
  elseif type(msg) ~= "table" or type(msg.op) ~= "string" then
    send({ op = "error", message = "invalid host protocol frame" })
  elseif msg.op == "hello" then
    send({ op = "ready", protocol_version = protocol_version })
  elseif msg.op == "load" then
    handle_load(msg)
  elseif msg.op == "eval" then
    handle_eval(msg)
  elseif msg.op == "ping" then
    send({ op = "pong", seq = msg.seq })
  elseif msg.op == "interrupt" then
    -- Synchronous Lua evaluation is terminated by the host after interrupt grace
    -- when stuck in a tight loop; idle interrupts are safely ignored.
  elseif msg.op == "shutdown" then
    os.exit(0)
  else
    send({ op = "error", message = "unknown host op: " .. tostring(msg.op) })
  end
end
