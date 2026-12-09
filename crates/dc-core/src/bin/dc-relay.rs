//! Container side of the host-service relay (see dc_core::relay): listen on
//! the socket given as the only argument and carry its connections over
//! stdin/stdout until stdin ends.

fn main() {
    let Some(path) = std::env::args_os().nth(1) else {
        eprintln!("usage: dc-relay <socket>");
        std::process::exit(2);
    };
    if let Err(e) = dc_core::relay::serve(
        std::path::Path::new(&path),
        std::io::stdin().lock(),
        std::io::stdout(),
    ) {
        eprintln!("dc-relay: {e}");
        std::process::exit(1);
    }
}
