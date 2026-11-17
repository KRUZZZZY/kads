use clap::Parser;

fn main() {
    // Rust ignores SIGPIPE, so a write to a closed pipe (`kads log | head`) panics inside `print!`.
    // The default disposition ends the process quietly, as a Unix filter does.
    #[cfg(unix)]
    restore_sigpipe();
    let cli = kads_cli::cli::Cli::parse();
    match kads_cli::run(cli) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
    }
}

/// Set SIGPIPE back to its default action (terminate). Called once, before any output.
#[cfg(unix)]
fn restore_sigpipe() {
    // SAFETY: `signal` with SIG_DFL only changes the disposition; it touches no Rust state.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}
