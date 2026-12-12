use crate::auth::{
    client_id, client_secret, Session, SessionStore, LAUNCHER_USER_AGENT, OAUTH_HOST, USER_AGENT,
};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::models::{Game, GameAsset};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use tokio::sync::Mutex;

const LAUNCHER_HOST: &str = "launcher-public-service-prod06.ol.epicgames.com";
const ENTITLEMENTS_HOST: &str = "entitlement-public-service-prod08.ol.epicgames.com";
const CATALOG_HOST: &str = "catalog-public-service-prod06.ol.epicgames.com";
const DATASTORAGE_HOST: &str = "datastorage-public-service-liveegs.live.use1a.on.epicgames.com";
const LIBRARY_HOST: &str = "library-service.live.use1a.on.epicgames.com";
const STORE_GQL_HOST: &str = "launcher.store.epicgames.com";

const MAX_JSON_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CloudFile {
    #[serde(default, rename = "lastModified")]
    pub last_modified: String,
    #[serde(default, rename = "readLink")]
    pub read_link: String,
    #[serde(default, rename = "writeLink")]
    pub write_link: String,
    #[serde(default)]
    pub hash: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CloudListing {
    #[serde(default)]
    pub files: BTreeMap<String, CloudFile>,
}

#[derive(Debug, Clone, Default)]
pub struct ManifestInfo {
    pub manifest_urls: Vec<String>,
    pub base_urls: Vec<String>,
    pub hash: String,
    pub preloaded: bool,
    pub secrets: HashMap<String, String>,
    pub sidecar: Option<Value>,
}

/// In-process client for Epic's public web services. One instance is enough
/// for a whole Quark session; the HTTP pool is shared.
pub struct EpicApi {
    http: reqwest::Client,
    config: Config,
    store: SessionStore,
    session: Mutex<Option<Session>>,
    /// Serialises refreshes: Epic rotates the refresh token, so two
    /// concurrent refreshes would invalidate each other.
    refresh_lock: Mutex<()>,
}

impl EpicApi {
    pub async fn new(config: Config) -> Result<Self> {
        let store = SessionStore::for_paths(&config.paths);
        let session = std::fs::read(store.path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Session>(&bytes).ok())
            .filter(|session| session.validate().is_ok());
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(std::time::Duration::from_secs(15))
            .pool_max_idle_per_host(16)
            .build()?;
        Ok(Self {
            http,
            config,
            store,
            session: Mutex::new(session),
            refresh_lock: Mutex::new(()),
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn store(&self) -> &SessionStore {
        &self.store
    }

    /// The login page Epic shows when `epicdl auth login` runs. The page
    /// prints a JSON response; copy the `authorizationCode` value.
    pub fn login_url() -> String {
        let redirect = format!(
            "https://www.epicgames.com/id/api/redirect?clientId={}&responseType=code",
            client_id()
        );
        let encoded: String = url::form_urlencoded::byte_serialize(redirect.as_bytes()).collect();
        format!("https://www.epicgames.com/id/login?redirectUrl={encoded}")
    }

    pub async fn current_session(&self) -> Option<Session> {
        self.session.lock().await.clone()
    }

    pub async fn has_session(&self) -> bool {
        self.session.lock().await.is_some()
    }

    pub async fn restore_session(&self) -> Result<Session> {
        let session = self.store.load()?;
        *self.session.lock().await = Some(session.clone());
        Ok(session)
    }

    pub async fn import_legendary_session(&self) -> Result<Session> {
        let session = self.store.import_legendary()?;
        *self.session.lock().await = Some(session.clone());
        Ok(session)
    }

    pub async fn set_session(&self, session: Session) -> Result<()> {
        session.validate()?;
        self.store.save(&session)?;
        *self.session.lock().await = Some(session);
        Ok(())
    }

    pub async fn logout(&self) -> Result<()> {
        self.store.clear()?;
        *self.session.lock().await = None;
        Ok(())
    }

    /// Exchanges the authorization code from the Epic login page.
    pub async fn login_with_code(&self, code: &str) -> Result<Session> {
        let code = code.trim();
        if code.is_empty() || code.len() > 4096 || code.chars().any(char::is_whitespace) {
            return Err(Error::InvalidData(
                "the Epic authorization code is invalid".to_string(),
            ));
        }
        let value = self
            .token_request(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("token_type", "eg1"),
            ])
            .await?;
        let session = Session::from_token_response(&value, crate::util::now_ts())?;
        self.set_session(session.clone()).await?;
        Ok(session)
    }

    /// Exchange code login is used by some launchers and by tests.
    pub async fn login_with_exchange_code(&self, code: &str) -> Result<Session> {
        let code = code.trim();
        if code.is_empty() {
            return Err(Error::InvalidData("the exchange code is empty".to_string()));
        }
        let value = self
            .token_request(&[
                ("grant_type", "exchange_code"),
                ("exchange_code", code),
                ("token_type", "eg1"),
            ])
            .await?;
        let session = Session::from_token_response(&value, crate::util::now_ts())?;
        self.set_session(session.clone()).await?;
        Ok(session)
    }

    async fn token_request(&self, form: &[(&str, &str)]) -> Result<Value> {
        let response = self
            .http
            .post(format!("https://{OAUTH_HOST}/account/api/oauth/token"))
            .basic_auth(client_id(), Some(client_secret()))
            .timeout(std::time::Duration::from_secs(45))
            .form(form)
            .send()
            .await?;
        self.json_response(response).await
    }

    async fn refresh(&self) -> Result<Session> {
        let refresh_token = {
            let guard = self.session.lock().await;
            guard
                .as_ref()
                .map(|session| session.refresh_token.clone())
                .filter(|token| !token.is_empty())
                .ok_or_else(|| {
                    Error::NotSignedIn(
                        "the Epic session expired; run `epicdl auth login` again".to_string(),
                    )
                })?
        };
        let value = self
            .token_request(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh_token),
                ("token_type", "eg1"),
            ])
            .await?;
        // A refresh response normally repeats the identity, but it is not
        // guaranteed. Fill it before validation, which requires an account id.
        let mut value = value;
        if value
            .get("account_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .is_empty()
        {
            if let Some(previous) = self.session.lock().await.as_ref() {
                if let Some(object) = value.as_object_mut() {
                    object.insert(
                        "account_id".to_string(),
                        Value::String(previous.account_id.clone()),
                    );
                    object.insert(
                        "displayName".to_string(),
                        Value::String(previous.display_name.clone()),
                    );
                }
            }
        }
        let session = Session::from_token_response(&value, crate::util::now_ts())?;
        self.set_session(session.clone()).await?;
        Ok(session)
    }

    /// Returns a usable access token, refreshing it when needed.
    pub async fn access_token(&self) -> Result<String> {
        let now = crate::util::now_ts();
        {
            let guard = self.session.lock().await;
            let session = guard
                .as_ref()
                .ok_or_else(|| Error::NotSignedIn("run `epicdl auth login` first".to_string()))?;
            if session.access_valid(now) {
                return Ok(session.access_token.clone());
            }
            if !session.refresh_valid(now) {
                return Err(Error::NotSignedIn(
                    "the Epic session expired; run `epicdl auth login` again".to_string(),
                ));
            }
        }
        let _guard = self.refresh_lock.lock().await;
        // Another request may have refreshed while this one waited.
        {
            let guard = self.session.lock().await;
            if let Some(session) = guard.as_ref() {
                if session.access_valid(crate::util::now_ts()) {
                    return Ok(session.access_token.clone());
                }
            }
        }
        Ok(self.refresh().await?.access_token)
    }

    async fn json_response(&self, response: reqwest::Response) -> Result<Value> {
        let status = response.status();
        let bytes = response.bytes().await?;
        if bytes.len() > MAX_JSON_BYTES {
            return Err(Error::InvalidData(
                "Epic returned too much data".to_string(),
            ));
        }
        if !status.is_success() {
            return Err(api_error(status.as_u16(), &bytes));
        }
        serde_json::from_slice(&bytes).map_err(Error::from)
    }

    async fn get_json_authed(&self, url: &str, query: &[(&str, String)]) -> Result<Value> {
        let token = self.access_token().await?;
        let response = self
            .http
            .get(url)
            .bearer_auth(token)
            .query(query)
            .timeout(std::time::Duration::from_secs(60))
            .send()
            .await?;
        self.json_response(response).await
    }

    async fn post_json_authed(&self, url: &str, body: &Value) -> Result<Value> {
        let token = self.access_token().await?;
        let response = self
            .http
            .post(url)
            .bearer_auth(token)
            .header("user-agent", LAUNCHER_USER_AGENT)
            .json(body)
            .timeout(std::time::Duration::from_secs(60))
            .send()
            .await?;
        self.json_response(response).await
    }

    async fn account_id(&self) -> Result<String> {
        let guard = self.session.lock().await;
        guard
            .as_ref()
            .map(|session| session.account_id.clone())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| Error::NotSignedIn("run `epicdl auth login` first".to_string()))
    }

    pub async fn account_identity(&self) -> Result<(String, String)> {
        let guard = self.session.lock().await;
        let session = guard
            .as_ref()
            .ok_or_else(|| Error::NotSignedIn("run `epicdl auth login` first".to_string()))?;
        Ok((session.account_id.clone(), session.display_name.clone()))
    }

    /// Launcher assets are per-account and contain every installable app.
    pub async fn assets(&self, platform: &str) -> Result<Vec<GameAsset>> {
        let label = self.config.settings.label.clone();
        let value = self
            .get_json_authed(
                &format!("https://{LAUNCHER_HOST}/launcher/api/public/assets/{platform}"),
                &[("label", label)],
            )
            .await?;
        serde_json::from_value(value).map_err(Error::from)
    }

    pub async fn entitlements(&self) -> Result<Vec<Value>> {
        let account = self.account_id().await?;
        let url =
            format!("https://{ENTITLEMENTS_HOST}/entitlement/api/account/{account}/entitlements");
        let mut all = Vec::new();
        loop {
            let start = all.len().to_string();
            let value = self
                .get_json_authed(&url, &[("start", start), ("count", "1000".to_string())])
                .await?;
            let page = value.as_array().cloned().unwrap_or_default();
            let done = page.len() < 1000;
            all.extend(page);
            if done {
                break;
            }
        }
        Ok(all)
    }

    /// Library items cover games that have no launcher asset (rare, mostly
    /// third-party managed titles). Kept for parity with Legendary.
    pub async fn library_items(&self) -> Result<Vec<Value>> {
        let url = format!("https://{LIBRARY_HOST}/library/api/public/items");
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut query = vec![("includeMetadata", "true".to_string())];
            if let Some(cursor) = &cursor {
                query.push(("cursor", cursor.clone()));
            }
            let value = self.get_json_authed(&url, &query).await?;
            if let Some(records) = value.get("records").and_then(Value::as_array) {
                all.extend(records.iter().cloned());
            }
            cursor = value
                .get("responseMetadata")
                .and_then(|metadata| metadata.get("nextCursor"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    /// Batched catalog lookup. One request per namespace per 20 items.
    pub async fn catalog_batch(
        &self,
        namespace: &str,
        catalog_item_ids: &[String],
    ) -> Result<HashMap<String, Value>> {
        let mut result = HashMap::new();
        for chunk in catalog_item_ids.chunks(20) {
            let mut query: Vec<(&str, String)> = Vec::new();
            for id in chunk {
                query.push(("id", id.clone()));
            }
            query.push(("country", self.config.settings.country.to_ascii_uppercase()));
            query.push(("locale", self.config.settings.locale.clone()));
            query.push(("includeDLCDetails", "true".to_string()));
            query.push(("includeMainGameDetails", "true".to_string()));
            let value = self
                .get_json_authed(
                    &format!(
                        "https://{CATALOG_HOST}/catalog/api/shared/namespace/{namespace}/bulk/items"
                    ),
                    &query,
                )
                .await?;
            if let Value::Object(items) = value {
                for (id, item) in items {
                    result.insert(id, item);
                }
            }
        }
        Ok(result)
    }

    pub async fn game_info(&self, namespace: &str, catalog_item_id: &str) -> Result<Value> {
        let mut items = self
            .catalog_batch(namespace, &[catalog_item_id.to_string()])
            .await?;
        items.remove(catalog_item_id).ok_or_else(|| {
            Error::Api(format!(
                "Epic published no catalog metadata for {catalog_item_id}"
            ))
        })
    }

    fn metadata_cache_path(&self, app_name: &str) -> PathBuf {
        self.config.paths.metadata_dir().join(format!(
            "{}.json",
            crate::config::sanitize_app_name(app_name)
        ))
    }

    fn read_cached_metadata(&self, app_name: &str) -> Option<Value> {
        let bytes = std::fs::read(self.metadata_cache_path(app_name)).ok()?;
        let wrapper: Value = serde_json::from_slice(&bytes).ok()?;
        wrapper.get("metadata").cloned()
    }

    fn write_cached_metadata(&self, app_name: &str, metadata: &Value) {
        let wrapper = json!({
            "fetched_at": crate::util::now_ts(),
            "metadata": metadata
        });
        if let Ok(bytes) = serde_json::to_vec(&wrapper) {
            let _ = crate::util::atomic_write(&self.metadata_cache_path(app_name), &bytes, 0o644);
        }
    }

    /// Owned library: every Windows launcher asset, enriched with catalog
    /// metadata (title, images, cloud-save folder, categories).
    ///
    /// `refresh_metadata` forces a catalog refresh; otherwise the on-disk
    /// cache is used and only missing entries are fetched.
    pub async fn library(&self, refresh_metadata: bool) -> Result<Vec<Game>> {
        let platform = self.config.settings.platform.clone();
        let assets = self.assets(&platform).await?;
        let mut by_app: BTreeMap<String, GameAsset> = BTreeMap::new();
        for asset in assets {
            if asset.app_name.is_empty()
                || asset.namespace == "ue"
                || asset.catalog_item_id.is_empty()
            {
                continue;
            }
            by_app.insert(asset.app_name.clone(), asset);
        }

        let mut metadata: HashMap<String, Value> = HashMap::new();
        let mut to_fetch: Vec<GameAsset> = Vec::new();
        for (app_name, asset) in &by_app {
            if !refresh_metadata {
                if let Some(cached) = self.read_cached_metadata(app_name) {
                    metadata.insert(app_name.clone(), cached);
                    continue;
                }
            }
            to_fetch.push(asset.clone());
        }

        if self.config.settings.fetch_metadata && !to_fetch.is_empty() {
            let mut groups: HashMap<String, Vec<(String, String)>> = HashMap::new();
            for asset in &to_fetch {
                groups
                    .entry(asset.namespace.clone())
                    .or_default()
                    .push((asset.app_name.clone(), asset.catalog_item_id.clone()));
            }
            for (namespace, entries) in groups {
                let ids: Vec<String> = entries.iter().map(|(_, id)| id.clone()).collect();
                match self.catalog_batch(&namespace, &ids).await {
                    Ok(items) => {
                        for (app_name, catalog_id) in entries {
                            if let Some(item) = items.get(&catalog_id) {
                                self.write_cached_metadata(&app_name, item);
                                metadata.insert(app_name, item.clone());
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!("catalog metadata batch failed: {error}");
                    }
                }
            }
        }

        let mut games = Vec::with_capacity(by_app.len());
        for (app_name, asset) in by_app {
            let meta = metadata
                .remove(&app_name)
                .unwrap_or_else(|| json!({"title": app_name, "namespace": asset.namespace, "id": asset.catalog_item_id}));
            let game = Game::from_asset(asset, meta);
            if game.is_dlc() || game.is_mod() {
                continue;
            }
            games.push(game);
        }
        games.sort_by(|left, right| {
            left.app_title
                .to_lowercase()
                .cmp(&right.app_title.to_lowercase())
                .then_with(|| left.app_name.cmp(&right.app_name))
        });
        Ok(games)
    }

    pub async fn game(&self, app_name: &str) -> Result<Game> {
        let games = self.library(false).await?;
        let query = app_name.trim();
        // Accept the app name (exact) or the display title (case-insensitive),
        // so `epicdl install "world of goo"` works from the README.
        if let Some(game) = games.iter().find(|game| game.app_name == query) {
            return Ok(game.clone());
        }
        if let Some(game) = games
            .iter()
            .find(|game| game.app_title.eq_ignore_ascii_case(query))
        {
            return Ok(game.clone());
        }
        games
            .into_iter()
            .find(|game| game.app_name.eq_ignore_ascii_case(query))
            .ok_or_else(|| Error::Api(format!("{app_name} is not in the Epic library")))
    }

    /// Manifest download locations, CDN roots, hash and encryption secrets.
    pub async fn manifest_info(&self, game: &Game) -> Result<ManifestInfo> {
        let namespace = game
            .namespace()
            .ok_or_else(|| Error::InvalidData("game metadata has no namespace".to_string()))?;
        let catalog_id = game.catalog_item_id().ok_or_else(|| {
            Error::InvalidData("game metadata has no catalog item id".to_string())
        })?;
        let platform = self.config.settings.platform.clone();
        let label = self.config.settings.label.clone();
        let value = self
            .get_json_authed(
                &format!(
                    "https://{LAUNCHER_HOST}/launcher/api/public/assets/v2/platform/{platform}/namespace/{namespace}/catalogItem/{catalog_id}/app/{}/label/{label}",
                    game.app_name
                ),
                &[],
            )
            .await?;
        let element = value
            .get("elements")
            .and_then(Value::as_array)
            .and_then(|elements| elements.first())
            .ok_or_else(|| Error::Api("Epic returned no manifest for this game".to_string()))?;

        let mut manifest_urls = Vec::new();
        let mut base_urls = Vec::new();
        let manifests = element
            .get("manifests")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for manifest in &manifests {
            let uri = manifest.get("uri").and_then(Value::as_str).unwrap_or("");
            if uri.is_empty() || !is_http_url(uri) {
                continue;
            }
            let params = manifest
                .get("queryParams")
                .and_then(Value::as_array)
                .map(|params| {
                    params
                        .iter()
                        .filter_map(|param| {
                            Some(format!(
                                "{}={}",
                                param.get("name")?.as_str()?,
                                param.get("value")?.as_str()?
                            ))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let url = if params.is_empty() {
                uri.to_string()
            } else {
                format!("{uri}?{}", params.join("&"))
            };
            if let Some(base) = uri.rsplit_once('/').map(|(base, _)| base) {
                if !base_urls.iter().any(|existing| existing == base) {
                    base_urls.push(base.to_string());
                }
            }
            manifest_urls.push(url);
        }
        if manifest_urls.is_empty() {
            return Err(Error::Api(
                "Epic returned no usable manifest URL".to_string(),
            ));
        }
        if let Some(preferred) = &self.config.settings.preferred_cdn {
            manifest_urls.sort_by_key(|url| !url.contains(preferred));
            base_urls.sort_by_key(|url| !url.contains(preferred));
        }

        let mut secrets = HashMap::new();
        if let Some(map) = element.get("secrets").and_then(Value::as_object) {
            for (key, value) in map {
                if let Some(secret) = value.as_str() {
                    secrets.insert(key.to_uppercase(), secret.to_string());
                }
            }
        }
        Ok(ManifestInfo {
            manifest_urls,
            base_urls,
            hash: element
                .get("hash")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_lowercase(),
            preloaded: element
                .get("isPreloaded")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            secrets,
            sidecar: element.get("sidecar").cloned(),
        })
    }

    /// Downloads the manifest from the first working CDN and checks its SHA-1.
    pub async fn manifest_bytes(&self, info: &ManifestInfo) -> Result<Vec<u8>> {
        let mut last_error = None;
        for url in &info.manifest_urls {
            let url = normalized_download_url(url, self.config.settings.disable_https);
            match self.download_bytes_plain(&url, 120).await {
                Ok(bytes) => {
                    if !info.hash.is_empty() && crate::util::sha1_hex(&bytes) != info.hash {
                        last_error = Some(Error::Manifest(
                            "manifest SHA-1 does not match Epic's hash".to_string(),
                        ));
                        continue;
                    }
                    return Ok(bytes);
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error
            .unwrap_or_else(|| Error::Manifest("no CDN answered the manifest request".to_string())))
    }

    /// Unauthenticated download for CDN and signed cloud-save links.
    pub async fn download_bytes_plain(&self, url: &str, timeout_secs: u64) -> Result<Vec<u8>> {
        if !is_http_url(url) {
            return Err(Error::Download("download URL is not HTTP(S)".to_string()));
        }
        let response = self
            .http
            .get(url)
            .timeout(std::time::Duration::from_secs(timeout_secs))
            .send()
            .await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        if !status.is_success() {
            return Err(Error::Download(format!(
                "CDN answered HTTP {}",
                status.as_u16()
            )));
        }
        Ok(bytes.to_vec())
    }

    /// Short-lived code the EOS SDK exchanges for a game session.
    pub async fn exchange_code(&self) -> Result<String> {
        let token = self.access_token().await?;
        let response = self
            .http
            .get(format!("https://{OAUTH_HOST}/account/api/oauth/exchange"))
            .bearer_auth(token)
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await?;
        let value = self.json_response(response).await?;
        value
            .get("code")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|code| !code.is_empty())
            .ok_or_else(|| Error::Api("Epic returned no game exchange code".to_string()))
    }

    /// Ownership verification token, needed by a few Ubisoft/EA titles.
    pub async fn ownership_token(&self, namespace: &str, catalog_item_id: &str) -> Result<Vec<u8>> {
        let account = self.account_id().await?;
        let token = self.access_token().await?;
        let response = self
            .http
            .post(format!(
                "https://ecommerceintegration-public-service-ecomprod02.ol.epicgames.com/ecommerceintegration/api/public/platforms/EPIC/identities/{account}/ownershipToken"
            ))
            .bearer_auth(token)
            .form(&[(
                "nsCatalogItemId",
                format!("{namespace}:{catalog_item_id}"),
            )])
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        if !status.is_success() {
            return Err(api_error(status.as_u16(), &bytes));
        }
        Ok(bytes.to_vec())
    }

    /// Epic playtime, in seconds, for one catalog artifact.
    pub async fn playtime(&self, artifact_id: &str) -> Result<u64> {
        let account = self.account_id().await?;
        let value = self
            .get_json_authed(
                &format!(
                    "https://{LIBRARY_HOST}/library/api/public/playtime/account/{account}/artifact/{artifact_id}"
                ),
                &[],
            )
            .await?;
        let artifact = value.get("artifact").unwrap_or(&value);
        artifact
            .get("totalTime")
            .or_else(|| artifact.get("total_time"))
            .or_else(|| value.get("totalTime"))
            .and_then(Value::as_u64)
            .ok_or_else(|| Error::Api("Epic published no playtime for this game".to_string()))
    }

    pub async fn achievements_definition(&self, namespace: &str) -> Result<Value> {
        self.post_json_authed(
            &format!("https://{STORE_GQL_HOST}/graphql"),
            &json!({
                "query": ACHIEVEMENTS_QUERY,
                "variables": {
                    "sandboxId": namespace,
                    "locale": self.config.settings.locale
                }
            }),
        )
        .await
    }

    pub async fn achievements_player(&self, namespace: &str) -> Result<Value> {
        let account = self.account_id().await?;
        self.post_json_authed(
            &format!("https://{STORE_GQL_HOST}/graphql"),
            &json!({
                "query": PLAYER_ACHIEVEMENTS_QUERY,
                "variables": {
                    "sandboxId": namespace,
                    "epicAccountId": account,
                    "locale": self.config.settings.locale
                }
            }),
        )
        .await
    }

    fn save_base(&self, account: &str, app_name: &str) -> String {
        format!("https://{DATASTORAGE_HOST}/api/v1/access/egstore/savesync/{account}/{app_name}")
    }

    /// Lists the cloud-save objects for a game. `manifests=true` lists the
    /// available save versions, false lists every object (manifests + chunks).
    pub async fn cloud_saves(&self, app_name: &str, manifests: bool) -> Result<CloudListing> {
        let account = self.account_id().await?;
        let mut url = self.save_base(&account, app_name);
        url.push_str(if manifests { "/manifests/" } else { "/" });
        let value = self.get_json_authed(&url, &[]).await?;
        Ok(serde_json::from_value(value).unwrap_or_default())
    }

    /// Asks Epic for write links for a new save manifest and its chunks.
    pub async fn create_cloud_saves(
        &self,
        app_name: &str,
        filenames: &[String],
    ) -> Result<CloudListing> {
        let account = self.account_id().await?;
        let token = self.access_token().await?;
        let response = self
            .http
            .post(self.save_base(&account, app_name))
            .bearer_auth(token)
            .json(&json!({ "files": filenames }))
            .timeout(std::time::Duration::from_secs(60))
            .send()
            .await?;
        let value = self.json_response(response).await?;
        Ok(serde_json::from_value(value).unwrap_or_default())
    }

    pub async fn delete_cloud_save(&self, path: &str) -> Result<()> {
        let token = self.access_token().await?;
        let encoded: Vec<String> = path
            .split('/')
            .map(|segment| url::form_urlencoded::byte_serialize(segment.as_bytes()).collect())
            .collect();
        let response = self
            .http
            .delete(format!(
                "https://{DATASTORAGE_HOST}/api/v1/data/egstore/{}",
                encoded.join("/")
            ))
            .bearer_auth(token)
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let bytes = response.bytes().await?;
        Err(api_error(status.as_u16(), &bytes))
    }

    pub async fn upload_bytes(&self, write_link: &str, bytes: Vec<u8>) -> Result<()> {
        if !is_http_url(write_link) {
            return Err(Error::Download(
                "Epic returned an invalid write link".to_string(),
            ));
        }
        let response = self
            .http
            .put(write_link)
            .body(bytes)
            .timeout(std::time::Duration::from_secs(300))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(Error::Download(format!(
                "save upload answered HTTP {}",
                response.status().as_u16()
            )));
        }
        Ok(())
    }

    /// Checks that an app has an installable asset. Used by `info` and by the
    /// install command before downloading a manifest.
    pub async fn asset_for(&self, app_name: &str) -> Result<GameAsset> {
        let platform = self.config.settings.platform.clone();
        let assets = self.assets(&platform).await?;
        assets
            .into_iter()
            .find(|asset| asset.app_name == app_name)
            .ok_or_else(|| Error::Api(format!("{app_name} has no installable Windows build")))
    }
}

pub fn is_http_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn normalized_download_url(url: &str, allow_http: bool) -> String {
    if allow_http {
        url.replacen("https://", "http://", 1)
    } else {
        url.to_string()
    }
}

fn api_error(status: u16, bytes: &[u8]) -> Error {
    let value: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    let code = value
        .get("errorCode")
        .and_then(Value::as_str)
        .unwrap_or("unknown_error");
    let message = value
        .get("errorMessage")
        .and_then(Value::as_str)
        .unwrap_or("Epic refused the request");
    if code == "errors.com.epicgames.oauth.corrective_action_required" {
        let action = value
            .get("continuationUrl")
            .and_then(Value::as_str)
            .unwrap_or("https://www.epicgames.com/id/login");
        return Error::Api(format!(
            "{message}; open {action} to resolve the account action"
        ));
    }
    Error::Api(format!("HTTP {status}: {code}: {message}"))
}

/// All fields Quark needs for achievements. Kept in one place so the query is
/// easy to update if Epic changes the schema.
const ACHIEVEMENTS_QUERY: &str = r#"
query Achievement($sandboxId: String!, $locale: String!) {
  Achievement {
    productAchievementsRecordBySandbox(sandboxId: $sandboxId, locale: $locale) {
      sandboxId
      totalAchievements
      totalProductXP
      platinumRarity { percent }
      achievements {
        achievement {
          name
          hidden
          isBase
          unlockedDisplayName
          lockedDisplayName
          unlockedDescription
          lockedDescription
          unlockedIconLink
          lockedIconLink
          XP
          rarity { percent }
        }
      }
    }
  }
}
"#;

const PLAYER_ACHIEVEMENTS_QUERY: &str = r#"
query PlayerAchievement($epicAccountId: String!, $sandboxId: String!) {
  PlayerAchievement {
    playerAchievementGameRecordsBySandbox(epicAccountId: $epicAccountId, sandboxId: $sandboxId) {
      records {
        totalXP
        totalUnlocked
        playerAchievements {
          playerAchievement {
            sandboxId
            epicAccountId
            unlocked
            progress
            XP
            unlockDate
            achievementName
            isBase
            achievementSetId
          }
        }
      }
    }
  }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_url_points_at_the_epic_redirect_api() {
        let url = EpicApi::login_url();
        assert!(url.starts_with("https://www.epicgames.com/id/login?redirectUrl="));
        assert!(url.contains("responseType%3Dcode"));
    }

    #[test]
    fn api_errors_keep_the_corrective_action_url() {
        let error = api_error(
            403,
            br#"{"errorCode":"errors.com.epicgames.oauth.corrective_action_required",
                 "errorMessage":"action required","continuationUrl":"https://epic.example/action"}"#,
        );
        let text = error.to_string();
        assert!(text.contains("https://epic.example/action"));
    }

    #[test]
    fn download_urls_can_be_downgraded_for_a_lan_cache() {
        assert_eq!(
            normalized_download_url("https://cdn.example/chunk", true),
            "http://cdn.example/chunk"
        );
        assert_eq!(
            normalized_download_url("https://cdn.example/chunk", false),
            "https://cdn.example/chunk"
        );
    }
}
