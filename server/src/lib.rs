//! Botabot server, Stage 1 stub: OIDC sign-in only.
//!
//! The desktop app needs only this server's URL. It reads `/.well-known/botabot` to learn
//! which tenant, client and scope to sign in with (auth code + PKCE, as a public client),
//! then sends the access token as `Authorization: Bearer` on every call.
//!
//! The server checks each token's signature against the tenant's published keys, plus its
//! issuer, audience (this server's API), expiry and, optionally, an app role. `/me` returns
//! who the caller is; the session and agent APIs build on the same check later.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow};
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

/// Where the server trusts tokens from, and what it tells the app.
#[derive(Clone, Debug)]
pub struct Config {
    /// Entra tenant (directory) id.
    pub tenant_id: String,
    /// The server API's application (client) id: the `aud` of tokens issued to it.
    pub server_client_id: String,
    /// The desktop app's public client id, which the app signs in as.
    pub desktop_client_id: String,
    /// The scope the app asks for, e.g. `api://<server>/access_as_user`.
    pub scope: String,
    /// App role a caller must hold, e.g. `Botabot.User`. None lets any tenant user in.
    pub required_role: Option<String>,
    /// Login host. Default https://login.microsoftonline.com (overridden in tests).
    pub authority_host: String,
}

impl Config {
    /// Reads `BOTABOT_TENANT_ID`, `BOTABOT_SERVER_CLIENT_ID`, `BOTABOT_DESKTOP_CLIENT_ID`, and
    /// optionally `BOTABOT_SERVER_SCOPE`, `BOTABOT_REQUIRED_ROLE`, `BOTABOT_AUTHORITY_HOST`.
    pub fn from_env() -> anyhow::Result<Self> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let need = |k: &str| var(k).ok_or_else(|| anyhow!("{k} is not set"));
        let server_client_id = need("BOTABOT_SERVER_CLIENT_ID")?;
        Ok(Self {
            tenant_id: need("BOTABOT_TENANT_ID")?,
            desktop_client_id: need("BOTABOT_DESKTOP_CLIENT_ID")?,
            scope: var("BOTABOT_SERVER_SCOPE")
                .unwrap_or_else(|| format!("api://{server_client_id}/access_as_user")),
            server_client_id,
            required_role: var("BOTABOT_REQUIRED_ROLE"),
            authority_host: var("BOTABOT_AUTHORITY_HOST")
                .unwrap_or_else(|| "https://login.microsoftonline.com".into()),
        })
    }

    fn host(&self) -> &str {
        self.authority_host.trim_end_matches('/')
    }

    /// The `iss` of v2.0 access tokens from this tenant.
    pub fn issuer(&self) -> String {
        format!("{}/{}/v2.0", self.host(), self.tenant_id)
    }

    fn jwks_uri(&self) -> String {
        format!("{}/{}/discovery/v2.0/keys", self.host(), self.tenant_id)
    }
}

/// What `/.well-known/botabot` returns: everything the app needs to sign in.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Discovery {
    pub version: u32,
    pub issuer: String,
    pub authority_host: String,
    pub tenant_id: String,
    pub client_id: String,
    pub scope: String,
}

/// The caller, from a checked token.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Caller {
    /// Stable user id within the tenant (`oid`); with `tid`, the key for owning sessions.
    pub oid: String,
    pub tid: String,
    pub name: Option<String>,
    pub username: Option<String>,
    pub roles: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Claims {
    oid: String,
    tid: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    preferred_username: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
}

/// The tenant's signing keys, refetched when a token names a key we don't have
/// (Entra rotates keys), but at most once a minute.
struct Keys {
    set: JwkSet,
    fetched: Option<Instant>,
}

pub struct AppState {
    config: Config,
    http: reqwest::Client,
    keys: RwLock<Keys>,
}

impl AppState {
    pub fn new(config: Config) -> Arc<Self> {
        Arc::new(Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("HTTP client"),
            keys: RwLock::new(Keys { set: JwkSet { keys: Vec::new() }, fetched: None }),
        })
    }

    async fn key_for(&self, kid: &str) -> anyhow::Result<DecodingKey> {
        if let Some(jwk) = self.keys.read().await.set.find(kid) {
            return DecodingKey::from_jwk(jwk).context("unusable signing key");
        }
        let mut keys = self.keys.write().await;
        let fresh = keys.fetched.is_some_and(|t| t.elapsed() < Duration::from_secs(60));
        if !fresh {
            let url = self.config.jwks_uri();
            log::info!("fetching signing keys from {url}");
            keys.set = self
                .http
                .get(&url)
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .with_context(|| format!("GET {url}"))?
                .json()
                .await
                .context("parsing the tenant's signing keys")?;
            keys.fetched = Some(Instant::now());
        }
        let jwk = keys.set.find(kid).ok_or_else(|| anyhow!("unknown signing key {kid}"))?;
        DecodingKey::from_jwk(jwk).context("unusable signing key")
    }

    /// Checks a bearer token: signature, issuer, audience, expiry, tenant, then the role.
    pub async fn check(&self, token: &str) -> Result<Caller, ApiError> {
        let header = decode_header(token).map_err(|e| ApiError::unauthorized(format!("bad token: {e}")))?;
        let kid = header.kid.ok_or_else(|| ApiError::unauthorized("token has no key id"))?;
        let key = self.key_for(&kid).await.map_err(|e| ApiError::unauthorized(format!("{e:#}")))?;

        let c = &self.config;
        let mut v = Validation::new(Algorithm::RS256);
        // v2.0 tokens carry the bare client id; accept the api:// form too.
        v.set_audience(&[c.server_client_id.clone(), format!("api://{}", c.server_client_id)]);
        v.set_issuer(&[c.issuer()]);
        v.set_required_spec_claims(&["exp", "iss", "aud"]);
        v.leeway = 60;
        let claims = decode::<Claims>(token, &key, &v)
            .map_err(|e| ApiError::unauthorized(format!("token rejected: {e}")))?
            .claims;
        if claims.tid != c.tenant_id {
            return Err(ApiError::unauthorized("token is from another tenant"));
        }
        if let Some(role) = &c.required_role {
            if !claims.roles.iter().any(|r| r == role) {
                return Err(ApiError::forbidden(format!("you need the {role} role")));
            }
        }
        Ok(Caller {
            oid: claims.oid,
            tid: claims.tid,
            name: claims.name,
            username: claims.preferred_username,
            roles: claims.roles,
        })
    }
}

/// A JSON error with the right status (and a `WWW-Authenticate` challenge on 401).
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn unauthorized(m: impl Into<String>) -> Self {
        Self { status: StatusCode::UNAUTHORIZED, message: m.into() }
    }
    fn forbidden(m: impl Into<String>) -> Self {
        Self { status: StatusCode::FORBIDDEN, message: m.into() }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if self.status == StatusCode::UNAUTHORIZED {
            log::info!("401: {}", self.message);
        }
        let body = Json(serde_json::json!({ "error": self.message }));
        let mut res = (self.status, body).into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            res.headers_mut().insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Bearer"));
        }
        res
    }
}

impl FromRequestParts<Arc<AppState>> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<AppState>) -> Result<Self, ApiError> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
            .ok_or_else(|| ApiError::unauthorized("sign in first: no bearer token"))?;
        state.check(token.trim()).await
    }
}

async fn discovery(State(s): State<Arc<AppState>>) -> Json<Discovery> {
    let c = &s.config;
    Json(Discovery {
        version: 1,
        issuer: c.issuer(),
        authority_host: c.host().to_owned(),
        tenant_id: c.tenant_id.clone(),
        client_id: c.desktop_client_id.clone(),
        scope: c.scope.clone(),
    })
}

async fn me(caller: Caller) -> Json<Caller> {
    Json(caller)
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/.well-known/botabot", get(discovery))
        .route("/me", get(me))
        .with_state(state)
}

#[cfg(test)]
mod tests;
