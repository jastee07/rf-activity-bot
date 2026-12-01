use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::{
    Client, Url,
    header::{
        ACCEPT, AUTHORIZATION, ETAG, HeaderMap, HeaderValue, IF_NONE_MATCH, LAST_MODIFIED,
        RETRY_AFTER, USER_AGENT,
    },
};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::{
    domain::{Snapshot, SnapshotSource},
    repository::ActivityRepository,
};

const MAX_BYTES: usize = 32 * 1024 * 1024;

pub fn validate_url(value: &str) -> Result<Url> {
    let url =
        Url::parse(value).context("ACTIVITY_GITHUB_URL must be a GitHub Contents API URL.")?;
    ensure!(
        url.scheme() == "https"
            && url.host_str() == Some("api.github.com")
            && url.port_or_known_default() == Some(443)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "GitHub sync requires an HTTPS api.github.com URL without embedded credentials."
    );
    let segments: Vec<_> = url
        .path_segments()
        .context("Invalid GitHub sync path.")?
        .collect();
    ensure!(
        segments.len() >= 5
            && segments[0] == "repos"
            && !segments[1].is_empty()
            && !segments[2].is_empty()
            && segments[3] == "contents"
            && !segments[4].is_empty(),
        "Use the GitHub repository contents endpoint for a JSON file."
    );
    ensure!(
        url.query_pairs().all(|(key, _)| key == "ref"),
        "Only the ref query parameter is supported; put the token in ACTIVITY_GITHUB_TOKEN."
    );
    Ok(url)
}

struct FetchResponse {
    status: u16,
    etag: Option<HeaderValue>,
    modified: Option<DateTime<Utc>>,
    retry_after: Option<Duration>,
    bytes: Vec<u8>,
}

#[async_trait]
trait Transport: Send + Sync {
    async fn fetch(&self, etag: Option<HeaderValue>) -> Result<FetchResponse>;
}

struct GitHubHttp {
    client: Client,
    url: Url,
}

#[async_trait]
impl Transport for GitHubHttp {
    async fn fetch(&self, etag: Option<HeaderValue>) -> Result<FetchResponse> {
        let mut request = self.client.get(self.url.clone());
        if let Some(etag) = etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        // Do not log raw HTTP errors, headers or error response bodies: credentials stay private.
        let mut response = request
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("GitHub connection failed"))?;
        let status = response.status().as_u16();
        let headers = response.headers();
        let etag = headers.get(ETAG).cloned();
        let modified = headers
            .get(LAST_MODIFIED)
            .and_then(|s| s.to_str().ok())
            .and_then(|s| DateTime::parse_from_rfc2822(s).ok())
            .map(|date| date.with_timezone(&Utc));
        let retry_after = retry_delay(headers);
        let mut bytes = Vec::new();
        if status == 200 {
            ensure!(
                response
                    .content_length()
                    .is_none_or(|size| size <= MAX_BYTES as u64),
                "GitHub export exceeds 32 MiB"
            );
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| anyhow::anyhow!("GitHub download interrupted"))?
            {
                ensure!(
                    bytes.len().saturating_add(chunk.len()) <= MAX_BYTES,
                    "GitHub export exceeds 32 MiB"
                );
                bytes.extend_from_slice(&chunk);
            }
        }
        Ok(FetchResponse {
            status,
            etag,
            modified,
            retry_after,
            bytes,
        })
    }
}

fn retry_delay(headers: &HeaderMap) -> Option<Duration> {
    let after = headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.parse::<u64>().ok().map(Duration::from_secs).or_else(|| {
                DateTime::parse_from_rfc2822(v).ok().map(|date| {
                    Duration::from_secs((date.timestamp() - Utc::now().timestamp()).max(0) as u64)
                })
            })
        });
    let reset = if headers
        .get("x-ratelimit-remaining")
        .is_some_and(|v| v == "0")
    {
        headers
            .get("x-ratelimit-reset")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<i64>().ok())
            .map(|reset| Duration::from_secs((reset - Utc::now().timestamp()).max(0) as u64 + 1))
    } else {
        None
    };
    after.into_iter().chain(reset).max()
}

struct Cache {
    snapshot: Option<Arc<Snapshot>>,
    etag: Option<HeaderValue>,
    next_fetch: Instant,
    failures: u32,
    last_error: Option<String>,
}

pub struct GitHubRepository {
    transport: Box<dyn Transport>,
    interval: Duration,
    cache: Mutex<Cache>,
}

impl GitHubRepository {
    pub fn new(url: &str, token: Option<String>, interval: Duration) -> Result<Self> {
        ensure!(
            (15..=3600).contains(&interval.as_secs()),
            "GitHub refresh must be between 15 and 3600 seconds."
        );
        let url = validate_url(url)?;
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github.raw+json"),
        );
        headers.insert(USER_AGENT, HeaderValue::from_static("rf-activity-bot/0.1"));
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static("2026-03-10"),
        );
        if let Some(token) = token.filter(|s| !s.trim().is_empty()) {
            let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| anyhow::anyhow!("Invalid GitHub token format."))?;
            authorization.set_sensitive(true);
            headers.insert(AUTHORIZATION, authorization);
        }
        let client = Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let url = attempt.url();
                if attempt.previous().len() >= 5 {
                    attempt.error("GitHub redirect limit")
                } else if url.scheme() == "https"
                    && url.host_str() == Some("api.github.com")
                    && url.port_or_known_default() == Some(443)
                    && url.username().is_empty()
                    && url.password().is_none()
                {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .build()
            .context("Cannot initialize GitHub sync client.")?;
        Ok(Self::with_transport(
            Box::new(GitHubHttp { client, url }),
            interval,
        ))
    }

    fn with_transport(transport: Box<dyn Transport>, interval: Duration) -> Self {
        Self {
            transport,
            interval,
            cache: Mutex::new(Cache {
                snapshot: None,
                etag: None,
                next_fetch: Instant::now(),
                failures: 0,
                last_error: None,
            }),
        }
    }

    fn accept(cache: &Cache, response: &FetchResponse) -> Result<Snapshot> {
        let now = Utc::now();
        let (mut snapshot, known) = match response.status {
            200 => {
                let fingerprint = format!("{:x}", Sha256::digest(&response.bytes));
                let snapshot = Snapshot::from_json(
                    &response.bytes,
                    response.modified.unwrap_or(now),
                    fingerprint,
                )
                .map_err(|_| anyhow::anyhow!("GitHub export failed validation"))?;
                (snapshot, response.modified.is_some())
            }
            304 => {
                let snapshot = cache
                    .snapshot
                    .as_ref()
                    .context("GitHub returned no data for an empty cache")?;
                let known = matches!(
                    snapshot.source,
                    SnapshotSource::GitHub {
                        modified_known: true,
                        ..
                    }
                );
                (snapshot.as_ref().clone(), known)
            }
            status => bail!("GitHub HTTP {status}"),
        };
        snapshot.source = SnapshotSource::GitHub {
            checked_at: now,
            modified_known: known,
            stale_reason: None,
        };
        Ok(snapshot)
    }
}

#[async_trait]
impl ActivityRepository for GitHubRepository {
    async fn snapshot(&self) -> Result<Arc<Snapshot>> {
        let mut cache = self.cache.lock().await;
        if Instant::now() < cache.next_fetch {
            return cache.snapshot.clone().context(
                cache
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "GitHub sync is waiting to retry".into()),
            );
        }
        let fetched = self.transport.fetch(cache.etag.clone()).await;
        let server_delay = fetched.as_ref().ok().and_then(|r| r.retry_after);
        let result = fetched.and_then(|response| {
            let snapshot = Self::accept(&cache, &response)?;
            Ok((snapshot, response.etag, response.status))
        });
        match result {
            Ok((snapshot, etag, status)) => {
                if status == 200 || etag.is_some() {
                    cache.etag = etag;
                }
                tracing::info!(status,members=snapshot.members.len(),revision=%snapshot.fingerprint.chars().take(8).collect::<String>(),"GitHub sync checked");
                let snapshot = Arc::new(snapshot);
                cache.snapshot = Some(snapshot.clone());
                cache.failures = 0;
                cache.last_error = None;
                cache.next_fetch = Instant::now() + self.interval;
                Ok(snapshot)
            }
            Err(error) => {
                cache.failures = cache.failures.saturating_add(1);
                let delay = Duration::from_secs(
                    (60u64.saturating_mul(1u64 << cache.failures.min(5).saturating_sub(1)))
                        .min(900),
                )
                .max(self.interval)
                .max(server_delay.unwrap_or_default());
                cache.next_fetch = Instant::now() + delay;
                let reason = error.to_string();
                tracing::warn!(%reason,delay_secs=delay.as_secs(),"GitHub sync failed; backing off");
                cache.last_error = Some(reason.clone());
                if let Some(snapshot) = cache.snapshot.as_mut() {
                    let snapshot = Arc::make_mut(snapshot);
                    if let SnapshotSource::GitHub { stale_reason, .. } = &mut snapshot.source {
                        *stale_reason = Some(reason);
                    }
                    Ok(cache.snapshot.as_ref().unwrap().clone())
                } else {
                    Err(error).context("GitHub sync has no validated data yet.")
                }
            }
        }
    }
    fn poll_interval(&self) -> Option<Duration> {
        Some(self.interval)
    }
}

pub async fn refresh_loop(repository: Arc<dyn ActivityRepository>) {
    let Some(interval) = repository.poll_interval() else {
        return;
    };
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        if let Err(error) = repository.snapshot().await {
            tracing::warn!(%error,"Activity sync unavailable");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Fake {
        responses: Mutex<VecDeque<FetchResponse>>,
        seen: Arc<Mutex<Vec<Option<HeaderValue>>>>,
    }
    #[async_trait]
    impl Transport for Fake {
        async fn fetch(&self, etag: Option<HeaderValue>) -> Result<FetchResponse> {
            self.seen.lock().await.push(etag);
            Ok(self
                .responses
                .lock()
                .await
                .pop_front()
                .expect("unexpected fetch"))
        }
    }
    fn response(status: u16, messages: u64) -> FetchResponse {
        FetchResponse {
            status,
            etag: Some(HeaderValue::from_static("\"revision\"")),
            modified: None,
            retry_after: None,
            bytes: serde_json::to_vec(&serde_json::json!({"1":{
                "displayName":"Alice", "messages":messages, "xp":0, "level":1,
                "vcHours":0, "womPoints":0, "messagesByMonth":{},
                "vcHoursByMonth":{}, "womPointsByFile":{}
            }}))
            .unwrap(),
        }
    }
    fn repository(
        responses: Vec<FetchResponse>,
    ) -> (GitHubRepository, Arc<Mutex<Vec<Option<HeaderValue>>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            responses: Mutex::new(responses.into()),
            seen: seen.clone(),
        };
        (
            GitHubRepository::with_transport(Box::new(fake), Duration::from_secs(60)),
            seen,
        )
    }
    async fn due(repo: &GitHubRepository) {
        repo.cache.lock().await.next_fetch = Instant::now();
    }

    #[tokio::test]
    async fn conditional_refresh_caches_and_accepts_changed_values() {
        let (repo, seen) = repository(vec![response(200, 10), response(304, 0), response(200, 42)]);
        let first = repo.snapshot().await.unwrap();
        assert_eq!(first.members["1"].messages, 10);
        assert!(!crate::render::source_status(&first).contains("Updated"));
        repo.snapshot().await.unwrap();
        assert_eq!(seen.lock().await.len(), 1);
        due(&repo).await;
        assert_eq!(
            repo.snapshot().await.unwrap().fingerprint,
            first.fingerprint
        );
        assert_eq!(
            seen.lock().await[1],
            Some(HeaderValue::from_static("\"revision\""))
        );
        due(&repo).await;
        let updated = repo.snapshot().await.unwrap();
        assert_eq!(updated.members["1"].messages, 42);
        assert_ne!(updated.fingerprint, first.fingerprint);
    }

    #[tokio::test]
    async fn invalid_update_preserves_cache_and_etag_then_recovers() {
        let mut invalid = response(200, 0);
        invalid.bytes = b"not json".to_vec();
        invalid.etag = Some(HeaderValue::from_static("\"invalid\""));
        let (repo, seen) = repository(vec![response(200, 10), invalid, response(304, 0)]);
        let first = repo.snapshot().await.unwrap();
        due(&repo).await;
        let stale = repo.snapshot().await.unwrap();
        assert!(stale.is_stale());
        assert!(!first.is_stale());
        assert_eq!(stale.members["1"].messages, 10);
        assert!(crate::render::source_status(&stale).starts_with("Cached GitHub data"));
        repo.snapshot().await.unwrap();
        assert_eq!(seen.lock().await.len(), 2);
        due(&repo).await;
        assert!(!repo.snapshot().await.unwrap().is_stale());
        assert_eq!(
            seen.lock().await[2],
            Some(HeaderValue::from_static("\"revision\""))
        );
    }

    #[tokio::test]
    async fn rate_limit_and_initial_failure_back_off() {
        let mut limited = response(429, 0);
        limited.retry_after = Some(Duration::from_secs(3600));
        let (repo, seen) = repository(vec![limited]);
        assert!(repo.snapshot().await.is_err());
        assert!(
            repo.cache
                .lock()
                .await
                .next_fetch
                .duration_since(Instant::now())
                > Duration::from_secs(3500)
        );
        assert!(repo.snapshot().await.is_err());
        assert_eq!(seen.lock().await.len(), 1);
        let (repo, _) = repository(vec![response(304, 0)]);
        assert!(repo.snapshot().await.is_err());
    }

    #[test]
    fn restricts_destination_and_keeps_token_out_of_errors() {
        for url in [
            "http://api.github.com/repos/a/b/contents/x",
            "https://example.com/repos/a/b/contents/x",
            "https://token@api.github.com/repos/a/b/contents/x",
            "https://api.github.com/repos/a/b/contents/x?token=secret",
            "https://api.github.com:444/repos/a/b/contents/x",
        ] {
            assert!(validate_url(url).is_err());
        }
        let url = "https://api.github.com/repos/a/b/contents/x?ref=main";
        assert!(validate_url(url).is_ok());
        let error =
            GitHubRepository::new(url, Some("private\nsecret".into()), Duration::from_secs(60))
                .err()
                .unwrap();
        assert!(!format!("{error:?}").contains("private"));
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(retry_delay(&headers), Some(Duration::from_secs(120)));
    }
}
