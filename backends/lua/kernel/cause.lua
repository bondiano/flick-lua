-- Flick runtime causes, outcomes (Exit), unwinding signals, and Cause/Exit APIs.
-- Implements `docs/formal/runtime.md` section 2 (combine, concat, elect, recover).
-- Portable Lua 5.1: uses only globals present in every host profile snapshot.
local _, ns = ...
local K = ns.k

local error, setmetatable, tostring, type = error, setmetatable, tostring, type
local concat = table.concat
local gsub = string.gsub

-- Tag table for internal runtime exceptions so `pcall` separates typed failures
-- and handler unwinding signals from raw Lua / kernel defects.
local RAISE_TAG = {}
local RAISE_MT = {
  __tostring = function(self)
    return K.Cause.flickPretty(self.cause)
  end,
}
local SIGNAL_TAG = {}

local function fail_reason(err)
  return { _tag = "Fail", error = err }
end

local function die_reason(defect, thrown)
  return { _tag = "Die", defect = defect, thrown = thrown or false }
end

local function int_reason(fid)
  return { _tag = "Interrupt", fiberId = fid }
end

local EMPTY_CAUSE = { reasons = {} }

local function from_reasons(reasons)
  return { reasons = reasons }
end

local function is_signal(v)
  return type(v) == "table" and v._rt_sig == SIGNAL_TAG
end
K.rt_is_signal = is_signal

local function is_signal_reason(r)
  if r._tag == "Fail" then
    return is_signal(r.error)
  elseif r._tag == "Die" then
    return is_signal(r.defect)
  end
  return false
end

local function has_real_die(c)
  local rs = c.reasons
  for i = 1, #rs do
    if rs[i]._tag == "Die" and not is_signal(rs[i].defect) then
      return true
    end
  end
  return false
end
K.rt_has_real_die = has_real_die

local function has_fails(c)
  local rs = c.reasons
  for i = 1, #rs do
    if rs[i]._tag == "Fail" and not is_signal(rs[i].error) then
      return true
    end
  end
  return false
end

local function has_dies(c)
  local rs = c.reasons
  for i = 1, #rs do
    if rs[i]._tag == "Die" then
      return true
    end
  end
  return false
end

local function has_interrupts(c)
  local rs = c.reasons
  for i = 1, #rs do
    if rs[i]._tag == "Interrupt" then
      return true
    end
  end
  return false
end

local function has_interrupts_only(c)
  local rs = c.reasons
  if #rs == 0 then
    return false
  end
  for i = 1, #rs do
    if rs[i]._tag ~= "Interrupt" then
      return false
    end
  end
  return true
end

local function unwinds(c)
  local rs = c.reasons
  for i = 1, #rs do
    if rs[i]._tag == "Fail" and is_signal(rs[i].error) then
      return true
    end
  end
  return false
end
K.rt_unwinds = unwinds

local function strip_signals(c)
  local rs = c.reasons
  local out = {}
  local changed = false
  for i = 1, #rs do
    if is_signal_reason(rs[i]) then
      changed = true
    else
      out[#out + 1] = rs[i]
    end
  end
  if not changed then
    return c
  end
  return from_reasons(out)
end
K.rt_strip_signals = strip_signals

local function same_reason(a, b)
  if a._tag ~= b._tag then
    return false
  end
  if a._tag == "Fail" then
    return K.equals(a.error, b.error)
  elseif a._tag == "Interrupt" then
    return a.fiberId == b.fiberId
  end
  if a.thrown or b.thrown then
    return a == b
  end
  return K.equals(a.defect, b.defect)
end

-- `c ⊕ c'`: join with structural deduplication.
local function cause_combine(a, b)
  if #a.reasons == 0 then
    return b
  end
  if #b.reasons == 0 then
    return a
  end
  local out = {}
  local function add_all(rs)
    for i = 1, #rs do
      local r = rs[i]
      local dup = false
      for j = 1, #out do
        if same_reason(out[j], r) then
          dup = true
          break
        end
      end
      if not dup then
        out[#out + 1] = r
      end
    end
  end
  add_all(a.reasons)
  add_all(b.reasons)
  return from_reasons(out)
end
K.rt_cause_combine = cause_combine

-- `c ⧺ c'`: join keeping repeats.
local function cause_concat(a, b)
  if #a.reasons == 0 then
    return b
  end
  if #b.reasons == 0 then
    return a
  end
  local out = {}
  for i = 1, #a.reasons do
    out[#out + 1] = a.reasons[i]
  end
  for i = 1, #b.reasons do
    out[#out + 1] = b.reasons[i]
  end
  return from_reasons(out)
end
K.rt_cause_concat = cause_concat

-- `dies c`: turn every typed Fail into Die and drop unwinding signals.
local function cause_dies(c)
  local rs = c.reasons
  local out = {}
  for i = 1, #rs do
    local r = rs[i]
    if not is_signal_reason(r) then
      if r._tag == "Fail" then
        out[#out + 1] = die_reason(r.error, false)
      else
        out[#out + 1] = r
      end
    end
  end
  return from_reasons(out)
end
K.rt_cause_dies = cause_dies

-- `elect c`: if `c` carries any real Die, turn typed failures into Die and drop signals.
local function cause_elect(c)
  if has_real_die(c) then
    return cause_dies(c)
  end
  return c
end
K.rt_cause_elect = cause_elect

local function defect_text(d)
  if type(d) == "string" then
    return (gsub(d, "^[^\n]-:%d+: ", "", 1))
  end
  return K.show(d)
end
K.rt_defect_text = defect_text

-- Raises a structured Flick cause without Lua chunk/line prefix pollution.
local function rt_raise(cause)
  error(setmetatable({ _rt = RAISE_TAG, cause = cause }, RAISE_MT), 0)
end
K.rt_raise = rt_raise

function K.rt_fail(err)
  rt_raise(from_reasons({ fail_reason(err) }))
end

function K.rt_die(msg)
  rt_raise(from_reasons({ die_reason(msg, false) }))
end

function K.rt_signal(token, arm, cause, discontinue)
  return {
    _rt_sig = SIGNAL_TAG,
    token = token,
    arm = arm,
    cause = cause,
    discontinue = discontinue or false,
  }
end

function K.rt_raise_signal(sig)
  rt_raise(from_reasons({ fail_reason(sig) }))
end

function K.rt_signal_of(cause, token)
  local rs = cause.reasons
  for i = 1, #rs do
    local r = rs[i]
    if r._tag == "Fail" and is_signal(r.error) and r.error.token == token then
      return r.error
    end
  end
  return nil
end

function K.rt_cause_of(thrown)
  if type(thrown) == "table" and thrown._rt == RAISE_TAG then
    return thrown.cause
  end
  return from_reasons({ die_reason(defect_text(thrown), true) })
end

-- First recoverable typed error when no real Die is present (`docs/formal/runtime.md §2.3`).
function K.rt_primary_fail(c)
  if has_real_die(c) then
    return false, nil
  end
  local rs = c.reasons
  for i = 1, #rs do
    local r = rs[i]
    if r._tag == "Fail" and not is_signal(r.error) then
      return true, r.error
    end
  end
  return false, nil
end

local function exit_ok(v)
  return { _rt = "exit", ok = true, value = v }
end
K.rt_exit_ok = exit_ok

local function exit_fail(cause)
  return { _rt = "exit", ok = false, cause = cause }
end
K.rt_exit_fail = exit_fail

-- Cleans an exit observed by user code: real defects strip signals; pure unwinding re-raises.
function K.rt_clean_exit(ex)
  if ex.ok then
    return ex
  end
  local c = ex.cause
  if has_real_die(c) then
    local s = strip_signals(c)
    return s == c and ex or exit_fail(s)
  end
  if unwinds(c) then
    rt_raise(c)
  end
  return ex
end

-- `from_result` (`flick:rt`)
function K.fromResult(r)
  if K.ok ~= nil and type(r) == "table" and r._tag == K.ok(true)._tag then
    return r[1]
  end
  K.rt_fail(r[1])
end

function K.exitValue(ex)
  if ex.ok then
    return K.some(ex.value)
  end
  return K.none
end

function K.exitFailure(ex)
  if ex.ok then
    return K.none
  end
  return K.some(ex.cause)
end

-- Cause module (`flick:Cause`)
local Cause = {}
K.Cause = Cause

Cause.flickEmpty = EMPTY_CAUSE
function Cause.flickFail(e)
  return from_reasons({ fail_reason(e) })
end
function Cause.flickDie(msg)
  return from_reasons({ die_reason(msg, false) })
end
function Cause.flickInterrupt(fid)
  return from_reasons({ int_reason(K.is_none(fid) and nil or fid[1]) })
end
function Cause.flickFromReasons(rs)
  return from_reasons(K.copy_list(rs))
end
function Cause.flickReasons(c)
  return K.copy_list(c.reasons)
end
Cause.makeFailReason = fail_reason
function Cause.makeDieReason(msg)
  return die_reason(msg, false)
end
function Cause.flickMakeInterruptReason(fid)
  return int_reason(K.is_none(fid) and nil or fid[1])
end
function Cause.isFailReason(r)
  return r._tag == "Fail"
end
function Cause.isDieReason(r)
  return r._tag == "Die"
end
function Cause.isInterruptReason(r)
  return r._tag == "Interrupt"
end
Cause.flickHasInterruptsOnly = has_interrupts_only
Cause.flickHasFails = has_fails
Cause.flickHasDies = has_dies
Cause.flickHasInterrupts = has_interrupts
function Cause.flickCombine(b, a)
  return cause_combine(a, b)
end
function Cause.flickFindFail(c)
  for i = 1, #c.reasons do
    if c.reasons[i]._tag == "Fail" and not is_signal(c.reasons[i].error) then
      return K.ok(c.reasons[i])
    end
  end
  return K.err(c)
end
function Cause.flickFindError(c)
  for i = 1, #c.reasons do
    if c.reasons[i]._tag == "Fail" and not is_signal(c.reasons[i].error) then
      return K.ok(c.reasons[i].error)
    end
  end
  return K.err(c)
end
function Cause.flickFindErrorOption(c)
  for i = 1, #c.reasons do
    if c.reasons[i]._tag == "Fail" and not is_signal(c.reasons[i].error) then
      return K.some(c.reasons[i].error)
    end
  end
  return K.none
end
function Cause.flickFindDie(c)
  for i = 1, #c.reasons do
    if c.reasons[i]._tag == "Die" then
      return K.ok(c.reasons[i])
    end
  end
  return K.err(c)
end
function Cause.flickFindDefect(c)
  for i = 1, #c.reasons do
    if c.reasons[i]._tag == "Die" then
      return K.ok(defect_text(c.reasons[i].defect))
    end
  end
  return K.err(c)
end
function Cause.flickFindInterrupt(c)
  for i = 1, #c.reasons do
    if c.reasons[i]._tag == "Interrupt" then
      return K.ok(c.reasons[i])
    end
  end
  return K.err(c)
end
function Cause.flickPretty(c)
  local parts = {}
  for i = 1, #c.reasons do
    local r = c.reasons[i]
    if r._tag == "Fail" then
      parts[#parts + 1] = "Fail(" .. K.show(r.error) .. ")"
    elseif r._tag == "Die" then
      parts[#parts + 1] = "Die(" .. defect_text(r.defect) .. ")"
    else
      parts[#parts + 1] = "Interrupt(" .. tostring(r.fiberId or "") .. ")"
    end
  end
  return concat(parts, "\n")
end
function Cause.flickPrettyErrors(c)
  local out = {}
  for i = 1, #c.reasons do
    local r = c.reasons[i]
    if r._tag == "Fail" then
      out[#out + 1] = K.show(r.error)
    elseif r._tag == "Die" then
      out[#out + 1] = defect_text(r.defect)
    else
      out[#out + 1] = "Interrupted"
    end
  end
  return out
end

-- Exit module (`flick:Exit`)
local Exit = {}
K.Exit = Exit

Exit.flickSucceed = exit_ok
function Exit.flickFail(e)
  return exit_fail(Cause.flickFail(e))
end
Exit.flickFailCause = exit_fail
function Exit.flickDie(msg)
  return exit_fail(Cause.flickDie(msg))
end
function Exit.flickInterrupt(fid)
  return exit_fail(Cause.flickInterrupt(fid))
end
Exit.flickVoid = exit_ok(true)
function Exit.flickIsSuccess(ex)
  return ex.ok == true
end
function Exit.flickIsFailure(ex)
  return ex.ok ~= true
end
function Exit.flickHasFails(ex)
  return not ex.ok and has_fails(ex.cause)
end
function Exit.flickHasDies(ex)
  return not ex.ok and has_dies(ex.cause)
end
function Exit.flickHasInterrupts(ex)
  return not ex.ok and has_interrupts(ex.cause)
end
function Exit.flickFindError(ex)
  if ex.ok then
    return K.err(ex)
  end
  for i = 1, #ex.cause.reasons do
    local r = ex.cause.reasons[i]
    if r._tag == "Fail" and not is_signal(r.error) then
      return K.ok(r.error)
    end
  end
  return K.err(ex)
end
function Exit.flickFindErrorOption(ex)
  if ex.ok then
    return K.none
  end
  return Cause.flickFindErrorOption(ex.cause)
end
function Exit.flickFindDefect(ex)
  if ex.ok then
    return K.err(ex)
  end
  for i = 1, #ex.cause.reasons do
    if ex.cause.reasons[i]._tag == "Die" then
      return K.ok(defect_text(ex.cause.reasons[i].defect))
    end
  end
  return K.err(ex)
end
function Exit.flickMatch(on_ok, on_fail, ex)
  if ex.ok then
    return on_ok(ex.value)
  end
  return on_fail(ex.cause)
end
function Exit.flickMap(f, ex)
  if ex.ok then
    return exit_ok(f(ex.value))
  end
  return ex
end
function Exit.flickMapError(f, ex)
  if ex.ok then
    return ex
  end
  local rs = {}
  for i = 1, #ex.cause.reasons do
    local r = ex.cause.reasons[i]
    if r._tag == "Fail" and not is_signal(r.error) then
      rs[#rs + 1] = fail_reason(f(r.error))
    else
      rs[#rs + 1] = r
    end
  end
  return exit_fail(from_reasons(rs))
end
function Exit.flickMapBoth(on_err, on_ok, ex)
  if ex.ok then
    return exit_ok(on_ok(ex.value))
  end
  return Exit.flickMapError(on_err, ex)
end
function Exit.flickAsVoid(ex)
  if ex.ok then
    return exit_ok(true)
  end
  return ex
end
function Exit.flickAsVoidAll(exits)
  local cause = EMPTY_CAUSE
  local failed = false
  for i = 1, #exits do
    if not exits[i].ok then
      failed = true
      cause = cause_combine(cause, exits[i].cause)
    end
  end
  if failed then
    return exit_fail(cause)
  end
  return exit_ok(true)
end
