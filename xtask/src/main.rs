use anyhow::Result;
use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::{Shell, generate};
use std::{fs, path::PathBuf};
use wfas_server::cli::Cli;

#[derive(Parser)]
struct Task {
    #[command(subcommand)]
    command: TaskCommand,
}

#[derive(Subcommand)]
enum TaskCommand {
    /// Generate the man page and Bash, Fish, and Zsh completions.
    Dist {
        #[arg(long, default_value = "target/dist")]
        out_dir: PathBuf,
    },
}

fn main() -> Result<()> {
    let TaskCommand::Dist { out_dir } = Task::parse().command;
    fs::create_dir_all(&out_dir)?;
    let name = "wfas-server";
    for (shell, extension) in [
        (Shell::Bash, "bash"),
        (Shell::Fish, "fish"),
        (Shell::Zsh, "zsh"),
    ] {
        let mut file =
            fs::File::create(out_dir.join(format!("{name}.{extension}")))?;
        generate(shell, &mut Cli::command(), name, &mut file);
    }
    let mut command = Cli::command();
    command.build();
    for page in std::iter::once(&command).chain(command.get_subcommands()) {
        let title = page.get_display_name().unwrap_or(name);
        let mut file = fs::File::create(out_dir.join(format!("{title}.1")))?;
        clap_mangen::Man::new(page.clone()).render(&mut file)?;
    }
    Ok(())
}
