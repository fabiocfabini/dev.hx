//! devcontainer.hx native module: the container engine (dc-core) and a PTY
//! plus VT100 screen that a Steel component draws inside Helix. Exposed to Scheme as
//! `devcontainer-hx/native` via `#%require-dylib "libdc_native"`.


pub mod keys;
pub mod mouse;
