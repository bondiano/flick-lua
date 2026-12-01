-- Sandboxed PUC-Rio Lua 5.1.5 verification of the portable MVU UI host (`Wow.Ui` / `Mvu`):
-- Counter, Keyed List, 1-hole SetText diffing, `rawequal` pooled row reuse & recycle,
-- per-frame coalesced `commit`, and zero attached scripts after root close.
--
-- Usage: lua examples/wow-status-addon/wow_ui_sim_lua51.lua <dist_dir> <profile>

local dist_dir = assert(arg[1], "missing dist_dir")
local profile = assert(arg[2], "missing profile")

local script_dir = arg[0]:match("^(.*)[/\\][^/\\]+$") or "."
local H = dofile(script_dir .. "/wow_sim_env.lua")
local assert_eq = H.assert_eq
local meta, toc_files = H.parse_toc(dist_dir .. "/FlickStatus.toc")

local s = H.boot_session(dist_dir, profile, toc_files, nil, meta)
s.ns.exports.init_addon()
s.ns.exports.toggle_tracking(false)

-- 1. Counter MVU component + 1-hole SetText update + event subscription + teardown
local before_cf = s.call_counts.CreateFrame
local before_fs = s.call_counts.CreateFontString
local cm0 = s.ns.exports.ui_mount_counter(0)
assert(s.env.FlickCounterRoot ~= nil and s.env.FlickCounterRoot:IsShown(), "FlickCounterRoot created and shown")
assert(s.call_counts.CreateFrame > before_cf, "counter mount creates WoW frames")
assert(s.call_counts.CreateFontString >= before_fs + 2, "counter mount creates 2 FontStrings")
assert(cm0:find("count=0|badge=Ready|pings=0|shown=true|bindings=2|subs=2|log=0|", 1, true), "counter mount: " .. cm0)
assert(cm0:find("texts=Addon Counter [Ready];count=0;+1;Reset", 1, true), "counter mount texts: " .. cm0)

local before_set_text = s.call_counts.SetText
local cm1 = s.ns.exports.ui_click_counter_inc()
assert_eq(s.call_counts.SetText - before_set_text, 1, "counter click touches exactly 1 text hole")
assert(cm1:find("count=1|badge=Ready|pings=0|shown=true|bindings=2|subs=2|log=1|", 1, true), "counter +1: " .. cm1)
assert(cm1:find("texts=Addon Counter [Ready];count=1;+1;Reset", 1, true), "counter +1 texts: " .. cm1)

local cm2 = s.ns.exports.ui_bump_counter_badge("Live")
assert(cm2:find("count=1|badge=Live|pings=0|", 1, true), "counter store update: " .. cm2)
assert(cm2:find("texts=Addon Counter [Live];count=1;+1;Reset", 1, true), "counter store texts: " .. cm2)

s.dispatch_event("CHAT_MSG_ADDON", "raid")
local cm3 = s.ns.exports.ui_click_counter_reset()
assert(cm3:find("count=0|badge=Live|pings=1|shown=true|bindings=2|subs=2|log=4|", 1, true), "counter event+reset: " .. cm3)

local cm_closed = s.ns.exports.ui_close_counter()
assert_eq(s.env.FlickCounterRoot:IsShown(), false, "closed counter hides root frame")
assert(cm_closed:find("shown=false|bindings=0|subs=0|", 1, true), "closed counter state: " .. cm_closed)
assert(cm_closed:find("|btn_pool=0/2/2|txt_pool=0/2/2|scripts=0|", 1, true), "closed counter pools & zero scripts: " .. cm_closed)
assert_eq(s.count_frame_registrations("CHAT_MSG_ADDON"), 0, "counter subscription unregistered on close")

-- 2. Keyed list + EditBox + ScrollFrame + frame pool reuse & return
local rm0 = s.ns.exports.ui_mount_roster()
assert(s.env.FlickRosterRoot ~= nil and s.env.FlickRosterRoot:IsShown(), "FlickRosterRoot created and shown")
assert_eq(s.ns.exports.ui_roster_row_count(), 3, "3 keyed rows mounted")
assert(rm0:find("rows=3|filter=|shown=true|row_pool=3/0/3/0|marks=0|flushes=0|armed=false|bindings=6|", 1, true), "roster mount: " .. rm0)
assert(rm0:find("texts=Alpha:10;+;Beta:20;+;Gamma:30;+", 1, true), "roster mount texts: " .. rm0)

local f_alpha = s.ns.exports.ui_roster_row_frame(0)
local f_beta = s.ns.exports.ui_roster_row_frame(1)
local f_gamma = s.ns.exports.ui_roster_row_frame(2)
assert(not rawequal(f_alpha, f_beta) and not rawequal(f_beta, f_gamma), "distinct pooled row frames")

-- Reorder burst: 2 updates in 1 frame coalesce into 1 layout commit flush & reuse exact frames
local rm_burst = s.ns.exports.ui_reorder_roster_burst()
assert(rm_burst:find("row_pool=3/0/3/0|marks=2|flushes=0|armed=true|", 1, true), "roster burst armed: " .. rm_burst)
local rm_flushed = s.ns.exports.ui_flush_roster()
assert(rm_flushed:find("row_pool=3/0/3/0|marks=2|flushes=1|armed=false|", 1, true), "roster burst coalesced flush: " .. rm_flushed)
assert(rm_flushed:find("texts=Gamma:30;+;AlphaPrime:11;+;Beta:20;+", 1, true), "roster reordered texts: " .. rm_flushed)
assert(rawequal(s.ns.exports.ui_roster_row_frame(0), f_gamma), "reordered slot 0 reuses gamma frame")
assert(rawequal(s.ns.exports.ui_roster_row_frame(1), f_alpha), "reordered slot 1 reuses alpha frame")
assert(rawequal(s.ns.exports.ui_roster_row_frame(2), f_beta), "reordered slot 2 reuses beta frame")

-- Removing a row hides its frame, clears points, and returns it to row_pool
local rm_removed = s.ns.exports.ui_remove_roster_row("alpha")
assert_eq(f_alpha:IsShown(), false, "removed row frame hidden")
assert_eq(f_alpha:GetNumPoints(), 0, "removed row frame anchors cleared")
assert(rm_removed:find("rows=2|filter=|shown=true|row_pool=2/1/3/0|", 1, true), "removed row returned to pool: " .. rm_removed)

-- Inserting a new keyed row recycles the idle frame from row_pool
local rm_inserted = s.ns.exports.ui_insert_roster_row("delta", "Delta", 40)
assert(rm_inserted:find("rows=3|filter=|shown=true|row_pool=3/0/3/1|", 1, true), "inserted row recycled from pool: " .. rm_inserted)
assert(rawequal(s.ns.exports.ui_roster_row_frame(2), f_alpha), "new row recycles alpha's pooled frame")

-- EditBox input/submit & ScrollFrame scroll
local rm_typed = s.ns.exports.ui_type_roster_filter("Newbie")
assert(rm_typed:find("rows=3|filter=Newbie|shown=true|row_pool=0/3/3/1|", 1, true), "filter hides non-matching rows into pool: " .. rm_typed)
local rm_submitted = s.ns.exports.ui_submit_roster_input()
assert(rm_submitted:find("rows=4|filter=|shown=true|row_pool=4/0/4/4|", 1, true), "submit clears filter and adds row: " .. rm_submitted)
local rm_scrolled = s.ns.exports.ui_scroll_roster(36.0)
assert(rm_scrolled:find("rows=4|filter=|shown=true|", 1, true), "scroll update: " .. rm_scrolled)

-- Closing the root hides all frames, returns all rows to pool, and leaves 0 scripts attached
local rm_closed = s.ns.exports.ui_close_roster()
assert_eq(s.env.FlickRosterRoot:IsShown(), false, "closed roster hides root frame")
assert(rm_closed:find("shown=false|row_pool=0/4/4/4|", 1, true), "closed roster returns all rows: " .. rm_closed)
assert(rm_closed:find("|bindings=0|", 1, true), "closed roster zero bindings: " .. rm_closed)
assert(rm_closed:find("|scripts=0|", 1, true), "closed roster zero scripts attached: " .. rm_closed)

print("PASS wow_ui_sim_lua51 (" .. profile .. ")")
