//! Dynamic library crate for fast incremental linking (`--features approximate/dynamic_linking`).
//!
//! When enabled, Cargo links the entire `approximate` engine into a single shared library
//! (`approx_dylib.dll` / `libapprox_dylib.so` / `libapprox_dylib.dylib`), so game/example
//! rebuilds skip re-linking `wgpu`, `rapier3d`, `egui`, and engine internals.

#[allow(unused_imports)]
use approx_app as _;
#[allow(unused_imports)]
use approx_core as _;
#[allow(unused_imports)]
use approx_net as _;
#[allow(unused_imports)]
use approx_physics as _;
#[allow(unused_imports)]
use approx_render as _;
