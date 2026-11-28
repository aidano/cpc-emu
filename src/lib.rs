#![allow(dead_code, unused)]

pub mod memory;
pub mod instruction_set;
pub mod runtime;
pub mod video;
pub mod audio;
pub mod devices;
pub mod dsk;
pub mod host;
pub mod joystick;
pub mod utils;
pub mod memory_browser;
#[cfg(feature = "ffi")]
pub mod ffi;
// UniFFI's scaffolding tag lives at the crate root; the proc-macro
// attributes in `ffi` (and any other module) resolve it via `crate::`.
#[cfg(feature = "ffi")]
uniffi::setup_scaffolding!("cpc_emu");
