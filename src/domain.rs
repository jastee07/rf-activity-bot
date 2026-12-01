use std::{collections::BTreeMap, fmt, str::FromStr};

use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Month(pub NaiveDate);

impl Month {
    pub fn current() -> Self {
        let today = Utc::now().date_naive();
        Self(today.with_day(1).expect("first day exists"))
    }

    pub fn previous(self) -> Self {
        Self((self.0 - chrono::Duration::days(1)).with_day(1).unwrap())
    }

    pub fn label(self) -> String {
        self.0.format("%B %Y").to_string()
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.format("%Y-%m"))
    }
}

impl FromStr for Month {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        ensure!(
            s.len() == 7 && s.as_bytes()[4] == b'-',
            "Use YYYY-MM, for example 2026-11."
        );
        ensure!(
            s.bytes()
                .enumerate()
                .all(|(i, b)| i == 4 || b.is_ascii_digit()),
            "Use YYYY-MM."
        );
        let date = NaiveDate::parse_from_str(&format!("{s}-01"), "%Y-%m-%d")
            .context("Invalid calendar month; use YYYY-MM.")?;
        ensure!(
            (2000..=9999).contains(&date.year()),
            "Month must be in 2000–9999."
        );
        Ok(Self(date))
    }
}

impl TryFrom<String> for Month {
    type Error = anyhow::Error;
    fn try_from(s: String) -> Result<Self> {
        s.parse()
    }
}
impl From<Month> for String {
    fn from(value: Month) -> Self {
        value.to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    Messages,
    Voice,
    Wom,
    Level,
}

impl Metric {
    pub const ALL: [Self; 4] = [Self::Messages, Self::Voice, Self::Wom, Self::Level];
    pub fn key(self) -> &'static str {
        match self {
            Self::Messages => "messages",
            Self::Voice => "voice",
            Self::Wom => "wom",
            Self::Level => "level",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Messages => "Messages",
            Self::Voice => "Voice hours",
            Self::Wom => "WOM points",
            Self::Level => "Discord level",
        }
    }
    pub fn format(self, value: f64) -> String {
        if self == Self::Voice {
            format!("{value:.1}h")
        } else {
            format!("{value:.0}")
        }
    }
}
impl FromStr for Metric {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|m| m.key() == s)
            .context("Unknown activity metric.")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    AllTime,
    Month(Month),
}
impl Period {
    pub fn parse(s: &str, now: Month) -> Result<Self> {
        match s {
            "all" | "all-time" => Ok(Self::AllTime),
            "this-month" => Ok(Self::Month(now)),
            "last-month" => Ok(Self::Month(now.previous())),
            _ => Ok(Self::Month(s.parse()?)),
        }
    }
    pub fn key(self) -> String {
        match self {
            Self::AllTime => "all".into(),
            Self::Month(m) => m.to_string(),
        }
    }
    pub fn label(self) -> String {
        match self {
            Self::AllTime => "All time".into(),
            Self::Month(m) => m.label(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    // username is intentionally not deserialized or exposed to the bot.
    pub display_name: String,
    pub xp: u64,
    pub level: u64,
    pub messages: u64,
    pub vc_hours: f64,
    pub wom_points: u64,
    pub messages_by_month: BTreeMap<Month, u64>,
    pub vc_hours_by_month: BTreeMap<Month, f64>,
    pub wom_points_by_file: BTreeMap<String, u64>,
    #[serde(skip)]
    pub wom_by_month: BTreeMap<Month, u64>,
}

impl Member {
    pub fn value(&self, metric: Metric, period: Period) -> f64 {
        match (metric, period) {
            (Metric::Messages, Period::AllTime) => self.messages as f64,
            (Metric::Voice, Period::AllTime) => self.vc_hours,
            (Metric::Wom, Period::AllTime) => self.wom_points as f64,
            (Metric::Level, _) => self.level as f64,
            (Metric::Messages, Period::Month(m)) => {
                *self.messages_by_month.get(&m).unwrap_or(&0) as f64
            }
            (Metric::Voice, Period::Month(m)) => *self.vc_hours_by_month.get(&m).unwrap_or(&0.0),
            (Metric::Wom, Period::Month(m)) => *self.wom_by_month.get(&m).unwrap_or(&0) as f64,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub members: BTreeMap<String, Member>,
    pub source_modified: chrono::DateTime<Utc>,
    pub fingerprint: String,
    pub source: SnapshotSource,
}

#[derive(Clone, Debug)]
pub enum SnapshotSource {
    Local,
    GitHub {
        checked_at: chrono::DateTime<Utc>,
        modified_known: bool,
        stale_reason: Option<String>,
    },
}

#[derive(Debug)]
pub struct Standing<'a> {
    pub id: &'a str,
    pub member: &'a Member,
    pub rank: usize,
    pub value: f64,
}

impl Snapshot {
    pub fn from_json(
        bytes: &[u8],
        source_modified: chrono::DateTime<Utc>,
        fingerprint: String,
    ) -> Result<Self> {
        let mut members: BTreeMap<String, Member> =
            serde_json::from_slice(bytes).context("Invalid leaderboard export")?;
        ensure!(!members.is_empty(), "Leaderboard export is empty.");
        for (id, member) in &mut members {
            ensure!(
                id.parse::<u64>().is_ok_and(|id| id > 0),
                "Export contains an invalid Discord member ID."
            );
            ensure!(
                !member.display_name.trim().is_empty()
                    && member.display_name.chars().count() <= 100,
                "Export contains an invalid display name."
            );
            ensure!(
                member.vc_hours.is_finite()
                    && member.vc_hours >= 0.0
                    && member
                        .vc_hours_by_month
                        .values()
                        .all(|v| v.is_finite() && *v >= 0.0),
                "Voice hours must be finite and nonnegative."
            );
            // Ranking uses f64 so reject values above its exact integer range.
            ensure!(
                [member.xp, member.level, member.messages, member.wom_points]
                    .into_iter()
                    .chain(member.messages_by_month.values().copied())
                    .chain(member.wom_points_by_file.values().copied())
                    .all(|v| v <= 9_007_199_254_740_991),
                "Activity count exceeds supported precision."
            );
            for (file, points) in &member.wom_points_by_file {
                let stem = file
                    .strip_prefix("wom-leaderboard-")
                    .and_then(|s| s.strip_suffix(".json"))
                    .context("Invalid WOM source filename.")?;
                let (month, year) = stem.split_once('-').context("Invalid WOM source month.")?;
                let month_number: u32 = month.parse().context("Invalid WOM source month.")?;
                let m: Month = format!("{year}-{month_number:02}").parse()?;
                let total = member.wom_by_month.entry(m).or_default();
                *total = total
                    .checked_add(*points)
                    .context("WOM monthly total overflow.")?;
                ensure!(
                    *total <= 9_007_199_254_740_991,
                    "WOM total exceeds supported precision."
                );
            }
        }
        Ok(Self {
            members,
            source_modified,
            fingerprint,
            source: SnapshotSource::Local,
        })
    }

    pub fn is_stale(&self) -> bool {
        matches!(
            &self.source,
            SnapshotSource::GitHub {
                stale_reason: Some(_),
                ..
            }
        )
    }

    pub fn months(&self, metric: Metric) -> Vec<Month> {
        let mut months = std::collections::BTreeSet::new();
        for m in self.members.values() {
            match metric {
                Metric::Messages => months.extend(m.messages_by_month.keys().copied()),
                Metric::Voice => months.extend(m.vc_hours_by_month.keys().copied()),
                Metric::Wom => months.extend(m.wom_by_month.keys().copied()),
                Metric::Level => (),
            }
        }
        months.into_iter().rev().collect()
    }

    pub fn validate_period(&self, metric: Metric, period: Period) -> Result<()> {
        if let Period::Month(month) = period {
            ensure!(
                metric != Metric::Level,
                "Discord levels are lifetime standings. Choose All time."
            );
            ensure!(
                self.months(metric).contains(&month),
                "No {} data was exported for {}.",
                metric.label(),
                month
            );
        }
        Ok(())
    }

    pub fn standings(&self, metric: Metric, period: Period) -> Result<Vec<Standing<'_>>> {
        self.validate_period(metric, period)?;
        let mut rows: Vec<_> = self
            .members
            .iter()
            .filter_map(|(id, member)| {
                let value = member.value(metric, period);
                (matches!(period, Period::AllTime) || value > 0.0).then_some(Standing {
                    id,
                    member,
                    rank: 0,
                    value,
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            b.value
                .total_cmp(&a.value)
                .then_with(|| {
                    if metric == Metric::Level {
                        b.member.xp.cmp(&a.member.xp)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| {
                    a.member
                        .display_name
                        .to_lowercase()
                        .cmp(&b.member.display_name.to_lowercase())
                })
                .then_with(|| a.id.cmp(b.id))
        });
        for i in 0..rows.len() {
            rows[i].rank = if i > 0
                && rows[i].value == rows[i - 1].value
                && (metric != Metric::Level || rows[i].member.xp == rows[i - 1].member.xp)
            {
                rows[i - 1].rank
            } else {
                i + 1
            };
        }
        Ok(rows)
    }

    pub fn member(&self, id: &str) -> Result<&Member> {
        self.members
            .get(id)
            .context("That member is not in the activity export yet.")
    }

    pub fn latest_month(&self) -> Result<Month> {
        self.months(Metric::Messages)
            .first()
            .copied()
            .context("No monthly message history in export.")
    }
}

#[derive(Clone, Copy, Debug)]
pub struct XpCurve {
    pub base: u64,
    pub per_level: u64,
}
impl XpCurve {
    pub fn progress(self, member: &Member) -> Option<(u64, u64)> {
        let required = self
            .base
            .checked_add(self.per_level.checked_mul(member.level)?)?;
        (required > 0 && member.xp < required).then_some((member.xp, required))
    }
}

// Strip control characters and neutralize Discord formatting/mentions in exported names.
pub fn plain_name(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(max)
        .collect()
}
pub fn discord_name(s: &str) -> String {
    let mut out = String::new();
    for c in plain_name(s, 32).chars() {
        if "\\*_~`|><[]()#".contains(c) {
            out.push('\\');
        }
        out.push(c);
        if c == '@' {
            out.push('\u{200b}');
        }
    }
    out
}

pub fn change(current: f64, previous: f64) -> String {
    if previous == 0.0 {
        if current > 0.0 {
            "new activity".into()
        } else {
            "no change".into()
        }
    } else {
        format!("{:+.1}%", (current - previous) / previous * 100.0)
    }
}

pub fn require_month(period: Period) -> Result<Month> {
    match period {
        Period::Month(m) => Ok(m),
        Period::AllTime => bail!("Choose a month for this command."),
    }
}
