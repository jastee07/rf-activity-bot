use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::domain::Month;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct GuildState {
    pub recap_channel: Option<u64>,
    pub auto_recap: bool,
    pub enabled_at: Option<DateTime<Utc>>,
    pub deliveries: BTreeMap<Month, Delivery>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Delivery {
    Pending {
        started_at: DateTime<Utc>,
        channel_id: u64,
    },
    Sent {
        message_id: u64,
        channel_id: u64,
    },
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct State {
    // Bind state to the configured guild; accidental config changes fail closed.
    guild_id: Option<u64>,
    settings: GuildState,
}

pub struct StateStore {
    path: PathBuf,
    state: Mutex<State>,
    _lock: File,
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

impl StateStore {
    pub fn open(path: PathBuf, guild_id: u64) -> Result<Self> {
        std::fs::create_dir_all(parent(&path))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.with_extension("lock"))?;
        lock.try_lock_exclusive()
            .context("Another bot process is using this state file.")?;
        let mut state: State = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context(
                "Invalid bot state; restore from backup rather than resetting delivery history.",
            )?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            state.guild_id.is_none_or(|id| id == guild_id),
            "State belongs to a different Discord guild. Use a separate BOT_STATE_PATH."
        );
        state.guild_id = Some(guild_id);
        Ok(Self {
            path,
            state: Mutex::new(state),
            _lock: lock,
        })
    }

    fn persist(&self, state: &State) -> Result<()> {
        let temporary = self.path.with_extension("tmp");
        let mut file = File::create(&temporary)?;
        file.write_all(&serde_json::to_vec_pretty(state)?)?;
        file.sync_all()?;
        std::fs::rename(temporary, &self.path)?;
        File::open(parent(&self.path))?.sync_all()?;
        Ok(())
    }

    pub async fn settings(&self) -> GuildState {
        self.state.lock().await.settings.clone()
    }

    pub async fn configure(
        &self,
        channel: Option<u64>,
        enabled: Option<bool>,
    ) -> Result<GuildState> {
        let mut state = self.state.lock().await;
        let mut next = state.clone();
        if let Some(id) = channel {
            next.settings.recap_channel = Some(id);
        }
        if let Some(enabled) = enabled {
            ensure!(
                !enabled || next.settings.recap_channel.is_some(),
                "Choose a recap channel before enabling automatic recaps."
            );
            if enabled && !next.settings.auto_recap {
                next.settings.enabled_at = Some(Utc::now());
            }
            next.settings.auto_recap = enabled;
        }
        self.persist(&next)?;
        *state = next;
        Ok(state.settings.clone())
    }

    /// Reserve before contacting Discord. An ambiguous network outcome stays pending, never silently reposted.
    pub async fn reserve(&self, month: Month, channel_id: u64) -> Result<()> {
        self.reserve_for_publish(month, channel_id, None).await
    }

    pub async fn reserve_for_publish(
        &self,
        month: Month,
        channel_id: u64,
        automatic_enabled_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        let mut state = self.state.lock().await;
        if let Some(enabled_at) = automatic_enabled_at {
            ensure!(
                state.settings.auto_recap
                    && state.settings.recap_channel == Some(channel_id)
                    && state.settings.enabled_at == Some(enabled_at),
                "Automatic recap settings changed during preparation; publishing cancelled."
            );
        }
        ensure!(
            !state.settings.deliveries.contains_key(&month),
            "A recap for {month} is already sent or pending. Check /setup before retrying."
        );
        let mut next = state.clone();
        next.settings.deliveries.insert(
            month,
            Delivery::Pending {
                started_at: Utc::now(),
                channel_id,
            },
        );
        self.persist(&next)?;
        *state = next;
        Ok(())
    }

    pub async fn mark_sent(&self, month: Month, channel_id: u64, message_id: u64) -> Result<()> {
        let mut state = self.state.lock().await;
        ensure!(
            matches!(state.settings.deliveries.get(&month), Some(Delivery::Pending { channel_id: id, .. }) if *id == channel_id),
            "Delivery reservation is missing or belongs to another channel."
        );
        let mut next = state.clone();
        next.settings.deliveries.insert(
            month,
            Delivery::Sent {
                channel_id,
                message_id,
            },
        );
        self.persist(&next)?;
        *state = next;
        Ok(())
    }

    pub async fn clear_pending(&self, month: Month) -> Result<()> {
        let mut state = self.state.lock().await;
        ensure!(
            matches!(
                state.settings.deliveries.get(&month),
                Some(Delivery::Pending { .. })
            ),
            "Only a pending delivery can be cleared; sent recaps cannot be reset."
        );
        let mut next = state.clone();
        next.settings.deliveries.remove(&month);
        self.persist(&next)?;
        *state = next;
        Ok(())
    }
}
