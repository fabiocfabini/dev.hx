//! Container side of SSH agent forwarding (see dc_core::agent): listen on
//! the socket given as the only argument and carry its connections over
//! stdin/stdout until stdin ends.

fn main() {
    let Some(path) = std::env::args_os().nth(1) else {
        eprintln!("usage: dc-agent-relay <socket>");
        std::process::exit(2);
    };
    if let Err(e) = dc_core::agent::serve(
        std::path::Path::new(&path),
        std::io::stdin().lock(),
        std::io::stdout(),
    ) {
        eprintln!("dc-agent-relay: {e}");
        std::process::exit(1);
    }
}
