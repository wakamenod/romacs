//! Pure, libcef-free ad-blocking core backed by `adblock-rust`.
//!
//! Holds the compiled filter engine in an [`arc_swap::ArcSwap`] so CEF's IO
//! thread checks every network request lock-free, while a coalesced background
//! worker refreshes lists, builds engines, and persists the on-disk cache.

pub mod cache;
pub mod cosmetic;
pub mod fetch;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use adblock::Engine;
use adblock::lists::{FilterSet, ParseOptions, parse_filters};
use adblock::request::Request;
use adblock::resources::{InMemoryResourceStorage, PermissionMask, Resource};
use serde::{Deserialize, Serialize};

/// Compile-time proof that [`Engine`] can be shared across CEF UI/IO/worker threads.
const _: fn() = || {
    fn assert_shared<T: Send + Sync>() {}
    assert_shared::<Engine>();
};

/// Default background refresh cadence (24 hours).
pub const DEFAULT_REFRESH_SECONDS: u64 = 86_400;

/// Upstream uBlock Origin list prefixes granted trusted scriptlet permissions.
const TRUSTED_PREFIXES: [&str; 2] = [
    "https://ublockorigin.github.io/uAssetsCDN/",
    "https://raw.githubusercontent.com/uBlockOrigin/uAssets/",
];

/// A filter list entry accepted by configuration: plain URL string or object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ListEntry {
    Url(String),
    Spec {
        url: String,
        #[serde(default)]
        trusted: Option<bool>,
    },
}

impl ListEntry {
    /// Convert into a normalized [`ListSpec`].
    #[must_use]
    pub fn into_spec(self) -> ListSpec {
        match self {
            Self::Url(url) => ListSpec { url, trusted: None },
            Self::Spec { url, trusted } => ListSpec { url, trusted },
        }
    }
}

/// Configured filter list URL and optional explicit trust override.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSpec {
    pub url: String,
    #[serde(default)]
    pub trusted: Option<bool>,
}

/// Persisted metadata for one filter list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListMeta {
    pub url: String,
    pub filename: String,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_modified: Option<String>,
    #[serde(default)]
    pub body_sha256: Option<String>,
    #[serde(default)]
    pub network_rules: usize,
    #[serde(default)]
    pub cosmetic_rules: usize,
    #[serde(default)]
    pub trusted: bool,
}

/// Persisted metadata describing the active engine snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineMeta {
    #[serde(default)]
    pub lists: Vec<ListMeta>,
    #[serde(default)]
    pub network_rules: usize,
    #[serde(default)]
    pub cosmetic_rules: usize,
    #[serde(default)]
    pub resources: usize,
    #[serde(default)]
    pub last_updated: u64,
    #[serde(default)]
    pub engine_sha256: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub ready: bool,
}

/// Snapshot published through `ArcSwap` for lock-free UI/IO reads.
pub struct BlockerState {
    pub engine: Arc<Engine>,
    pub enabled: bool,
    pub disabled_sites: HashSet<String>,
    pub generation: u64,
    pub meta: EngineMeta,
}

impl Default for BlockerState {
    fn default() -> Self {
        Self {
            engine: Arc::new(Engine::default()),
            enabled: true,
            disabled_sites: HashSet::new(),
            generation: 0,
            meta: EngineMeta::default(),
        }
    }
}

impl BlockerState {
    /// Clone the state header with a new generation, sharing the compiled engine.
    #[must_use]
    pub fn with_policy(&self, enabled: bool, disabled_sites: HashSet<String>) -> Self {
        Self {
            engine: Arc::clone(&self.engine),
            enabled,
            disabled_sites,
            generation: self.generation.saturating_add(1),
            meta: self.meta.clone(),
        }
    }

    /// Whether blocking is disabled for `host` (or globally).
    #[must_use]
    pub fn is_site_disabled(&self, host: &str) -> bool {
        !self.enabled || site_disabled(host, &self.disabled_sites)
    }

    /// Lock-free network request decision for a subresource on `page_host`.
    #[must_use]
    pub fn check_network(
        &self,
        url: &str,
        source_url: &str,
        request_type: &str,
        method: &str,
        page_host: &str,
    ) -> bool {
        if !self.enabled || site_disabled(page_host, &self.disabled_sites) {
            return false;
        }
        Request::new(url, source_url, request_type, method)
            .is_ok_and(|req| self.engine.check_network_request(&req).should_block())
    }
}

/// Active configuration owned by the background worker.
#[derive(Clone, Debug)]
pub struct BlockerConfig {
    pub enabled: bool,
    pub lists: Vec<ListSpec>,
    pub disabled_sites: HashSet<String>,
    pub cache_dir: PathBuf,
    pub resources_path: Option<PathBuf>,
    pub refresh_seconds: u64,
}

impl Default for BlockerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            lists: Vec::new(),
            disabled_sites: HashSet::new(),
            cache_dir: cache::default_cache_dir(),
            resources_path: None,
            refresh_seconds: DEFAULT_REFRESH_SECONDS,
        }
    }
}

/// Partial configuration update accepted by `Romacs.adblock.configure`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigureParams {
    pub enabled: Option<bool>,
    pub lists: Option<Vec<ListEntry>>,
    pub disabled_sites: Option<Vec<String>>,
    pub cache_dir: Option<PathBuf>,
    pub resources_path: Option<PathBuf>,
    pub refresh_seconds: Option<u64>,
    pub rules_text: Option<String>,
    pub trusted_rules_text: Option<String>,
}

/// True when `url` is a trusted upstream uBlock Origin asset URL.
#[must_use]
pub fn is_trusted_url(url: &str) -> bool {
    TRUSTED_PREFIXES.iter().any(|prefix| url.starts_with(prefix))
}

/// Parse options for a filter list: trusted lists get permission bit `1`.
#[must_use]
pub fn parse_options(trusted: bool) -> ParseOptions {
    ParseOptions {
        permissions: if trusted { PermissionMask::from_bits(1) } else { PermissionMask::default() },
        ..ParseOptions::default()
    }
}

/// Normalize a hostname to lowercase without surrounding whitespace or dots.
#[must_use]
pub fn normalize_host(host: &str) -> String {
    host.trim().trim_matches('.').to_ascii_lowercase()
}

/// Normalize a list of disabled site patterns into a lookup set.
#[must_use]
pub fn normalize_sites(sites: &[String]) -> HashSet<String> {
    sites.iter().map(|s| normalize_host(s)).filter(|s| !s.is_empty()).collect()
}

/// Extract the normalized hostname of an `http://` or `https://` URL.
#[must_use]
pub fn host_of_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, right)| right);
    if host_port.is_empty() {
        return None;
    }
    let raw_host = if let Some(after_open) = host_port.strip_prefix('[') {
        after_open.split(']').next()?
    } else {
        host_port.split(':').next()?
    };
    let host = normalize_host(raw_host);
    (!host.is_empty()).then_some(host)
}

/// True when `host` matches any entry in `disabled_sites` exactly or as a subdomain.
#[must_use]
pub fn site_disabled<S: std::hash::BuildHasher>(
    host: &str,
    disabled_sites: &HashSet<String, S>,
) -> bool {
    if disabled_sites.is_empty() {
        return false;
    }
    let normalized = normalize_host(host);
    if normalized.is_empty() {
        return false;
    }
    let mut current: &str = &normalized;
    loop {
        if disabled_sites.contains(current) {
            return true;
        }
        let Some((_, parent)) = current.split_once('.') else {
            return false;
        };
        current = parent;
    }
}

/// Count network and cosmetic rules in `text` using `trusted` permissions.
#[must_use]
pub fn count_list_rules(text: &str, trusted: bool) -> (usize, usize) {
    let (network, cosmetic) = parse_filters(text.lines(), false, parse_options(trusted));
    (network.len(), cosmetic.len())
}

/// Attach a JSON scriptlet resource catalogue to `engine`.
///
/// # Errors
/// Returns an error if `json` is invalid or any resource fails registration.
pub fn attach_resources_str(engine: &mut Engine, json: &str) -> Result<usize, String> {
    let resources: Vec<Resource> =
        serde_json::from_str(json).map_err(|err| format!("parse resources: {err}"))?;
    let count = resources.len();
    let mut storage = InMemoryResourceStorage::default();
    for resource in resources {
        let name = resource.name.clone();
        storage.add_resource(resource).map_err(|err| format!("resource {name}: {err:?}"))?;
    }
    engine.use_resource_storage(storage);
    Ok(count)
}

/// Compile `(list_text, trusted)` entries into an [`Engine`] and optionally attach resources.
///
/// # Errors
/// Returns an error if `resources_json` cannot be parsed or loaded.
pub fn build_engine(
    lists: &[(&str, bool)],
    resources_json: Option<&str>,
) -> Result<(Engine, usize, usize, usize), String> {
    let mut set = FilterSet::default();
    let mut network_rules = 0usize;
    let mut cosmetic_rules = 0usize;
    for &(text, trusted) in lists {
        let opts = parse_options(trusted);
        let (net, cos) = count_list_rules(text, trusted);
        network_rules += net;
        cosmetic_rules += cos;
        set.add_filter_list(text.to_owned(), opts);
    }
    let mut engine = Engine::new_with_filter_set(set);
    let resources = match resources_json {
        Some(json) => attach_resources_str(&mut engine, json)?,
        None => 0,
    };
    Ok((engine, network_rules, cosmetic_rules, resources))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_extraction_handles_ports_auth_and_non_web() {
        assert_eq!(host_of_url("https://WWW.YouTube.com:443/watch?v=1").as_deref(), Some("www.youtube.com"));
        assert_eq!(host_of_url("http://user:pass@127.0.0.1:8080/a").as_deref(), Some("127.0.0.1"));
        assert_eq!(host_of_url("https://example.com./path").as_deref(), Some("example.com"));
        assert_eq!(host_of_url("http://[::1]:9000/").as_deref(), Some("::1"));
        assert_eq!(host_of_url("about:blank"), None);
        assert_eq!(host_of_url("file:///tmp/x.html"), None);
        assert_eq!(host_of_url("data:text/html,hi"), None);
    }

    #[test]
    fn disabled_site_matches_exact_and_subdomains_only() {
        let sites = normalize_sites(&["YouTube.com".into(), "sub.example.com".into()]);
        assert!(site_disabled("youtube.com", &sites));
        assert!(site_disabled("www.youtube.com", &sites));
        assert!(site_disabled("m.youtube.com", &sites));
        assert!(!site_disabled("notyoutube.com", &sites));
        assert!(site_disabled("sub.example.com", &sites));
        assert!(site_disabled("deep.sub.example.com", &sites));
        assert!(!site_disabled("other.example.com", &sites));
        assert!(!site_disabled("example.com", &sites));
    }

    #[test]
    fn network_blocking_and_site_override() {
        let (engine, net, _, _) =
            build_engine(&[("||ads.example.com^$script\n", false)], None).expect("engine");
        assert_eq!(net, 1);
        let state = BlockerState {
            engine: Arc::new(engine),
            enabled: true,
            disabled_sites: normalize_sites(&["allowed.example".into()]),
            generation: 1,
            meta: EngineMeta::default(),
        };
        assert!(state.check_network("https://ads.example.com/ad.js", "https://news.example/", "script", "GET", "news.example"));
        assert!(!state.check_network("https://cdn.example.com/app.js", "https://news.example/", "script", "GET", "news.example"));
        assert!(!state.check_network("https://ads.example.com/ad.js", "https://www.allowed.example/", "script", "GET", "www.allowed.example"));
    }

    #[test]
    fn trusted_vs_untrusted_scriptlet_permissions() {
        let resources = serde_json::json!([{
            "name": "trusted-probe.js",
            "aliases": [],
            "kind": {"mime": "application/javascript"},
            "content": "ZnVuY3Rpb24gdHJ1c3RlZFByb2JlKCkgeyBzZWxmLl9fdHJ1c3RlZCA9IHRydWU7IH0=",
            "dependencies": [],
            "permission": 1
        }])
        .to_string();
        let rule = "example.com##+js(trusted-probe)";
        let (untrusted, _, _, _) = build_engine(&[(rule, false)], Some(&resources)).expect("untrusted");
        let (trusted, _, _, _) = build_engine(&[(rule, true)], Some(&resources)).expect("trusted");
        assert!(untrusted.url_cosmetic_resources("https://example.com/").injected_script.is_empty());
        assert!(trusted.url_cosmetic_resources("https://example.com/").injected_script.contains("trustedProbe"));
    }

    #[test]
    fn trusted_url_detection() {
        assert!(is_trusted_url("https://ublockorigin.github.io/uAssetsCDN/filters/quick-fixes.min.txt"));
        assert!(is_trusted_url("https://raw.githubusercontent.com/uBlockOrigin/uAssets/master/filters/filters.txt"));
        assert!(!is_trusted_url("https://easylist.to/easylist/easylist.txt"));
    }
}
