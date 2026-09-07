use anamn_core::hello;
use clap::Parser;

/// anamn: local-first AI-memory CLI.
///
/// WP0 stub: parses `--version`/`--help` and proves the binary links.
/// Full CLI tree (remember/get/search/...) lands in WP1+.
#[derive(Parser, Debug)]
#[command(name = "anamn", version, about = "Local-first AI-memory CLI")]
struct Cli {
    /// Print a one-line core status (WP0 smoke flag).
    #[arg(long)]
    status: bool,
}

fn main() {
    let cli = Cli::parse();
    if cli.status {
        println!("{}", hello());
    } else {
        println!("anamn {}", env!("CARGO_PKG_VERSION"));
    }
}
