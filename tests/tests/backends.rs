//! End-to-end profile, observation, and LÖVE `.love` bundle integration tests
//! against the committed `backends/lua/package/component.wasm`.

mod common;

#[path = "backends/love_bundle.rs"]
mod love_bundle;
#[path = "backends/lua_ffi_import.rs"]
mod lua_ffi_import;
#[path = "backends/lua_observations.rs"]
mod lua_observations;
#[path = "backends/lua_profiles.rs"]
mod lua_profiles;
