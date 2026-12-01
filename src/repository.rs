use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::domain::Snapshot;

/// Database adapters implement this contract; Discord and rendering never read files directly.
#[async_trait]
pub trait ActivityRepository: Send + Sync {
    async fn snapshot(&self) -> Result<Arc<Snapshot>>;
    fn poll_interval(&self) -> Option<std::time::Duration> {
        None
    }
}

pub struct JsonRepository {
    path: PathBuf,
    cache: Mutex<Option<Arc<Snapshot>>>,
}
impl JsonRepository {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            cache: Mutex::new(None),
        }
    }
}

#[async_trait]
impl ActivityRepository for JsonRepository {
    async fn snapshot(&self) -> Result<Arc<Snapshot>> {
        let mut cache = self.cache.lock().await;
        let before = tokio::fs::metadata(&self.path)
            .await
            .context("Cannot read activity source metadata")?;
        ensure!(
            before.len() <= 32 * 1024 * 1024,
            "Activity export exceeds 32 MiB limit."
        );
        let bytes = tokio::fs::read(&self.path)
            .await
            .context("Cannot read activity export")?;
        let after = tokio::fs::metadata(&self.path).await?;
        let modified: chrono::DateTime<chrono::Utc> = after.modified()?.into();
        ensure!(
            before.modified()? == after.modified()? && before.len() == after.len(),
            "Activity export changed during loading; retry shortly. Use atomic file replacement."
        );
        let fingerprint = format!("{:x}", Sha256::digest(&bytes));
        if let Some(snapshot) = cache
            .as_ref()
            .filter(|s| s.fingerprint == fingerprint && s.source_modified == modified)
        {
            return Ok(snapshot.clone());
        }
        let snapshot = Arc::new(Snapshot::from_json(&bytes, modified, fingerprint)?);
        *cache = Some(snapshot.clone());
        Ok(snapshot)
    }
}
