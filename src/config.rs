use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use clap::Parser;

use crate::domain::XpCurve;

#[derive(Debug, Parser)]
#[command(version, about = "Discord-first Rent Free activity leaderboard")]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
    #[arg(long, env = "ACTIVITY_SOURCE", default_value = "auto", global = true)]
    pub source: Source,
    #[arg(long, env = "ACTIVITY_GITHUB_URL", global = true)]
    pub github_url: Option<String>,
    #[arg(
        long,
        env = "ACTIVITY_REFRESH_SECONDS",
        default_value = "60",
        global = true
    )]
    pub refresh_seconds: u64,
    #[arg(
        long,
        env = "ACTIVITY_JSON",
        default_value = "leaderboards/combined-leaderboard.json",
        global = true
    )]
    pub data: PathBuf,
    #[arg(
        long,
        env = "BOT_STATE_PATH",
        default_value = "runtime/state.json",
        global = true
    )]
    pub state: PathBuf,
    #[arg(
        long,
        env = "ACTIVITY_WATERMARK",
        default_value = "leaderboards/watermark.json",
        global = true
    )]
    pub watermark: PathBuf,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Source {
    Auto,
    Local,
    Github,
}

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Validate the data without contacting Discord.
    Check,
    /// Assert that this exact export contains all activity through the given date.
    MarkComplete {
        #[arg(long)]
        through: chrono::NaiveDate,
    },
    /// Write representative data embeds and controls without Discord credentials.
    Preview {
        #[arg(long, default_value = "previews")]
        output: PathBuf,
        #[arg(long)]
        member: Option<String>,
        #[arg(long)]
        month: Option<String>,
    },
    /// Create/update this bot's six commands in the configured guild.
    Register,
    /// Connect to Discord and run commands and the monthly scheduler.
    Run,
}

pub struct DiscordConfig {
    pub token: String,
    pub guild_id: u64,
    pub test_channel_id: Option<u64>,
    pub expected_bot_id: Option<u64>,
}
impl DiscordConfig {
    pub fn from_env() -> Result<Self> {
        let token = std::env::var("DISCORD_TOKEN")
            .context("Set DISCORD_TOKEN in .env or the environment.")?;
        ensure!(!token.trim().is_empty(), "DISCORD_TOKEN is empty.");
        let guild_id = std::env::var("DISCORD_GUILD_ID")
            .context("Set DISCORD_GUILD_ID.")?
            .parse::<u64>()
            .context("DISCORD_GUILD_ID must be a numeric Discord server ID.")?;
        ensure!(guild_id > 0, "DISCORD_GUILD_ID must be positive.");
        let test_channel_id = optional_id("TEST_CHANNEL_ID")?;
        let expected_bot_id = optional_id("EXPECTED_BOT_ID")?;
        ensure!(
            test_channel_id.is_some() == expected_bot_id.is_some(),
            "Restricted test mode requires both TEST_CHANNEL_ID and EXPECTED_BOT_ID."
        );
        Ok(Self {
            token,
            guild_id,
            test_channel_id,
            expected_bot_id,
        })
    }
}

fn optional_id(name: &str) -> Result<Option<u64>> {
    match std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        Some(value) => {
            let id: u64 = value
                .parse()
                .with_context(|| format!("{name} must be a numeric Discord ID."))?;
            ensure!(id > 0, "{name} must be positive.");
            Ok(Some(id))
        }
        None => Ok(None),
    }
}

pub fn xp_curve() -> Result<Option<XpCurve>> {
    match (
        std::env::var("XP_BASE").ok(),
        std::env::var("XP_PER_LEVEL").ok(),
    ) {
        (None, None) => Ok(None),
        (Some(base), Some(per_level)) => {
            let curve = XpCurve {
                base: base.parse().context("Invalid XP_BASE")?,
                per_level: per_level.parse().context("Invalid XP_PER_LEVEL")?,
            };
            ensure!(
                curve.base > 0 || curve.per_level > 0,
                "XP curve must have a positive requirement."
            );
            Ok(Some(curve))
        }
        _ => anyhow::bail!("Set both XP_BASE and XP_PER_LEVEL, or neither."),
    }
}
