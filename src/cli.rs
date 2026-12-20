use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::config::Config;

#[derive(Debug, Parser, PartialEq, Eq)]
#[command(version, about)]
pub struct Cli {
    #[arg(long, global = true, env = "SD_TICKET_ESCALATOR_CONFIG")]
    pub config: Option<PathBuf>,
    #[arg(long, global = true, help = "Enable live Service Desk writes")]
    pub live: bool,
    #[arg(
        long,
        global = true,
        conflicts_with = "live",
        help = "Force dry-run mode even if config enables live writes"
    )]
    pub dry_run: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Audit open requests and print intended actions
    Audit,
    /// Run configured escalations (dry-run unless live mode is enabled)
    Run,
    /// Build the weekly requester and team digest
    Digest,
    /// Print the proposed consolidated SD tracking comment from local history
    ProcessUpdate,
    /// Validate config, secrets, and state offline without network calls
    Check,
}

impl Command {
    pub fn name(self) -> &'static str {
        match self {
            Self::Audit => "audit",
            Self::Run => "run",
            Self::Digest => "digest",
            Self::ProcessUpdate => "process-update",
            Self::Check => "check",
        }
    }
}

impl Cli {
    pub fn dry_run(&self, config: &Config) -> bool {
        if self.dry_run {
            true
        } else if self.live {
            false
        } else {
            !config.escalation.live
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_run_defaults_to_true_without_live_flags() {
        let cli = Cli::try_parse_from(["sd-ticket-escalator", "audit"]).unwrap();
        assert!(cli.dry_run(&Config::default()));
    }

    #[test]
    fn live_flag_disables_dry_run() {
        let cli = Cli::try_parse_from(["sd-ticket-escalator", "run", "--live"]).unwrap();
        assert!(!cli.dry_run(&Config::default()));
    }

    #[test]
    fn dry_run_flag_overrides_live_config() {
        let mut config = Config::default();
        config.escalation.live = true;
        let cli = Cli::try_parse_from(["sd-ticket-escalator", "run", "--dry-run"]).unwrap();
        assert!(cli.dry_run(&config));
    }

    #[test]
    fn live_and_dry_run_flags_conflict() {
        let result = Cli::try_parse_from(["sd-ticket-escalator", "run", "--live", "--dry-run"]);
        assert!(result.is_err());
    }
}
