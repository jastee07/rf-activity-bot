use anyhow::Result;
use serenity::builder::{CreateEmbed, CreateEmbedFooter};

use crate::domain::{
    Metric, Month, Period, Snapshot, SnapshotSource, XpCurve, change, discord_name, plain_name,
};

pub const PAGE_SIZE: usize = 10;
const GREEN: u32 = 0x2edb70;

pub fn footer(snapshot: &Snapshot) -> CreateEmbedFooter {
    CreateEmbedFooter::new(source_status(snapshot))
}

pub fn source_status(snapshot: &Snapshot) -> String {
    let revision = snapshot.fingerprint.chars().take(8).collect::<String>();
    match &snapshot.source {
        SnapshotSource::Local => format!(
            "Source file modified {} UTC • {revision}",
            snapshot.source_modified.format("%d %b %Y %H:%M")
        ),
        SnapshotSource::GitHub {
            checked_at,
            modified_known,
            stale_reason,
        } => {
            let updated = if *modified_known {
                format!(
                    "Updated {} UTC · ",
                    snapshot.source_modified.format("%d %b %Y %H:%M")
                )
            } else {
                String::new()
            };
            let checked = format!("checked {} UTC", checked_at.format("%d %b %H:%M"));
            match stale_reason {
                Some(reason) => {
                    format!("Cached GitHub data — {reason} · Last {checked} · {revision}")
                }
                None => format!("GitHub sync · {updated}{checked} · {revision}"),
            }
        }
    }
}

pub fn board(
    snapshot: &Snapshot,
    metric: Metric,
    period: Period,
    page: usize,
) -> Result<(CreateEmbed, usize)> {
    let rows = snapshot.standings(metric, period)?;
    let pages = rows.len().div_ceil(PAGE_SIZE).max(1);
    let page = page.min(pages - 1);
    let lines: Vec<_> = rows
        .iter()
        .skip(page * PAGE_SIZE)
        .take(PAGE_SIZE)
        .map(|row| {
            let medal = match row.rank {
                1 => "🥇",
                2 => "🥈",
                3 => "🥉",
                _ => "",
            };
            let value = if metric == Metric::Level {
                format!("Level {} · {} XP", row.member.level, row.member.xp)
            } else {
                metric.format(row.value)
            };
            format!(
                "{medal} **#{rank}** {name} — **{value}**",
                rank = row.rank,
                name = discord_name(&row.member.display_name)
            )
        })
        .collect();
    let description = if lines.is_empty() {
        "No recorded activity for this period.".into()
    } else {
        lines.join("\n")
    };
    Ok((
        CreateEmbed::new()
            .title(format!("Rent Free · {}", metric.label()))
            .description(description)
            .color(GREEN)
            .field("Period", period.label(), true)
            .field(
                "Standings",
                format!("{} members · Page {} / {}", rows.len(), page + 1, pages),
                true,
            )
            .footer(footer(snapshot)),
        page,
    ))
}

fn activity_value(snapshot: &Snapshot, id: &str, metric: Metric, period: Period) -> String {
    if snapshot.validate_period(metric, period).is_err() {
        return "Not available".into();
    }
    metric.format(snapshot.members[id].value(metric, period))
}

pub fn rank(
    snapshot: &Snapshot,
    id: &str,
    period: Period,
    curve: Option<XpCurve>,
) -> Result<CreateEmbed> {
    let member = snapshot.member(id)?;
    let rows = snapshot.standings(Metric::Messages, period)?;
    let position = rows.iter().position(|row| row.id == id);
    let rank = position
        .map(|i| format!("#{} of {}", rows[i].rank, rows.len()))
        .unwrap_or_else(|| "No activity this month".into());
    let next = position
        .and_then(|i| rows[..i].iter().rev().find(|row| row.value > rows[i].value))
        .map(|ahead| {
            let difference = ahead.value - member.value(Metric::Messages, period);
            format!(
                "{} messages behind {}",
                Metric::Messages.format(difference),
                discord_name(&ahead.member.display_name)
            )
        });
    let mut embed = CreateEmbed::new()
        .title(format!(
            "{} · Activity",
            plain_name(&member.display_name, 32)
        ))
        .description(format!(
            "**Messages rank: {rank}**{}",
            next.map(|s| format!("\n{s}")).unwrap_or_default()
        ))
        .color(GREEN)
        .field("Period", period.label(), false)
        .field(
            "Messages",
            activity_value(snapshot, id, Metric::Messages, period),
            true,
        )
        .field(
            "Voice",
            activity_value(snapshot, id, Metric::Voice, period),
            true,
        )
        .field(
            "WOM points",
            activity_value(snapshot, id, Metric::Wom, period),
            true,
        )
        .field("Discord level", member.level.to_string(), true)
        .field("Current level XP", member.xp.to_string(), true)
        .footer(footer(snapshot));
    if let Some((xp, required)) = curve.and_then(|c| c.progress(member)) {
        let filled = (xp as f64 / required as f64 * 16.0).floor() as usize;
        embed = embed.field(
            "Next level",
            format!(
                "{}{}\n{} XP remaining",
                "▰".repeat(filled),
                "▱".repeat(16 - filled),
                required - xp
            ),
            false,
        );
    }
    Ok(embed)
}

pub fn activity(snapshot: &Snapshot, id: &str, month: Month) -> Result<CreateEmbed> {
    let member = snapshot.member(id)?;
    snapshot.validate_period(Metric::Messages, Period::Month(month))?;
    let mut embed = CreateEmbed::new()
        .title(format!(
            "{} · {}",
            plain_name(&member.display_name, 32),
            month.label()
        ))
        .color(GREEN)
        .description(format!("Compared with {}", month.previous().label()))
        .footer(footer(snapshot));
    for metric in [Metric::Messages, Metric::Voice, Metric::Wom] {
        let current = Period::Month(month);
        let previous = Period::Month(month.previous());
        let value = if snapshot.validate_period(metric, current).is_err() {
            "No export for this month".into()
        } else {
            let c = member.value(metric, current);
            let comparison = if snapshot.validate_period(metric, previous).is_ok() {
                change(c, member.value(metric, previous))
            } else {
                "previous month unavailable".into()
            };
            format!("**{}**\n{}", metric.format(c), comparison)
        };
        embed = embed.field(metric.label(), value, true);
    }
    Ok(embed)
}

pub fn recap(snapshot: &Snapshot, month: Month) -> Result<CreateEmbed> {
    snapshot.validate_period(Metric::Messages, Period::Month(month))?;
    let mut embed = CreateEmbed::new()
        .title(format!("Rent Free · {} recap", month.label()))
        .description("Celebrating the clan’s activity. Standings reflect the source export.")
        .color(0xf0d478)
        .footer(footer(snapshot));
    for metric in [Metric::Messages, Metric::Voice, Metric::Wom] {
        let text = match snapshot.standings(metric, Period::Month(month)) {
            Ok(rows) if !rows.is_empty() => {
                let winners = rows
                    .iter()
                    .take(3)
                    .map(|r| {
                        format!(
                            "**#{}** {} · {}",
                            r.rank,
                            discord_name(&r.member.display_name),
                            metric.format(r.value)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let total: f64 = rows.iter().map(|r| r.value).sum();
                format!("{winners}\n\nClan total: **{}**", metric.format(total))
            }
            Ok(_) => "No recorded activity".into(),
            Err(_) => "No export for this month".into(),
        };
        embed = embed.field(metric.label(), text, false);
    }
    Ok(embed)
}

pub fn rules() -> CreateEmbed {
    CreateEmbed::new().title("Rent Free · How standings work").color(GREEN)
        .description("Choose Messages, Voice hours, WOM points, or Discord level. Each has its own standings; there is no combined activity score.")
        .field("Periods", "Activity supports calendar months and all time. Discord levels are lifetime only. Months use the source export’s boundaries; the bot does not rebucket activity.", false)
        .field("Ties", "Equal activity shares a rank (1, 1, 3). Discord levels break ties using XP within the current level. Names then determine display order only.", false)
        .field("What counts", "Values come from the existing clan activity export. The bot does not award XP or collect messages/voice activity. Counting rules and exclusions are controlled by the source tracker.", false)
        .field("Updates & privacy", "The bot reads the configured activity export. GitHub sync refreshes periodically; the footer shows the last successful check and labels cached data if a refresh fails. Timestamps do not guarantee complete activity coverage. Cards show display names only.", false)
        .field("Commands", "`/leaderboard` · `/rank` · `/activity`\nStaff: `/setup` · `/recap`", false)
}
