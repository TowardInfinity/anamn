//! `anamn completions ...` (P4c, #89): print a shell script for the whole
//! clap tree. Needs neither the store nor the key.

use crate::{Cli, Error, Failure};

/// Print the completion script for `shell` to stdout.
pub fn print(shell: &str) -> Result<(), Failure> {
    use clap::CommandFactory as _;
    let generator = match shell {
        "bash" => clap_complete::Shell::Bash,
        "zsh" => clap_complete::Shell::Zsh,
        "fish" => clap_complete::Shell::Fish,
        other => {
            return Err(Failure::new(Error::Invalid(format!(
                "completions: unknown shell `{other}` (want bash|zsh|fish)"
            ))));
        }
    };
    let mut cmd = Cli::command();
    clap_complete::generate(generator, &mut cmd, "anamn", &mut std::io::stdout());
    Ok(())
}
