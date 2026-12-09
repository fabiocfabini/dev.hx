//! devcontainer.hx core: a devcontainer.json subset over the docker CLI,
//! plus workspace discovery, trust and Helix config sync. No Steel here.

pub mod discovery;
pub mod editor;
pub mod engine;
pub mod git;
pub mod jsonc;
pub mod paths;
pub mod relay;
pub mod spec;
pub mod sync;
pub mod trust;
pub mod util;

/// The most useful line of a failed command's log: the last `Error:` /
/// `ERROR` line, trimmed.
pub fn failure_reason(log: &str) -> Option<String> {
    let line = log
        .lines()
        .rev()
        .find(|l| l.contains("Error:") || l.contains("error:"))
        .or_else(|| log.lines().rev().find(|l| l.contains("ERROR")))?;
    let mut short: String = line.trim().chars().take(200).collect();
    if line.trim().chars().count() > 200 {
        short.push('…');
    }
    (!short.is_empty()).then_some(short)
}
