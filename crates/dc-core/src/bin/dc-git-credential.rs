//! Git credential helper in the container: asks the host's git (see
//! dc_core::git). Git runs it as `dc-git-credential get|store|erase`.

fn main() {
    let op = std::env::args().nth(1).unwrap_or_default();
    // Never fail git: with no answer it goes on to its prompt.
    let _ = dc_core::git::helper(&op, std::io::stdin().lock(), std::io::stdout());
}
