use std::sync::{Arc, atomic::AtomicBool};

use anyhow::{Context, Result};
use clap::Parser;
use rf_activity_bot::{
    config::{self, Args, Command, DiscordConfig},
    discord::{self, App, Handler},
    domain::{Metric, Period},
    native, render,
    repository::{ActivityRepository, JsonRepository},
    state::StateStore,
};
use serenity::all::{Client, GatewayIntents, GuildId, Http};

#[tokio::main]
async fn main() -> Result<()> {
    // A missing .env is normal in containers. Other errors should not hide a bad config.
    match dotenvy::dotenv() {
        Ok(_) => (),
        Err(dotenvy::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e).context("Cannot load .env"),
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "rf_activity_bot=info,warn".into()),
        )
        .init();
    let args = Args::parse();
    let use_github = match args.source {
        config::Source::Auto => args.github_url.is_some(),
        config::Source::Local => false,
        config::Source::Github => true,
    };
    let repository: Arc<dyn ActivityRepository> = if use_github {
        Arc::new(rf_activity_bot::github::GitHubRepository::new(
            args.github_url
                .as_deref()
                .context("Set ACTIVITY_GITHUB_URL for the GitHub source.")?,
            std::env::var("ACTIVITY_GITHUB_TOKEN").ok(),
            std::time::Duration::from_secs(args.refresh_seconds),
        )?)
    } else {
        Arc::new(JsonRepository::new(args.data))
    };
    let snapshot = repository.snapshot().await?;
    let curve = config::xp_curve()?;
    match args.command {
        Command::Check => {
            println!("Valid activity export: {} members", snapshot.members.len());
            for metric in Metric::ALL {
                println!(
                    "{}: {} monthly periods",
                    metric.label(),
                    snapshot.months(metric).len()
                );
            }
            println!("SHA-256: {}", snapshot.fingerprint);
            println!("{}", render::source_status(&snapshot));
            println!(
                "XP progress: {}",
                if curve.is_some() {
                    "configured (verify against source tracker)"
                } else {
                    "hidden until configured"
                }
            );
        }
        Command::MarkComplete { through } => {
            anyhow::ensure!(
                through <= chrono::Utc::now().date_naive(),
                "Complete-through date cannot be in the future."
            );
            let parent = args
                .watermark
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(std::path::Path::new("."));
            std::fs::create_dir_all(parent)?;
            let temporary = args.watermark.with_extension("tmp");
            let watermark = discord::Watermark {
                complete_through: through,
                sha256: snapshot.fingerprint.clone(),
            };
            std::fs::write(&temporary, serde_json::to_vec_pretty(&watermark)?)?;
            std::fs::rename(temporary, &args.watermark)?;
            println!(
                "Marked this exact export complete through {through}. File: {}",
                args.watermark.display()
            );
        }
        Command::Preview {
            output,
            member,
            month,
        } => {
            let month = match month {
                Some(m) => m.parse()?,
                None => snapshot.latest_month()?,
            };
            let period = Period::Month(month);
            let rows = snapshot.standings(Metric::Messages, period)?;
            let id = member
                .as_deref()
                .or_else(|| rows.first().map(|r| r.id))
                .context("No active members in this month; specify --member.")?;
            std::fs::create_dir_all(&output)?;
            let controls = discord::BoardState {
                owner: 1,
                metric: Metric::Messages,
                period,
                page: 0,
            }
            .components(&snapshot, rows.len().div_ceil(render::PAGE_SIZE).max(1));
            let embed = serde_json::json!({
                "leaderboard": native::message(&render::board(&snapshot, Metric::Messages, period, 0)?.0, &controls),
                "rank": native::message(&render::rank(&snapshot, id, period, curve)?, &[]),
                "activity": native::message(&render::activity(&snapshot, id, month)?, &[]),
                "recap": native::message(&render::recap(&snapshot, month)?, &[]),
                "rules": native::message(&render::rules(), &[]),
            });
            std::fs::write(
                output.join("embeds.json"),
                serde_json::to_vec_pretty(&embed)?,
            )?;
            println!(
                "Wrote data embeds and controls to {}/embeds.json",
                output.display()
            );
        }
        Command::Register => {
            let config = DiscordConfig::from_env()?;
            let http = Http::new(&config.token);
            verify_bot_identity(&http, config.expected_bot_id).await?;
            let application = http
                .get_current_application_info()
                .await
                .context("Cannot identify the Discord application; check DISCORD_TOKEN.")?;
            http.set_application_id(application.id);
            // Upsert by name: preserve unrelated commands if this app is shared.
            for command in discord::commands() {
                GuildId::new(config.guild_id).create_command(&http, command).await.context("Cannot register command; check token, guild ID and application installation.")?;
            }
            println!(
                "Registered /leaderboard, /rank, /activity, /rules, /setup, /recap in the configured guild."
            );
        }
        Command::Run => {
            let config = DiscordConfig::from_env()?;
            verify_bot_identity(&Http::new(&config.token), config.expected_bot_id).await?;
            let app = Arc::new(App {
                guild_id: config.guild_id,
                test_channel_id: config.test_channel_id,
                repository,
                state: StateStore::open(args.state, config.guild_id)?,
                curve,
                watermark_path: args.watermark,
            });
            // Interactions only: no privileged intents, message content or member scraping.
            let mut client = Client::builder(&config.token, GatewayIntents::empty())
                .event_handler(Handler {
                    app,
                    scheduler_started: AtomicBool::new(false),
                })
                .await
                .context("Cannot initialize Discord client.")?;
            let shards = client.shard_manager.clone();
            tokio::select! {
                result = client.start() => result.context("Discord client stopped unexpectedly")?,
                result = shutdown_signal() => {
                    result?;
                    tracing::info!("Shutting down Discord bot");
                    shards.shutdown_all().await;
                }
            }
        }
    }
    Ok(())
}

async fn verify_bot_identity(http: &Http, expected: Option<u64>) -> Result<()> {
    if let Some(expected) = expected {
        let user = http
            .get_current_user()
            .await
            .context("Cannot verify the test bot identity.")?;
        anyhow::ensure!(
            user.id.get() == expected,
            "Token identity does not match EXPECTED_BOT_ID; refusing to register or run."
        );
        tracing::info!(bot_id = %user.id, "Verified restricted test bot identity");
    }
    Ok(())
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = terminate.recv() => (),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}
