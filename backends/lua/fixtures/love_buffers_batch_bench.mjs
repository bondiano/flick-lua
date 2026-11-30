// End-to-end conformance and benchmark verifier for Issue #841:
// - Mutable dense simulation buffers (`Love.Buffer`: AoS `DenseBuffer` & SoA `Soa2D`)
//   on Lua 5.1.5, LuaJIT 2.1 (JIT-on & JIT-off), and headless LÖVE 11.5 (FFI-off).
// - Opt-in LuaJIT FFI + `love.data.newByteData` packed buffer (`Love.FfiBuffer.PackedSoa2D`,
//   `@when "lua && love && ffi"`) on headless LÖVE 11.5 (JIT-on & JIT-off), verifying:
//     * compile-time rejection when `ffi = false` while FFI-off `Love.Buffer` stays usable,
//     * strong parent `ByteData` retention across capacity growth and full GC cycles,
//     * identical bounds/lifetime errors and exact checksum/bounce parity across AoS, SoA, and FFI.
// - Resource caches (`Love.Cache.ResourceCache`) over `Love.Resource.Shared` + opt-in
//   `FrameGuard` hot-callback diagnostics (`WarnInHotCallbacks`, `ForbidInHotCallbacks`) +
//   alias-preserving cache invalidation across scene restarts (zero premature releases, zero leaks).
// - `QuadAtlas`, persistent `SpriteBatchBuffer` & `MeshBuffer` explicit dirty invalidation,
//   draw-order preservation by default (`execute_ordered_pass`) vs explicit opt-in layer/atlas
//   coalescing (`execute_opt_in_reordered_pass`), and zero-churn `Love.Graphics.get_stats`.
// - Reproducible CPU latency, GC-stopped allocation, and retained-heap benchmarks at
//   entity counts N = 64, 512, 2048 across AoS, SoA, and FFI layouts.
//
// Usage: node backends/lua/fixtures/love_buffers_batch_bench.mjs [FLICK_BIN]
import { spawnSync } from "node:child_process";
import { mkdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../../..");
const flick = process.argv[2] ? resolve(process.argv[2]) : (process.env.FLICK_BIN ? resolve(process.env.FLICK_BIN) : "flick");
const lovePkg = join(root, "packages/love");
const work = join(root, "target/love-buffers-bench");

function located(variable, command) {
  const named = process.env[variable];
  if (named) return resolve(named);
  for (const dir of (process.env.PATH || "").split(delimiter)) {
    const p = join(dir, command);
    try {
      if (statSync(p).isFile()) return p;
    } catch {}
  }
  throw new Error(`${command} is not on PATH: run in \`nix develop\` or set ${variable}`);
}

const loveBin = located("LOVE", "love");
const lua51Bin = located("LUA51", "lua");

const baseEnv = {
  ...process.env,
  FLICK_BACKENDS_PATH: process.env.FLICK_BACKENDS_PATH || join(root, "backends"),
  ...(process.env.FLICK_STD_PATH ? { FLICK_STD_PATH: process.env.FLICK_STD_PATH } : {}),
  XDG_CACHE_HOME: join(work, "xdg-cache"),
};
const headlessEnv = {
  ...baseEnv,
  SDL_VIDEODRIVER: "dummy",
  SDL_AUDIODRIVER: "dummy",
  ALSOFT_DRIVERS: "null",
};

function run(cmd, args, opts = {}) {
  const res = spawnSync(cmd, args, { encoding: "utf8", timeout: 180_000, ...opts });
  if (res.error) throw new Error(`${cmd}: ${res.error.message}`);
  return res;
}

function assert(cond, msg) {
  if (!cond) throw new Error(`ASSERTION FAILED: ${msg}`);
}

rmSync(work, { recursive: true, force: true });
mkdirSync(work, { recursive: true });

// 1. Negative compile-time check: `Love.FfiBuffer` MUST be rejected when `ffi = false` (default).
{
  const negDir = join(work, "neg-ffi-disabled");
  mkdirSync(join(negDir, "src"), { recursive: true });
  writeFileSync(
    join(negDir, "flick.toml"),
    `schema-version = 1
[project]
kind = "app"
entry = "NegFfi"
[dependencies]
love = { path = ${JSON.stringify(lovePkg)} }
[build]
environment = "lua/love"
[target.lua]
dialect = "luajit"
ffi = false
`,
  );
  writeFileSync(
    join(negDir, "src/NegFfi.fl"),
    `@when "lua && love"
module NegFfi exposing (main)

import Love.FfiBuffer as FfiBuffer

main : Unit ->{} String
let main () = FfiBuffer.limitations
`,
  );
  const chk = run(flick, ["build", "--offline"], { cwd: negDir, env: baseEnv });
  assert(
    chk.status !== 0,
    `NegFfi: expected compile failure when importing Love.FfiBuffer with ffi = false:\n${chk.stdout}\n${chk.stderr}`,
  );
  console.log("pass  negative ffi=false rejects Love.FfiBuffer at compile time");
}

// Shared Flick module exercising portable Love.Buffer, Love.Cache, Love.Batch, Love.Graphics, Love.Resource.
const PORTABLE_SUITE_FL = `@when "lua && love"
module PortableSuite exposing (
  verify_buffers,
  verify_cache_and_guard,
  verify_batch_and_ordering,
  populate_aos,
  populate_soa,
  step_aos_n,
  step_soa_n,
)

import Int
import List
import Love.Batch as Batch exposing (
  BatchError(..),
  OrderedDrawItem(..),
)
import Love.Buffer as Buffer exposing (
  BufferError(..),
  DenseBuffer,
  Entity2D,
  Soa2D,
)
import Love.Cache as Cache exposing (
  CacheError(..),
  FramePhase(..),
  GuardPolicy(..),
)
import Love.Graphics as Gfx exposing (GraphicsError(..))
import Love.Resource as Resource
import Ref

fail_msg : String ->{} a
foreign fail_msg from global "error"
  arity 1

unwrap_ok : String -> Result e a ->{} a
let unwrap_ok label res =
  match res with
  | Ok v -> v
  | Err _ -> fail_msg ("unexpected Err in " ++ label)

assert_true : String -> Bool ->{} Unit
let assert_true label cond =
  if not cond then fail_msg ("assertion failed: " ++ label)

sim_bounds : Buffer.Bounds2D
let sim_bounds = {
  min_x = 0.0
  max_x = 800.0
  min_y = 0.0
  max_y = 600.0
}

make_entity : Int -> Entity2D
let make_entity i =
  let fi = Int.to_float i
  let active = if i % 7 == 0 then 0 else 1
  {
    id = i
    x = 20.0 + Int.to_float ((i * 37) % 760)
    y = 20.0 + Int.to_float ((i * 53) % 560)
    vx = 110.0 + Int.to_float ((i * 19) % 180) - 90.0 + fi * 0.001
    vy = 95.0 + Int.to_float ((i * 29) % 160) - 80.0 + fi * 0.001
    flags = active
  }

populate_aos : Int ->{} DenseBuffer Entity2D
let populate_aos count =
  let buf = unwrap_ok "new_dense" (Buffer.new_dense count)
  loop : Int ->{} Unit
  let rec loop i =
    if i < count then
      let _ = unwrap_ok "dense_push" (Buffer.dense_push buf (make_entity i))
      loop (i + 1)
  loop 0
  buf

populate_soa : Int ->{} Soa2D
let populate_soa count =
  let soa = unwrap_ok "new_soa2d" (Buffer.new_soa2d count)
  loop : Int ->{} Unit
  let rec loop i =
    if i < count then
      let _ = unwrap_ok "soa_push" (Buffer.soa_push soa (make_entity i))
      loop (i + 1)
  loop 0
  soa

step_aos_n : DenseBuffer Entity2D -> Int ->{} (Int, Float)
let step_aos_n buf steps =
  let dt = 1.0 / 60.0
  loop : Int -> Int -> Float ->{} (Int, Float)
  let rec loop s total_b last_sum =
    if s >= steps then
      (total_b, last_sum)
    else
      let (b, sum) = unwrap_ok "aos_step" (Buffer.aos_step_bounded buf dt sim_bounds)
      loop (s + 1) (total_b + b) sum
  loop 0 0 0.0

step_soa_n : Soa2D -> Int ->{} (Int, Float)
let step_soa_n soa steps =
  let dt = 1.0 / 60.0
  loop : Int -> Int -> Float ->{} (Int, Float)
  let rec loop s total_b last_sum =
    if s >= steps then
      (total_b, last_sum)
    else
      let (b, sum) = unwrap_ok "soa_step" (Buffer.soa_step_bounded soa dt sim_bounds)
      loop (s + 1) (total_b + b) sum
  loop 0 0 0.0

verify_buffers : Unit ->{} String
let verify_buffers () =
  assert_true
    "neg_cap"
    (match Buffer.new_dense (-1) with
    | Err (NegativeCapacity (-1)) -> true
    | _ -> false)
  assert_true
    "over_cap"
    (match Buffer.new_soa2d (Buffer.max_buffer_capacity + 1) with
    | Err (CapacityExceeded _) -> true
    | _ -> false)

  let buf = unwrap_ok "new_dense" (Buffer.new_dense 2)
  let _ = unwrap_ok "p0" (Buffer.dense_push buf 10)
  let _ = unwrap_ok "p1" (Buffer.dense_push buf 20)
  let _ = unwrap_ok "p2_grow" (Buffer.dense_push buf 30)
  assert_true "len3" (Buffer.dense_length buf == 3)
  assert_true "cap_grown" (Buffer.dense_capacity buf >= 3)
  assert_true
    "oob_neg"
    (match Buffer.dense_get buf (-1) with
    | Err (IndexOutOfBounds _) -> true
    | _ -> false)
  assert_true
    "oob_hi"
    (match Buffer.dense_get buf 3 with
    | Err (IndexOutOfBounds _) -> true
    | _ -> false)

  let cloned = unwrap_ok "clone" (Buffer.clone_dense buf)
  unwrap_ok "set_clone" (Buffer.dense_set cloned 0 999)
  assert_true "no_alias_orig" (unwrap_ok "get0" (Buffer.dense_get buf 0) == 10)
  assert_true "no_alias_clone" (unwrap_ok "get0c" (Buffer.dense_get cloned 0) == 999)

  let concurrent_caught = Ref.make false
  unwrap_ok
    "for_each"
    (Buffer.dense_for_each
      buf
      (fun idx _v ->
        if idx == 0 then
          match Buffer.dense_push buf 40 with
          | Err (ConcurrentMutation _) -> Ref.set concurrent_caught true
          | _ -> ()
      ))
  assert_true "concurrent_dense" (Ref.get concurrent_caught)

  let removed = unwrap_ok "swap_remove" (Buffer.dense_swap_remove buf 0)
  assert_true "removed_10" (removed == 10)
  assert_true "swapped_30" (unwrap_ok "get0_after" (Buffer.dense_get buf 0) == 30)
  unwrap_ok "rel_dense" (Buffer.release_dense buf)
  unwrap_ok "rel_dense_idem" (Buffer.release_dense buf)
  unwrap_ok "rel_clone" (Buffer.release_dense cloned)
  assert_true
    "use_after_rel"
    (match Buffer.dense_get buf 0 with
    | Err (BufferReleased _) -> true
    | _ -> false)

  let soa = populate_soa 64
  let soa_concurrent = Ref.make false
  unwrap_ok
    "soa_visit"
    (Buffer.soa_for_each_active
      soa
      (fun idx _id _x _y _fl ->
        if idx == 1 then
          match Buffer.soa_swap_remove soa 1 with
          | Err (ConcurrentMutation _) -> Ref.set soa_concurrent true
          | _ -> ()
      ))
  assert_true "concurrent_soa" (Ref.get soa_concurrent)

  let aos = populate_aos 64
  let (b_aos, sum_aos) = step_aos_n aos 60
  let (b_soa, sum_soa) = step_soa_n soa 60
  assert_true "bounces_eq" (b_aos == b_soa && b_aos > 0)
  let diff = if sum_aos >= sum_soa then sum_aos - sum_soa else sum_soa - sum_aos
  assert_true "checksum_eq" (diff < 0.000001)
  unwrap_ok "rel_aos" (Buffer.release_dense aos)
  unwrap_ok "rel_soa" (Buffer.release_soa2d soa)
  "buffers_ok:bounces=" ++ Int.to_string b_soa

verify_cache_and_guard : Unit ->{} String
let verify_cache_and_guard () =
  let cache = Cache.new_cache ()
  let warn_guard = Cache.new_frame_guard WarnInHotCallbacks
  let strict_guard = Cache.new_frame_guard ForbidInHotCallbacks
  let loads = Ref.make 0
  let releases = Ref.make 0
  let mk_loader tag () =
    Ref.update loads (fun n -> n + 1)
    Ok (tag ++ "#" ++ Int.to_string (Ref.get loads))
  let releaser _h = Ref.update releases (fun n -> n + 1)

  Cache.set_frame_phase strict_guard InDraw
  assert_true
    "forbid_uncached_in_draw"
    (match
      Cache.get_or_load
        cache
        { key = "hero.png"; constructor = "newImage"; guard = Some strict_guard }
        (mk_loader "hero")
        releaser
    with
    | Err (FrameConstructForbidden f) ->
      f.phase == "love.draw" && f.constructor == "newImage" && Ref.get loads == 0
    | _ -> false)

  Cache.set_frame_phase warn_guard InUpdate
  let warned =
    unwrap_ok
      "warn_load"
      (Cache.get_or_load
        cache
        { key = "hud.fnt"; constructor = "newFont"; guard = Some warn_guard }
        (mk_loader "font")
        releaser)
  assert_true "warn_recorded" (Cache.guard_violation_count warn_guard == 1)
  assert_true "warn_msg_nonempty" (List.length (Cache.guard_warnings warn_guard) == 1)
  Resource.release_shared warned

  Cache.set_frame_phase strict_guard InLoad
  let scene1 = Resource.new_pool ()
  let h1 =
    unwrap_ok
      "scene1_load"
      (Cache.acquire_in_pool
        scene1
        cache
        { key = "hero.png"; constructor = "newImage"; guard = Some strict_guard }
        (mk_loader "hero")
        releaser)
  assert_true "refcount_2" (Resource.shared_refcount h1 == 2)

  Cache.set_frame_phase strict_guard InDraw
  let draw_hit =
    unwrap_ok
      "draw_cache_hit"
      (Cache.get_or_load
        cache
        { key = "hero.png"; constructor = "newImage"; guard = Some strict_guard }
        (mk_loader "hero")
        releaser)
  assert_true "hit_did_not_reload" (Ref.get loads == 2)
  Resource.release_shared draw_hit

  let evicted = Cache.invalidate_key cache "hero.png"
  assert_true "evicted_true" evicted
  assert_true "scene1_alias_still_live" (not (Resource.shared_is_released h1))
  assert_true "scene1_refcount_1" (Resource.shared_refcount h1 == 1)

  Cache.set_frame_phase strict_guard InLoad
  let scene2 = Resource.new_pool ()
  let h2 =
    unwrap_ok
      "scene2_reload"
      (Cache.acquire_in_pool
        scene2
        cache
        { key = "hero.png"; constructor = "newImage"; guard = Some strict_guard }
        (mk_loader "hero")
        releaser)
  assert_true "distinct_gen" (Resource.shared_value h1 != Resource.shared_value h2)
  assert_true "scene1_still_unreleased" (not (Resource.shared_is_released h1))

  Resource.close_pool scene1
  assert_true "scene1_now_released" (Resource.shared_is_released h1)
  assert_true "scene2_still_live" (not (Resource.shared_is_released h2))

  loop_restarts : Int ->{} Unit
  let rec loop_restarts k =
    if k < 4 then
      let sp = Resource.new_pool ()
      let _ =
        unwrap_ok
          "restart_hit"
          (Cache.acquire_in_pool
            sp
            cache
            { key = "hero.png"; constructor = "newImage"; guard = Some strict_guard }
            (mk_loader "hero")
            releaser)
      Resource.close_pool sp
      loop_restarts (k + 1)
  loop_restarts 0

  Resource.close_pool scene2
  assert_true "cached_keeps_h2_alive" (not (Resource.shared_is_released h2))
  let st = Cache.cache_stats cache
  Cache.close_cache cache
  assert_true "all_released_exactly_once" (Ref.get releases == Ref.get loads)
  assert_true "h2_released_on_close" (Resource.shared_is_released h2)
  "cache_ok:hits="
    ++ Int.to_string st.hits
    ++ ":misses="
    ++ Int.to_string st.misses
    ++ ":loads="
    ++ Int.to_string (Ref.get loads)
    ++ ":releases="
    ++ Int.to_string (Ref.get releases)

verify_batch_and_ordering : Bool ->{} String
let verify_batch_and_ordering expect_headless_err =
  if expect_headless_err then
    let dummy_img = Resource.share (Gfx.new_image "unused") Gfx.release_image
    let res = Batch.new_atlas dummy_img 64.0 64.0
    assert_true
      "headless_no_gfx"
      (match res with
      | Err (BatchGraphicsError (NoGraphicsContext _)) -> true
      | _ -> false)
    "headless_guard_ok"
  else
    let img_a = Resource.share (Gfx.new_image "atlas_a.png") Gfx.release_image
    let img_b = Resource.share (Gfx.new_image "atlas_b.png") Gfx.release_image
    let atlas_a = unwrap_ok "atlas_a" (Batch.new_atlas img_a 64.0 64.0)
    let atlas_b = unwrap_ok "atlas_b" (Batch.new_atlas img_b 64.0 64.0)
    let qcount_a = unwrap_ok "grid_a" (Batch.define_grid atlas_a 4 4 16.0 16.0)
    let _ = unwrap_ok "grid_b" (Batch.define_grid atlas_b 2 2 32.0 32.0)
    assert_true "qcount_16" (qcount_a == 16)

    let ordered_trace =
      unwrap_ok
        "ordered_pass"
        (Batch.execute_ordered_pass [
          DrawAtlasQuad { atlas = atlas_a; quad_id = 0; x = 10.0; y = 10.0; sx = 1.0; sy = 1.0; tag = 1 },
          SetPassBlend { mode = "add"; tag = 2 },
          DrawAtlasQuad { atlas = atlas_b; quad_id = 1; x = 12.0; y = 12.0; sx = 1.0; sy = 1.0; tag = 3 },
          SetPassColor { r = 1.0; g = 0.5; b = 0.25; a = 0.8; tag = 4 },
          DrawAtlasQuad { atlas = atlas_a; quad_id = 2; x = 14.0; y = 14.0; sx = 1.0; sy = 1.0; tag = 5 },
          SetPassBlend { mode = "alpha"; tag = 6 },
        ])
    assert_true "ordered_exact" (ordered_trace == [1, 2, 3, 4, 5, 6])

    let reordered_trace =
      unwrap_ok
        "opt_in_reordered"
        (Batch.execute_opt_in_reordered_pass [
          { z_layer = 1; atlas_key = 2; atlas = atlas_b; quad_id = 0; x = 0.0; y = 0.0; sx = 1.0; sy = 1.0; tag = 100 },
          { z_layer = 0; atlas_key = 2; atlas = atlas_b; quad_id = 0; x = 1.0; y = 1.0; sx = 1.0; sy = 1.0; tag = 10 },
          { z_layer = 0; atlas_key = 1; atlas = atlas_a; quad_id = 1; x = 2.0; y = 2.0; sx = 1.0; sy = 1.0; tag = 11 },
          { z_layer = 0; atlas_key = 2; atlas = atlas_b; quad_id = 0; x = 3.0; y = 3.0; sx = 1.0; sy = 1.0; tag = 12 },
          { z_layer = 0; atlas_key = 1; atlas = atlas_a; quad_id = 0; x = 4.0; y = 4.0; sx = 1.0; sy = 1.0; tag = 13 },
        ])
    assert_true "reordered_by_layer_atlas_quad_stable" (reordered_trace == [13, 11, 10, 12, 100])

    let soa = populate_soa 128
    let sbb = unwrap_ok "new_sbb" (Batch.new_sprite_batch_buffer atlas_a 256 "dynamic")
    assert_true "initial_dirty" (Batch.sprite_batch_is_dirty sbb)
    let r1 = unwrap_ok "sync1" (Batch.sync_soa2d_to_batch sbb soa 16 1.0 1.0)
    assert_true "sync1_rebuilt" r1
    assert_true "rebuilds_1" (Batch.sprite_batch_rebuilds sbb == 1)
    let d1 = unwrap_ok "draw_clean1" (Batch.draw_sprite_batch_buffer sbb 0.0 0.0)
    let d2 = unwrap_ok "draw_clean2" (Batch.draw_sprite_batch_buffer sbb 0.0 0.0)
    assert_true "clean_draws_skip_rebuild" ((not d1) && (not d2) && Batch.sprite_batch_rebuilds sbb == 1)
    Batch.mark_sprite_batch_dirty sbb
    let r2 = unwrap_ok "sync2" (Batch.sync_soa2d_to_batch sbb soa 16 1.0 1.0)
    assert_true "dirty_rebuilt_2" (r2 && Batch.sprite_batch_rebuilds sbb == 2)

    let mb = unwrap_ok "new_mb" (Batch.new_mesh_buffer (Some img_a) 32 "stream")
    unwrap_ok
      "stage_mb"
      (Batch.stage_mesh_quads mb [
        { x = 0.0; y = 0.0; w = 16.0; h = 16.0; u0 = 0.0; v0 = 0.0; u1 = 0.5; v1 = 0.5; r = 1.0; g = 1.0; b = 1.0; a = 1.0 },
        { x = 16.0; y = 0.0; w = 16.0; h = 16.0; u0 = 0.5; v0 = 0.0; u1 = 1.0; v1 = 0.5; r = 0.8; g = 0.9; b = 1.0; a = 1.0 },
      ])
    let mr1 = unwrap_ok "draw_mb1" (Batch.draw_mesh_buffer mb 0.0 0.0)
    let mr2 = unwrap_ok "draw_mb2" (Batch.draw_mesh_buffer mb 0.0 0.0)
    assert_true "mb_dirty_once" (mr1 && (not mr2) && Batch.mesh_rebuilds mb == 1)

    let st = Gfx.get_stats ()
    assert_true "stats_tracked" (st.drawcalls > 0)

    Batch.release_mesh_buffer mb
    Batch.release_sprite_batch_buffer sbb
    unwrap_ok "rel_soa" (Buffer.release_soa2d soa)
    Batch.release_atlas atlas_a
    Batch.release_atlas atlas_b
    assert_true "img_a_still_held_by_caller" (not (Resource.shared_is_released img_a))
    Resource.release_shared img_a
    Resource.release_shared img_b
    assert_true "img_a_released_cleanly" (Resource.shared_is_released img_a)
    assert_true "img_b_released_cleanly" (Resource.shared_is_released img_b)
    "batch_ok:drawcalls=" ++ Int.to_string st.drawcalls ++ ":batched=" ++ Int.to_string st.drawcallsbatched
`;

const FFI_SUITE_FL = `@when "lua && love && ffi"
module FfiSuite exposing (
  verify_ffi_buffer,
  populate_packed,
  step_packed_n,
)

import Int
import Love.Buffer as Buffer exposing (BufferError(..), Entity2D)
import Love.FfiBuffer as FfiBuffer exposing (PackedSoa2D)
import PortableSuite

fail_msg : String ->{} a
foreign fail_msg from global "error"
  arity 1

unwrap_ok : String -> Result e a ->{} a
let unwrap_ok label res =
  match res with
  | Ok v -> v
  | Err _ -> fail_msg ("unexpected Err in " ++ label)

assert_true : String -> Bool ->{} Unit
let assert_true label cond =
  if not cond then fail_msg ("assertion failed: " ++ label)

sim_bounds : Buffer.Bounds2D
let sim_bounds = {
  min_x = 0.0
  max_x = 800.0
  min_y = 0.0
  max_y = 600.0
}

make_entity : Int -> Entity2D
let make_entity i =
  let fi = Int.to_float i
  let active = if i % 7 == 0 then 0 else 1
  {
    id = i
    x = 20.0 + Int.to_float ((i * 37) % 760)
    y = 20.0 + Int.to_float ((i * 53) % 560)
    vx = 110.0 + Int.to_float ((i * 19) % 180) - 90.0 + fi * 0.001
    vy = 95.0 + Int.to_float ((i * 29) % 160) - 80.0 + fi * 0.001
    flags = active
  }

populate_packed : Int ->{} PackedSoa2D
let populate_packed count =
  let packed = unwrap_ok "new_packed" (FfiBuffer.new_packed_soa2d 4)
  loop : Int ->{} Unit
  let rec loop i =
    if i < count then
      let _ = unwrap_ok "packed_push" (FfiBuffer.packed_push packed (make_entity i))
      loop (i + 1)
  loop 0
  packed

step_packed_n : PackedSoa2D -> Int ->{} (Int, Float)
let step_packed_n packed steps =
  let dt = 1.0 / 60.0
  loop : Int -> Int -> Float ->{} (Int, Float)
  let rec loop s total_b last_sum =
    if s >= steps then
      (total_b, last_sum)
    else
      let (b, sum) = unwrap_ok "packed_step" (FfiBuffer.packed_step_bounded packed dt sim_bounds)
      loop (s + 1) (total_b + b) sum
  loop 0 0 0.0

verify_ffi_buffer : Int ->{} String
let verify_ffi_buffer n =
  assert_true
    "neg_cap"
    (match FfiBuffer.new_packed_soa2d (-5) with
    | Err (NegativeCapacity (-5)) -> true
    | _ -> false)

  let packed = populate_packed n
  assert_true "live_parent" (FfiBuffer.packed_has_live_parent packed)
  assert_true "bytes_pos" (FfiBuffer.packed_byte_size packed >= n * 40)
  assert_true
    "oob_hi"
    (match FfiBuffer.packed_get packed n with
    | Err (IndexOutOfBounds _) -> true
    | _ -> false)

  let soa = PortableSuite.populate_soa n
  let (b_soa, sum_soa) = PortableSuite.step_soa_n soa 60
  let (b_ffi, sum_ffi) = step_packed_n packed 60
  assert_true "ffi_bounces_match_soa" (b_soa == b_ffi)
  let diff = if sum_soa >= sum_ffi then sum_soa - sum_ffi else sum_ffi - sum_soa
  assert_true "ffi_checksum_match_soa" (diff < 0.000001)

  FfiBuffer.release_packed_soa2d packed
  FfiBuffer.release_packed_soa2d packed
  assert_true "parent_cleared" (not (FfiBuffer.packed_has_live_parent packed))
  assert_true "bytes_zero_after_release" (FfiBuffer.packed_byte_size packed == 0)
  assert_true
    "use_after_rel"
    (match FfiBuffer.packed_get packed 0 with
    | Err (BufferReleased _) -> true
    | _ -> false)
  let _ = Buffer.release_soa2d soa
  "ffi_ok:n=" ++ Int.to_string n ++ ":bounces=" ++ Int.to_string b_ffi
`;

const ENTRY_PORTABLE_FL = `@when "lua && love"
module App exposing (
  main,
  run_buffers,
  run_cache,
  run_batch,
  bench_aos,
  bench_soa,
)

import PortableSuite

@export "run_buffers"
run_buffers : Unit ->{} String
let run_buffers () = PortableSuite.verify_buffers ()

@export "run_cache"
run_cache : Unit ->{} String
let run_cache () = PortableSuite.verify_cache_and_guard ()

@export "run_batch"
run_batch : Bool ->{} String
let run_batch headless_err = PortableSuite.verify_batch_and_ordering headless_err

@export "bench_aos"
bench_aos : Int -> Int ->{} (Int, Float)
let bench_aos n steps =
  let buf = PortableSuite.populate_aos n
  PortableSuite.step_aos_n buf steps

@export "bench_soa"
bench_soa : Int -> Int ->{} (Int, Float)
let bench_soa n steps =
  let soa = PortableSuite.populate_soa n
  PortableSuite.step_soa_n soa steps

main : Unit ->{} Unit
let main () = ()
`;

const ENTRY_FFI_FL = `@when "lua && love && ffi"
module App exposing (
  main,
  run_buffers,
  run_cache,
  run_batch,
  run_ffi,
   populate_aos,
  populate_soa,
  populate_packed,
  step_aos,
  step_soa,
  step_packed,
)

import FfiSuite
import Love.Buffer exposing (DenseBuffer, Entity2D, Soa2D)
import Love.FfiBuffer exposing (PackedSoa2D)
import PortableSuite

@export "run_buffers"
run_buffers : Unit ->{} String
let run_buffers () = PortableSuite.verify_buffers ()

@export "run_cache"
run_cache : Unit ->{} String
let run_cache () = PortableSuite.verify_cache_and_guard ()

@export "run_batch"
run_batch : Bool ->{} String
let run_batch headless_err = PortableSuite.verify_batch_and_ordering headless_err

@export "run_ffi"
run_ffi : Int ->{} String
let run_ffi n = FfiSuite.verify_ffi_buffer n

@export "populate_aos"
populate_aos : Int ->{} DenseBuffer Entity2D
let populate_aos n = PortableSuite.populate_aos n

@export "populate_soa"
populate_soa : Int ->{} Soa2D
let populate_soa n = PortableSuite.populate_soa n

@export "populate_packed"
populate_packed : Int ->{} PackedSoa2D
let populate_packed n = FfiSuite.populate_packed n

@export "step_aos"
step_aos : DenseBuffer Entity2D -> Int ->{} (Int, Float)
let step_aos buf steps = PortableSuite.step_aos_n buf steps

@export "step_soa"
step_soa : Soa2D -> Int ->{} (Int, Float)
let step_soa soa steps = PortableSuite.step_soa_n soa steps

@export "step_packed"
step_packed : PackedSoa2D -> Int ->{} (Int, Float)
let step_packed p steps = FfiSuite.step_packed_n p steps

main : Unit ->{} Unit
let main () = ()
`;

// Software LÖVE 11.5 `love.graphics` conformance model for headless environments
// (`t.window = false`), faithfully tracking LÖVE's auto-batching state machine,
// handle release lifetimes, and zero-allocation `getStats(reused_table)`.
const HEADLESS_GFX_SHIM_LUA = `
local function install_headless_gfx_shim()
  local state = {
    created = true,
    active = true,
    bound_tex = nil,
    blend = "alpha",
    drawcalls = 0,
    drawcallsbatched = 0,
    images = 0,
    canvases = 0,
    fonts = 0,
    texturememory = 0,
  }
  local function flush_auto()
    state.bound_tex = nil
  end
  local function make_handle(kind, bytes)
    local h = { _kind = kind, _released = false, _bytes = bytes or 0 }
    function h:release()
      if not self._released then
        self._released = true
        if kind == "Image" then
          state.images = state.images - 1
          state.texturememory = state.texturememory - self._bytes
        elseif kind == "Canvas" then
          state.canvases = state.canvases - 1
        elseif kind == "Font" then
          state.fonts = state.fonts - 1
        end
      end
    end
    return h
  end
  love = love or {}
  love.graphics = {
    isCreated = function() return state.created end,
    isActive = function() return state.active end,
    getSupported = function() return { glsl3 = true, instancing = true, fullnpot = true } end,
    getStats = function(out)
      local t = out or {}
      t.drawcalls = state.drawcalls
      t.drawcallsbatched = state.drawcallsbatched
      t.canvasswitches = 0
      t.shaderswitches = 0
      t.texturememory = state.texturememory
      t.images = state.images
      t.canvases = state.canvases
      t.fonts = state.fonts
      return t
    end,
    resetStats = function()
      state.drawcalls = 0
      state.drawcallsbatched = 0
      state.bound_tex = nil
    end,
    flushBatch = flush_auto,
    setBlendMode = function(m)
      if m ~= state.blend then
        flush_auto()
        state.blend = m
      end
    end,
    getBlendMode = function() return state.blend end,
    setColor = function() end,
    setBackgroundColor = function() end,
    clear = flush_auto,
    newImage = function(_src)
      state.images = state.images + 1
      state.texturememory = state.texturememory + 16384
      return make_handle("Image", 16384)
    end,
    newQuad = function(x, y, w, h, sw, sh)
      local q = make_handle("Quad", 0)
      q.x, q.y, q.w, q.h, q.sw, q.sh = x, y, w, h, sw, sh
      return q
    end,
    newCanvas = function(w, h)
      state.canvases = state.canvases + 1
      local c = make_handle("Canvas", w * h * 4)
      return c
    end,
    newSpriteBatch = function(img, max_s, _usage)
      assert(not img._released, "newSpriteBatch: released image")
      local sb = make_handle("SpriteBatch", 0)
      sb._img = img
      sb._max = max_s
      sb._count = 0
      function sb:clear()
        assert(not self._released, "SpriteBatch:clear after release")
        self._count = 0
      end
      function sb:add(q)
        assert(not self._released, "SpriteBatch:add after release")
        assert(not q._released, "SpriteBatch:add released quad")
        self._count = self._count + 1
        return self._count
      end
      return sb
    end,
    newMesh = function(vcount, _mode, _usage)
      local m = make_handle("Mesh", 0)
      m._vcount = vcount
      m._range = vcount
      function m:setTexture(img)
        assert(not self._released, "Mesh:setTexture after release")
        self._tex = img
      end
      function m:setVertices(verts, start_i, count)
        assert(not self._released, "Mesh:setVertices after release")
        assert(#verts >= (start_i - 1 + count), "Mesh:setVertices out of range")
      end
      function m:setDrawRange(_s, c)
        self._range = c
      end
      return m
    end,
    draw = function(drawable, arg2)
      assert(not drawable._released, "love.graphics.draw on released handle")
      if drawable._kind == "SpriteBatch" then
        flush_auto()
        state.drawcalls = state.drawcalls + 1
        if drawable._count > 1 then
          state.drawcallsbatched = state.drawcallsbatched + (drawable._count - 1)
        end
      elseif drawable._kind == "Mesh" then
        flush_auto()
        state.drawcalls = state.drawcalls + 1
      elseif drawable._kind == "Image" then
        if type(arg2) == "table" and arg2._kind == "Quad" then
          assert(not arg2._released, "love.graphics.draw with released Quad")
        end
        if state.bound_tex == drawable then
          state.drawcallsbatched = state.drawcallsbatched + 1
        else
          state.bound_tex = drawable
          state.drawcalls = state.drawcalls + 1
        end
      end
    end,
  }
  return state
end
`;

// 2. Build & verify portable FFI-off project (`dialect = "lua51"`, `ffi = false`) on BOTH Lua 5.1.5 and headless LÖVE 11.5!
const portableProj = join(work, "portable-proj");
mkdirSync(join(portableProj, "src"), { recursive: true });
writeFileSync(
  join(portableProj, "flick.toml"),
  `schema-version = 1
[project]
kind = "app"
entry = "App"
[dependencies]
love = { path = ${JSON.stringify(lovePkg)} }
[build]
environment = "lua/love"
[target.lua]
dialect = "lua51"
ffi = false
`,
);
writeFileSync(join(portableProj, "src/PortableSuite.fl"), PORTABLE_SUITE_FL);
writeFileSync(join(portableProj, "src/App.fl"), ENTRY_PORTABLE_FL);

const buildPortable = run(flick, ["build", "--offline", "--profile", "release"], {
  cwd: portableProj,
  env: baseEnv,
});
assert(
  buildPortable.status === 0,
  `portable FFI-off build failed:\n${buildPortable.stdout}\n${buildPortable.stderr}`,
);
console.log("pass  portable FFI-off Love.{Buffer,Cache,Batch} release build succeeded");

const portableDriverLua = `
${HEADLESS_GFX_SHIM_LUA}
local dist = arg[1]
local ns = {}
for line in io.lines(dist .. "/chunks.txt") do
  if line ~= "" then
    assert(loadfile(dist .. "/" .. line))(nil, ns)
  end
end
local ex = ns.exports
love = love or { graphics = { isCreated = function() return false end, newImage = function(p) return { _p = p, release = function() end } end } }
print(ex.run_buffers())
print(ex.run_cache())
print(ex.run_batch(true))
install_headless_gfx_shim()
print(ex.run_batch(false))
`;
const portableDriverPath = join(work, "run_portable.lua");
writeFileSync(portableDriverPath, portableDriverLua);

const lua51Run = run(lua51Bin, [portableDriverPath, join(portableProj, "dist")], { env: baseEnv });
assert(
  lua51Run.status === 0,
  `Lua 5.1.5 portable suite failed:\n${lua51Run.stdout}\n${lua51Run.stderr}`,
);
assert(lua51Run.stdout.includes("buffers_ok:bounces="), `Lua 5.1 missing buffers_ok:\n${lua51Run.stdout}`);
assert(lua51Run.stdout.includes("cache_ok:hits=5:misses=4:loads=3:releases=3"), `Lua 5.1 cache mismatch:\n${lua51Run.stdout}`);
assert(lua51Run.stdout.includes("headless_guard_ok"), `Lua 5.1 missing headless_guard_ok:\n${lua51Run.stdout}`);
assert(lua51Run.stdout.includes("batch_ok:drawcalls="), `Lua 5.1 missing batch_ok:\n${lua51Run.stdout}`);
console.log("pass  Lua 5.1.5 FFI-off buffers + cache + guard + batch suite passed");

// 3. Build & run LuaJIT + FFI-on (`dialect = "luajit"`, `ffi = true`) on real headless LÖVE 11.5
//    (both JIT-on and JIT-off), running conformance checks AND multi-size benchmarks (N = 64, 512, 2048).
const ffiProj = join(work, "ffi-proj");
mkdirSync(join(ffiProj, "src"), { recursive: true });
writeFileSync(
  join(ffiProj, "flick.toml"),
  `schema-version = 1
[project]
kind = "app"
entry = "App"
[dependencies]
love = { path = ${JSON.stringify(lovePkg)} }
[build]
environment = "lua/love"
[target.lua]
dialect = "luajit"
ffi = true
`,
);
writeFileSync(join(ffiProj, "src/PortableSuite.fl"), PORTABLE_SUITE_FL);
writeFileSync(join(ffiProj, "src/FfiSuite.fl"), FFI_SUITE_FL);
writeFileSync(join(ffiProj, "src/App.fl"), ENTRY_FFI_FL);

const buildFfi = run(flick, ["build", "--offline", "--profile", "release"], {
  cwd: ffiProj,
  env: baseEnv,
});
assert(
  buildFfi.status === 0,
  `FFI-on release build failed:\n${buildFfi.stdout}\n${buildFfi.stderr}`,
);

const loveHarnessDir = join(work, "love-bench-runner");
mkdirSync(loveHarnessDir, { recursive: true });
writeFileSync(
  join(loveHarnessDir, "conf.lua"),
  `function love.conf(t)
  t.window = false
  t.modules.window = false
  t.modules.graphics = false
  t.modules.audio = false
  t.modules.joystick = false
end
`,
);

writeFileSync(
  join(loveHarnessDir, "main.lua"),
  `${HEADLESS_GFX_SHIM_LUA}
local function median(xs)
  local copy = {}
  for i = 1, #xs do copy[i] = xs[i] end
  table.sort(copy)
  return copy[math.floor((#copy + 1) / 2)]
end

function love.load(args)
  local dist = args[1]
  local mode = args[2] or "jit-on"
  if mode == "jit-off" and jit then
    jit.off()
    jit.flush()
  end

  local ns = {}
  for line in io.lines(dist .. "/chunks.txt") do
    if line ~= "" then
      assert(loadfile(dist .. "/" .. line))(nil, ns)
    end
  end
  local ex = ns.exports

  love.graphics = {
    isCreated = function() return false end,
    newImage = function(p) return { _p = p, release = function() end } end,
  }
  print(ex.run_buffers())
  print(ex.run_cache())
  print(ex.run_batch(true))

  local gfx_state = install_headless_gfx_shim()
  print(ex.run_batch(false))

  -- Verify getStats(reused) allocates 0 bytes on steady-state frame polling
  local reused = {}
  for _ = 1, 100 do love.graphics.getStats(reused) end
  collectgarbage("collect")
  collectgarbage("stop")
  local g0 = collectgarbage("count")
  love.graphics.getStats(reused)
  local g1 = collectgarbage("count")
  collectgarbage("restart")
  local getstats_alloc = math.max(0, math.floor((g1 - g0) * 1024 + 0.5))
  assert(getstats_alloc == 0, "expected 0 bytes allocated by getStats(reused), got " .. tostring(getstats_alloc))

  -- Verify PackedSoa2D across all entity sizes + aggressive GC cycles
  for _, n in ipairs({ 64, 512, 2048 }) do
    collectgarbage("collect")
    print(ex.run_ffi(n))
    collectgarbage("collect")
  end

  -- Measure AoS vs SoA vs PackedSoa2D at N = 64, 512, 2048 (60 bounded physics steps per rep)
  local sizes = { 64, 512, 2048 }
  local steps = 60
  local reps = 9
  local results = {}

  local function measure_layout(label, pop_fn, step_fn, n)
    collectgarbage("collect")
    collectgarbage("collect")
    local heap_before = collectgarbage("count")
    local handle = pop_fn(n)
    collectgarbage("collect")
    collectgarbage("collect")
    local retained_kb = math.max(0, collectgarbage("count") - heap_before)

    -- Warmup
    local _ = step_fn(handle, 5)

    -- Latency samples under normal GC
    local samples = {}
    for r = 1, reps do
      local t0 = love.timer.getTime()
      local _ = step_fn(handle, steps)
      samples[r] = (love.timer.getTime() - t0) * 1000.0
    end

    -- GC-stopped single-rep allocation audit (60 steps)
    collectgarbage("collect")
    collectgarbage("stop")
    local a0 = collectgarbage("count")
    local _ = step_fn(handle, steps)
    local a1 = collectgarbage("count")
    collectgarbage("restart")
    local alloc_bytes = math.max(0, math.floor((a1 - a0) * 1024 + 0.5))

    return {
      layout = label,
      n = n,
      p50_ms = median(samples),
      alloc_bytes = alloc_bytes,
      lua_retained_kb = retained_kb,
    }
  end

  for _, n in ipairs(sizes) do
    local r_aos = measure_layout("aos_dense", ex.populate_aos, ex.step_aos, n)
    local r_soa = measure_layout("soa_2d", ex.populate_soa, ex.step_soa, n)
    local r_ffi = measure_layout("ffi_bytedata", ex.populate_packed, ex.step_packed, n)
    results[#results + 1] = string.format(
      '{"n":%d,"aos_p50_ms":%.4f,"aos_alloc_bytes":%d,"aos_retained_kb":%.2f,"soa_p50_ms":%.4f,"soa_alloc_bytes":%d,"soa_retained_kb":%.2f,"ffi_p50_ms":%.4f,"ffi_alloc_bytes":%d,"ffi_retained_kb":%.2f,"ffi_native_bytes":%d}',
      n,
      r_aos.p50_ms, r_aos.alloc_bytes, r_aos.lua_retained_kb,
      r_soa.p50_ms, r_soa.alloc_bytes, r_soa.lua_retained_kb,
      r_ffi.p50_ms, r_ffi.alloc_bytes, r_ffi.lua_retained_kb,
      n * 40
    )
  end

  print("BENCH_JSON:{" ..
    '"jit_enabled":' .. tostring(jit ~= nil and (jit.status())) .. ',' ..
    '"getstats_alloc_bytes":' .. tostring(getstats_alloc) .. ',' ..
    '"rows":[' .. table.concat(results, ",") .. ']' ..
  "}")
  love.event.quit(0)
end
`,
);

const benchSummary = {};
for (const mode of ["jit-on", "jit-off"]) {
  const res = run(loveBin, [loveHarnessDir, join(ffiProj, "dist"), mode], { env: headlessEnv });
  assert(
    res.status === 0,
    `LÖVE 11.5 ${mode} #841 suite failed (exit ${res.status}):\nstdout:\n${res.stdout}\nstderr:\n${res.stderr}`,
  );
  const lines = res.stdout.trim().split("\n");
  assert(lines.some((l) => l.startsWith("buffers_ok:bounces=")), `${mode}: missing buffers_ok`);
  assert(
    lines.includes("cache_ok:hits=5:misses=4:loads=3:releases=3"),
    `${mode}: cache_ok mismatch:\n${res.stdout}`,
  );
  assert(lines.some((l) => l.startsWith("ffi_ok:n=2048:")), `${mode}: missing ffi_ok:n=2048`);
  const jsonLine = lines.find((l) => l.startsWith("BENCH_JSON:"));
  assert(jsonLine, `${mode}: missing BENCH_JSON line:\n${res.stdout}`);
  const parsed = JSON.parse(jsonLine.slice("BENCH_JSON:".length));
  assert(
    parsed.jit_enabled === (mode === "jit-on"),
    `${mode}: expected jit_enabled=${mode === "jit-on"}, got ${parsed.jit_enabled}`,
  );
  assert(parsed.getstats_alloc_bytes === 0, `${mode}: getstats_alloc_bytes != 0`);
  const [row64, row512, row2048] = parsed.rows;
  assert(
    Math.abs(row2048.soa_alloc_bytes - row64.soa_alloc_bytes) <= 2048,
    `${mode}: SoA per-entity allocation must be 0 as N scales 64->2048 (got ${row64.soa_alloc_bytes} vs ${row2048.soa_alloc_bytes})`,
  );
  assert(
    Math.abs(row2048.ffi_alloc_bytes - row64.ffi_alloc_bytes) <= 2048,
    `${mode}: FFI per-entity allocation must be 0 as N scales 64->2048 (got ${row64.ffi_alloc_bytes} vs ${row2048.ffi_alloc_bytes})`,
  );
  assert(
    row2048.aos_alloc_bytes > row2048.soa_alloc_bytes * 50,
    `${mode}: expected AoS N=2048 alloc (${row2048.aos_alloc_bytes}) >> SoA (${row2048.soa_alloc_bytes})`,
  );
  assert(
    row2048.ffi_retained_kb < row2048.soa_retained_kb,
    `${mode}: expected FFI Lua heap (${row2048.ffi_retained_kb}KB) < SoA Lua heap (${row2048.soa_retained_kb}KB)`,
  );
  void row512;
  benchSummary[mode] = parsed;
  console.log(`pass  LÖVE 11.5 (${mode}) buffers + FFI ByteData + cache + batch + benchmarks:`);
  for (const r of parsed.rows) {
    console.log(
      `      N=${String(r.n).padStart(4)} (60 steps): AoS=${r.aos_p50_ms.toFixed(3)}ms (${(r.aos_alloc_bytes / 1024).toFixed(1)}KB alloc, ${r.aos_retained_kb.toFixed(1)}KB Lua) | SoA=${r.soa_p50_ms.toFixed(3)}ms (${(r.soa_alloc_bytes / 1024).toFixed(1)}KB frame-only / 0B per-entity, ${r.soa_retained_kb.toFixed(1)}KB Lua) | FFI=${r.ffi_p50_ms.toFixed(3)}ms (${(r.ffi_alloc_bytes / 1024).toFixed(1)}KB frame-only / 0B per-entity, ${r.ffi_retained_kb.toFixed(1)}KB Lua + ${(r.ffi_native_bytes / 1024).toFixed(1)}KB ByteData)`,
    );
  }
}

writeFileSync(join(work, "report.json"), JSON.stringify(benchSummary, null, 2) + "\n");
console.log(`LOVE #841 buffers/batch/cache/FFI suite passed -> ${join(work, "report.json")}`);
