//! Dynamic NVIDIA model discovery with an in-memory cache.
//!
//! Fetches the upstream `GET /models` list (OpenAI-compatible shape), caches the
//! result with a TTL, and serializes concurrent refreshes so many clients
//! cannot trigger duplicate upstream requests (single-flight). On a failed
//! refresh the last good catalogue is retained and served with a `stale` flag.
//!
//! Design notes:
//! - The fetch uses a dedicated reqwest client with `redirect(Policy::None)` so
//!   the provider credential is never forwarded across a redirect. This is the
//!   one place a separate client is justified; it is created once per catalog.
//! - The credential is injected per request and never stored in the catalog.
//! - No background task: refresh is lazy (on access) and TTL-driven, keeping
//!   the footprint bounded and avoiding an unbounded spawned task.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use tokio::sync::Mutex;

use crate::config::Config;

/// A single discovered upstream model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredModel {
    /// The upstream model id (e.g. `qwen/qwen4-35b-a3b`).
    pub id: String,
    /// The `owned_by` field when provided (informational).
    pub owned_by: Option<String>,
}

/// The state of a catalogue snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogStatus {
    /// Never fetched yet.
    Empty,
    /// Fresh data within the TTL.
    Fresh,
    /// Data older than the TTL but still served after a failed refresh.
    Stale,
}

/// An immutable snapshot of the discovered models.
#[derive(Debug, Clone, Default)]
pub struct CatalogSnapshot {
    /// Discovered models keyed by id (deduplicated, deterministic order).
    pub models: BTreeMap<String, DiscoveredModel>,
    /// When the snapshot was successfully fetched (unix seconds), if ever.
    pub fetched_at: Option<u64>,
    /// Whether the last refresh attempt failed (data may be stale).
    pub last_refresh_failed: bool,
}

impl CatalogSnapshot {
    /// Number of discovered models.
    pub fn len(&self) -> usize {
        self.models.len()
    }

    /// Whether the snapshot is empty.
    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    /// Whether a model id is present.
    pub fn contains(&self, id: &str) -> bool {
        self.models.contains_key(id)
    }
}

/// The cached model catalogue. Cheap to clone (shares the inner state via `Arc`).
#[derive(Clone)]
pub struct ModelCatalog {
    inner: Arc<CatalogInner>,
}

struct CatalogInner {
    /// Serializes refreshes so concurrent callers share one upstream fetch.
    refresh_lock: Mutex<()>,
    /// The cached snapshot, protected by the same lock for read consistency.
    snapshot: Mutex<CatalogSnapshot>,
    /// The dedicated, redirect-safe HTTP client, built once at construction.
    http: reqwest::Client,
    /// Base URL for the models endpoint.
    models_url: String,
    /// The provider API key (injected per request; never exposed).
    api_key: Option<String>,
    /// Cache TTL.
    ttl: Duration,
    /// Per-fetch timeout.
    timeout: Duration,
}

/// Minimal OpenAI-compatible model-list response.
#[derive(Debug, Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    data: Vec<ModelsEntry>,
}

#[derive(Debug, Deserialize)]
struct ModelsEntry {
    id: String,
    #[serde(default)]
    owned_by: Option<String>,
}

impl ModelCatalog {
    /// Build a catalog from configuration. Does not perform any network I/O.
    pub fn from_config(config: &Config) -> Self {
        Self {
            inner: Arc::new(CatalogInner {
                refresh_lock: Mutex::new(()),
                snapshot: Mutex::new(CatalogSnapshot::default()),
                http: discovery_http_client(),
                models_url: crate::providers::nvidia::client::build_models_url(config),
                api_key: config.nvidia_api_key().map(|s| s.to_string()),
                ttl: Duration::from_secs(config.models.discovery_ttl_secs.max(1)),
                timeout: Duration::from_millis(config.models.discovery_timeout_ms.max(1)),
            }),
        }
    }

    /// Build a catalog directly (for tests), with an explicit URL and key.
    #[cfg(test)]
    pub fn for_test(
        models_url: &str,
        api_key: Option<String>,
        ttl: Duration,
        timeout: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(CatalogInner {
                refresh_lock: Mutex::new(()),
                snapshot: Mutex::new(CatalogSnapshot::default()),
                http: discovery_http_client(),
                models_url: models_url.to_string(),
                api_key,
                ttl,
                timeout,
            }),
        }
    }

    /// Return a snapshot, refreshing if the cache is empty or stale.
    ///
    /// Concurrent callers share a single upstream refresh. On failure the last
    /// good snapshot is returned (marked stale) rather than erroring.
    pub async fn get(&self) -> CatalogSnapshot {
        let now = now_secs();
        {
            let snap = self.inner.snapshot.lock().await;
            if let Some(fetched_at) = snap.fetched_at {
                let age = now.saturating_sub(fetched_at);
                if age < self.inner.ttl.as_secs() {
                    return snap.clone();
                }
            } else if !snap.models.is_empty() {
                // Has data but no timestamp (shouldn't happen); treat as fresh.
                return snap.clone();
            }
        }
        self.refresh().await
    }

    /// Force an immediate refresh from upstream and return the resulting
    /// snapshot. On failure, returns the retained snapshot (stale) and records
    /// the failure. Never clears good data on error.
    pub async fn refresh(&self) -> CatalogSnapshot {
        // Single-flight: only one refresh runs at a time.
        let _guard = self.inner.refresh_lock.lock().await;

        // Double-check: another caller may have refreshed while we waited.
        {
            let snap = self.inner.snapshot.lock().await;
            if let Some(fetched_at) = snap.fetched_at {
                let age = now_secs().saturating_sub(fetched_at);
                if age < self.inner.ttl.as_secs() && !snap.models.is_empty() {
                    return snap.clone();
                }
            }
        }

        match self.fetch_upstream().await {
            Ok(models) => {
                let new_snap = CatalogSnapshot {
                    models,
                    fetched_at: Some(now_secs()),
                    last_refresh_failed: false,
                };
                let mut guard = self.inner.snapshot.lock().await;
                *guard = new_snap.clone();
                new_snap
            }
            Err(_e) => {
                // Keep the last good data; mark the snapshot as failed/stale.
                let mut guard = self.inner.snapshot.lock().await;
                guard.last_refresh_failed = true;
                guard.clone()
            }
        }
    }

    /// Perform the actual upstream fetch. Returns the parsed models or an error.
    async fn fetch_upstream(&self) -> Result<BTreeMap<String, DiscoveredModel>, String> {
        let Some(api_key) = self.inner.api_key.as_deref() else {
            return Err("provider not configured".to_string());
        };

        let request = self
            .inner
            .http
            .get(&self.inner.models_url)
            .bearer_auth(api_key)
            .header(reqwest::header::ACCEPT, "application/json");

        let response = tokio::time::timeout(self.inner.timeout, request.send())
            .await
            .map_err(|_| "model list request timed out".to_string())?
            .map_err(|e| format!("model list request failed: {e}"))?;

        if !response.status().is_success() {
            return Err(format!(
                "model list returned HTTP {}",
                response.status().as_u16()
            ));
        }

        let parsed: ModelsResponse = response
            .json()
            .await
            .map_err(|e| format!("malformed model list response: {e}"))?;

        let mut models = BTreeMap::new();
        for entry in parsed.data {
            // Deduplicate by id; first occurrence wins. Ignore empty ids.
            let id = entry.id.trim();
            if id.is_empty() {
                continue;
            }
            models.entry(id.to_string()).or_insert(DiscoveredModel {
                id: id.to_string(),
                owned_by: entry.owned_by.filter(|s| !s.trim().is_empty()),
            });
        }
        Ok(models)
    }

    /// The current snapshot without triggering a refresh (for status reporting).
    pub async fn peek(&self) -> CatalogSnapshot {
        self.inner.snapshot.lock().await.clone()
    }

    /// Whether a model id is known: either a configured alias/default or a
    /// discovered upstream model. Used by strict mode so a valid discovered
    /// NVIDIA model id is accepted without a separate alias, while unknown ids
    /// are still rejected.
    ///
    /// `configured` is the set of ids the configuration already accepts (aliases
    /// and the default model). Discovery is only consulted when `discovery_enabled`.
    pub async fn is_known_model(&self, config: &Config, model: &str) -> bool {
        let model = model.trim();
        // Configured aliases and default are always valid.
        if config.models.aliases.contains_key(model) {
            return true;
        }
        if config.models.default_model.as_deref() == Some(model) {
            return true;
        }
        if !config.models.discovery_enabled {
            return false;
        }
        let snap = self.get().await;
        snap.contains(model)
    }

    /// Classify the current snapshot against the TTL (no network I/O).
    pub async fn status(&self) -> CatalogStatus {
        let snap = self.inner.snapshot.lock().await;
        match snap.fetched_at {
            None => CatalogStatus::Empty,
            Some(fetched_at) => {
                let age = now_secs().saturating_sub(fetched_at);
                if age < self.inner.ttl.as_secs() {
                    CatalogStatus::Fresh
                } else {
                    CatalogStatus::Stale
                }
            }
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Build the dedicated discovery HTTP client.
///
/// Redirects are disabled so the provider credential is never forwarded across
/// a redirect; this is the one place a client separate from the shared pool is
/// justified. A builder failure falls back to a default client (requests then
/// fail and are handled by the stale-retention path).
fn discovery_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .use_rustls_tls()
        .build()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_dedupes_and_orders() {
        let mut models = BTreeMap::new();
        models.insert(
            "b/model".to_string(),
            DiscoveredModel {
                id: "b/model".into(),
                owned_by: None,
            },
        );
        models.insert(
            "a/model".to_string(),
            DiscoveredModel {
                id: "a/model".into(),
                owned_by: Some("a".into()),
            },
        );
        let snap = CatalogSnapshot {
            models,
            fetched_at: Some(1),
            last_refresh_failed: false,
        };
        assert_eq!(snap.len(), 2);
        assert!(snap.contains("a/model"));
        assert!(!snap.contains("missing"));
        // BTreeMap is sorted by key.
        let keys: Vec<_> = snap.models.keys().collect();
        assert_eq!(keys, vec!["a/model", "b/model"]);
    }

    #[tokio::test]
    async fn fetch_without_key_errors_and_retains_empty() {
        let cat = ModelCatalog::for_test(
            "http://127.0.0.1:1/models",
            None,
            Duration::from_secs(60),
            Duration::from_millis(100),
        );
        let snap = cat.refresh().await;
        assert!(snap.is_empty());
        assert!(snap.last_refresh_failed);
        assert_eq!(cat.status().await, CatalogStatus::Empty);
    }

    #[tokio::test]
    async fn fetch_failure_retains_stale_data() {
        // Seed a snapshot, then point at an unreachable URL and refresh.
        let cat = ModelCatalog::for_test(
            "http://127.0.0.1:1/models",
            Some("key".into()),
            Duration::from_secs(60),
            Duration::from_millis(100),
        );
        // Manually seed via peek+refresh failure path: first a good snapshot.
        {
            let mut guard = cat.inner.snapshot.lock().await;
            let mut models = BTreeMap::new();
            models.insert(
                "good/model".to_string(),
                DiscoveredModel {
                    id: "good/model".into(),
                    owned_by: None,
                },
            );
            *guard = CatalogSnapshot {
                models,
                fetched_at: Some(0),
                last_refresh_failed: false,
            };
        }
        let snap = cat.refresh().await;
        // The good data is retained (fetched_at preserved from seed) and marked failed.
        assert!(snap.contains("good/model"));
        assert!(snap.last_refresh_failed);
    }

    /// Spawn a tiny mock NVIDIA models server. Returns the base URL and a
    /// counter of how many times /models was hit.
    async fn spawn_models_server(
        body: &'static str,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use axum::routing::get;
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let app = axum::Router::new().route(
            "/v1/models",
            get(move || {
                let hits = hits_clone.clone();
                let body = body;
                async move {
                    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    axum::Json(serde_json::from_str::<serde_json::Value>(body).unwrap())
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}/v1/models"), hits)
    }

    #[tokio::test]
    async fn parses_models_list_and_dedupes() {
        let (url, _hits) = spawn_models_server(
            r#"{"object":"list","data":[
                {"id":"qwen/qwen4","object":"model","owned_by":"qwen"},
                {"id":"qwen/qwen4","object":"model","owned_by":"qwen"},
                {"id":"deepseek/r1","object":"model"}
            ]}"#,
        )
        .await;
        let cat = ModelCatalog::for_test(
            &url,
            Some("key".into()),
            Duration::from_secs(60),
            Duration::from_millis(500),
        );
        let snap = cat.refresh().await;
        assert!(!snap.last_refresh_failed);
        assert_eq!(snap.len(), 2); // duplicate removed
        assert!(snap.contains("qwen/qwen4"));
        assert!(snap.contains("deepseek/r1"));
        assert_eq!(
            snap.models.get("qwen/qwen4").unwrap().owned_by.as_deref(),
            Some("qwen")
        );
    }

    #[tokio::test]
    async fn handles_missing_optional_fields() {
        let (url, _hits) = spawn_models_server(r#"{"data":[{"id":"only-id"}]}"#).await;
        let cat = ModelCatalog::for_test(
            &url,
            Some("key".into()),
            Duration::from_secs(60),
            Duration::from_millis(500),
        );
        let snap = cat.refresh().await;
        assert!(snap.contains("only-id"));
        assert!(snap.models.get("only-id").unwrap().owned_by.is_none());
    }

    #[tokio::test]
    async fn cache_ttl_serves_stale_without_refetch() {
        let (url, hits) = spawn_models_server(r#"{"data":[{"id":"m1"}]}"#).await;
        // A long TTL so both get() calls are unambiguously within the cache window
        // (avoids racing second-granularity clock boundaries).
        let cat = ModelCatalog::for_test(
            &url,
            Some("key".into()),
            Duration::from_secs(3600),
            Duration::from_millis(500),
        );
        let s1 = cat.get().await;
        assert!(s1.contains("m1"));
        let hits_after_first = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(hits_after_first, 1, "first get must fetch once");
        // Second get() within the TTL must be served from cache.
        let s2 = cat.get().await;
        assert!(s2.contains("m1"));
        let hits_after_second = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            hits_after_first, hits_after_second,
            "cached get must not refetch"
        );
    }

    #[tokio::test]
    async fn concurrent_refreshes_collapse_to_one_fetch() {
        let (url, hits) = spawn_models_server(r#"{"data":[{"id":"m1"}]}"#).await;
        let cat = ModelCatalog::for_test(
            &url,
            Some("key".into()),
            Duration::from_secs(60),
            Duration::from_millis(500),
        );
        // Fire many concurrent refreshes; single-flight should collapse them.
        let mut handles = Vec::new();
        for _ in 0..10 {
            let cat = cat.clone();
            handles.push(tokio::spawn(async move { cat.get().await }));
        }
        for h in handles {
            let snap = h.await.unwrap();
            assert!(snap.contains("m1"));
        }
        // The exact count depends on scheduling, but it must be far fewer than 10.
        let total = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            total <= 3,
            "expected single-flight collapse, got {total} fetches"
        );
    }

    #[tokio::test]
    async fn is_known_model_checks_aliases_and_catalog() {
        let (url, _hits) = spawn_models_server(r#"{"data":[{"id":"discovered/model"}]}"#).await;
        let mut cfg = Config::default();
        cfg.models.discovery_enabled = true;
        cfg.models.discovery_ttl_secs = 60;
        cfg.models.discovery_timeout_ms = 500;
        cfg.models.aliases.insert("myalias".into(), "target".into());
        cfg.models.default_model = Some("thedefault".into());

        let cat = ModelCatalog::for_test(
            &url,
            Some("key".into()),
            Duration::from_secs(60),
            Duration::from_millis(500),
        );
        // Configured alias/default are known without a fetch.
        assert!(cat.is_known_model(&cfg, "myalias").await);
        assert!(cat.is_known_model(&cfg, "thedefault").await);
        // Discovered model is known after a fetch.
        assert!(cat.is_known_model(&cfg, "discovered/model").await);
        // Unknown model is rejected.
        assert!(!cat.is_known_model(&cfg, "nope/nope").await);
    }
}
