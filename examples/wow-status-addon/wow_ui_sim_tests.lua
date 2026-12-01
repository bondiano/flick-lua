-- Real `bondiano/wow-ui-sim` TestFramework suite for `examples/wow-status-addon`.
-- Runs inside `wow-sim --no-addons --addons-path <staged> run-tests FlickStatus`
-- on both `wow-retail` (120105) and `wow-forever` (16001) against `rilua` and
-- the simulator's modeled Frame, FontString, Button, EditBox, and ScrollFrame widgets.

local E = assert(FlickStatusTestExports, "FlickStatusTestExports bridge missing")

test("addon boots and exercises SavedVariables and source-mapped errors", function()
    local _, _, _, interface = GetBuildInfo()
    assertTrue(interface == 120105 or interface == 16001)

    local boot = E.init_addon()
    assertStartsWith(boot, "booted:FlickStatus:")
    assertNotNil(FlickStatusPanel)
    assertTrue(FlickStatusPanel:IsShown())
    assertEquals("ok", E.validate_saved_vars())

    local mapped = E.trigger_mapped_error()
    assertContains(mapped, "src/StatusAddon/Main.fl:")
    assertContains(mapped, "deliberate status fault")

    -- Clean up baseline tracking listeners so subsequent UI script counts start clean
    E.toggle_tracking(false)
end)

test("MVU counter mounts on WoW frames, updates 1 hole on click, and leaves zero scripts on close", function()
    local m0 = E.ui_mount_counter(0)
    assertNotNil(FlickCounterRoot)
    assertTrue(FlickCounterRoot:IsShown())
    assertEquals(240, FlickCounterRoot:GetWidth())
    assertEquals(140, FlickCounterRoot:GetHeight())
    assertContains(m0, "count=0|badge=Ready|pings=0|shown=true|bindings=2|subs=2|log=0|")
    assertContains(m0, "texts=Addon Counter [Ready];count=0;+1;Reset")

    local m1 = E.ui_click_counter_inc()
    assertContains(m1, "count=1|badge=Ready|pings=0|shown=true|bindings=2|subs=2|log=1|")
    assertContains(m1, "texts=Addon Counter [Ready];count=1;+1;Reset")

    local m2 = E.ui_bump_counter_badge("SimLive")
    assertContains(m2, "count=1|badge=SimLive|pings=0|")
    assertContains(m2, "texts=Addon Counter [SimLive];count=1;+1;Reset")

    local m3 = E.ui_click_counter_reset()
    assertContains(m3, "count=0|badge=SimLive|pings=0|shown=true|bindings=2|subs=2|log=3|")

    local closed = E.ui_close_counter()
    assertFalse(FlickCounterRoot:IsShown())
    assertContains(closed, "shown=false|bindings=0|subs=0|")
    assertContains(closed, "|btn_pool=0/2/2|txt_pool=0/2/2|scripts=0|")
end)

test("MVU keyed list reuses pooled frames on reorder, recycles removed rows, and coalesces commits", function()
    local r0 = E.ui_mount_roster()
    assertNotNil(FlickRosterRoot)
    assertTrue(FlickRosterRoot:IsShown())
    assertEquals(3, E.ui_roster_row_count())
    assertContains(r0, "rows=3|filter=|shown=true|row_pool=3/0/3/0|marks=0|flushes=0|armed=false|bindings=6|")
    assertContains(r0, "texts=Alpha:10;+;Beta:20;+;Gamma:30;+")

    local f_alpha = E.ui_roster_row_frame(0)
    local f_beta = E.ui_roster_row_frame(1)
    local f_gamma = E.ui_roster_row_frame(2)
    assertTrue(f_alpha:IsShown())
    assertTrue(f_alpha:GetNumPoints() > 0)
    assertNotEquals(f_alpha, f_beta)
    assertNotEquals(f_beta, f_gamma)

    -- Burst reorder + single-row hole mutation: coalesces 2 marks into 1 frame flush
    local r_burst = E.ui_reorder_roster_burst()
    assertContains(r_burst, "row_pool=3/0/3/0|marks=2|flushes=0|armed=true|")
    local r_flushed = E.ui_flush_roster()
    assertContains(r_flushed, "row_pool=3/0/3/0|marks=2|flushes=1|armed=false|")
    assertContains(r_flushed, "texts=Gamma:30;+;AlphaPrime:11;+;Beta:20;+")
    assertEquals(f_gamma, E.ui_roster_row_frame(0))
    assertEquals(f_alpha, E.ui_roster_row_frame(1))
    assertEquals(f_beta, E.ui_roster_row_frame(2))

    -- Remove row "alpha": hides frame, clears anchors, returns to row_pool
    local r_rem = E.ui_remove_roster_row("alpha")
    assertFalse(f_alpha:IsShown())
    assertEquals(0, f_alpha:GetNumPoints())
    assertContains(r_rem, "rows=2|filter=|shown=true|row_pool=2/1/3/0|")

    -- Insert row "delta": recycles the exact idle frame `f_alpha` from row_pool
    local r_ins = E.ui_insert_roster_row("delta", "Delta", 40)
    assertContains(r_ins, "rows=3|filter=|shown=true|row_pool=3/0/3/1|")
    assertEquals(f_alpha, E.ui_roster_row_frame(2))
    assertTrue(f_alpha:IsShown())
    assertTrue(f_alpha:GetNumPoints() > 0)

    -- EditBox user input + Enter submit + ScrollFrame vertical scroll
    local r_typ = E.ui_type_roster_filter("SimItem")
    assertContains(r_typ, "rows=3|filter=SimItem|shown=true|row_pool=0/3/3/1|")
    local r_sub = E.ui_submit_roster_input()
    assertContains(r_sub, "rows=4|filter=|shown=true|row_pool=4/0/4/4|")
    local r_scr = E.ui_scroll_roster(28.0)
    assertContains(r_scr, "rows=4|filter=|shown=true|")

    -- Close root: hides all frames, returns all 4 row frames to pool, leaves 0 scripts
    local r_closed = E.ui_close_roster()
    assertFalse(FlickRosterRoot:IsShown())
    assertContains(r_closed, "shown=false|row_pool=0/4/4/4|")
    assertContains(r_closed, "|bindings=0|")
    assertContains(r_closed, "|scripts=0|")
end)

async_test("MVU frame-coalesced commit flushes automatically on simulator OnUpdate tick", function(done)
    E.ui_mount_roster()
    local r_burst = E.ui_reorder_roster_burst()
    assertContains(r_burst, "marks=2|flushes=0|armed=true|")
    C_Timer.After(0.05, function()
        done(function()
            local r_after = E.ui_flush_roster()
            assertContains(r_after, "flushes=1|armed=false|")
            local r_closed = E.ui_close_roster()
            assertContains(r_closed, "|scripts=0|")
        end)
    end)
end)
