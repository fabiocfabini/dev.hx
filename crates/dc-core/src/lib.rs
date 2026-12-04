//! devcontainer.hx core: a devcontainer.json subset over the docker CLI,
//! plus workspace discovery, trust and Helix config sync. No Steel here.

pub mod discovery;
pub mod jsonc;
pub mod paths;
pub mod spec;
pub mod trust;
pub mod util;
