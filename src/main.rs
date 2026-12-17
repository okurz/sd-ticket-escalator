use anyhow::Result;
use clap::Parser;
use sd_ticket_escalator::cli::Cli;
use sd_ticket_escalator::config::Config;

fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = Config::load(cli.config.as_deref())?;
    let dry_run = cli.dry_run(&config);
    println!(
        "{}: not implemented yet (dry-run: {dry_run})",
        cli.command.name()
    );
    Ok(())
}
