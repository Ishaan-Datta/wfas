use anyhow::Result;
use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::{Shell, generate};
use std::{
    fs,
    path::{Path, PathBuf},
};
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
        // The static completion generators look for subcommand aliases.
        let mut command = Cli::command().mut_subcommands(|subcommand| {
            match subcommand.get_long_flag().map(|flag| format!("--{flag}")) {
                Some(alias) => subcommand.visible_alias(alias),
                None => subcommand,
            }
        });
        // The Bash generator splits hyphens in command names when building dispatch keys.
        let generator_name = if shell == Shell::Bash {
            "wfas_server"
        } else {
            name
        };
        let mut script = Vec::new();
        generate(shell, &mut command, generator_name, &mut script);
        let script = String::from_utf8(script)?;
        let script = match shell {
            Shell::Bash => script.replace(" wfas_server\n", " wfas-server\n"),
            // Let Fish's subcommand helper keep flag aliases in its argument list.
            Shell::Fish => {
                script.replace("argparse -s ", "argparse --ignore-unknown -s ")
            },
            _ => script,
        };
        fs::write(out_dir.join(format!("{name}.{extension}")), script)?;
    }
    let mut command = Cli::command();
    command.build();
    render_manpages(&command, &out_dir)
}

fn render_manpages(command: &clap::Command, out_dir: &Path) -> Result<()> {
    let title = command
        .get_display_name()
        .unwrap_or_else(|| command.get_name());
    let mut file = fs::File::create(out_dir.join(format!("{title}.1")))?;
    clap_mangen::Man::new(command.clone()).render(&mut file)?;
    if command.get_name() != "help" {
        for subcommand in command.get_subcommands() {
            render_manpages(subcommand, out_dir)?;
        }
    }
    Ok(())
}
