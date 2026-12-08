//! The token check against a fake tenant: its own RSA key, served as a JWKS like Entra's.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{EncodingKey, Header, encode};
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::traits::PublicKeyParts;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::*;

const TENANT: &str = "11111111-1111-1111-1111-111111111111";
const SERVER: &str = "22222222-2222-2222-2222-222222222222";
const DESKTOP: &str = "33333333-3333-3333-3333-333333333333";
const KID: &str = "test-key";

struct Tenant {
    signing: EncodingKey,
    jwks: Value,
}

/// One RSA key for the whole test run (generating one is slow in debug builds).
fn tenant() -> &'static Tenant {
    static T: OnceLock<Tenant> = OnceLock::new();
    T.get_or_init(|| {
        let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let der = key.to_pkcs1_der().unwrap();
        let public = key.to_public_key();
        Tenant {
            signing: EncodingKey::from_rsa_der(der.as_bytes()),
            jwks: json!({ "keys": [{
                "kty": "RSA", "use": "sig", "alg": "RS256", "kid": KID,
                "n": URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),
                "e": URL_SAFE_NO_PAD.encode(public.e().to_bytes_be()),
            }]}),
        }
    })
}

/// Serves the fake tenant's keys; returns the authority host to point the server at.
async fn fake_entra() -> String {
    let jwks = tenant().jwks.clone();
    let app = Router::new().route(
        &format!("/{TENANT}/discovery/v2.0/keys"),
        get(move || {
            let jwks = jwks.clone();
            async move { axum::Json(jwks) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn config(host: &str, role: Option<&str>) -> Config {
    Config {
        tenant_id: TENANT.into(),
        server_client_id: SERVER.into(),
        desktop_client_id: DESKTOP.into(),
        scope: format!("api://{SERVER}/access_as_user"),
        required_role: role.map(str::to_owned),
        authority_host: host.into(),
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

/// A token as Entra would issue it to the server API; `edit` changes claims.
fn token(host: &str, edit: impl FnOnce(&mut Value)) -> String {
    let mut claims = json!({
        "iss": format!("{host}/{TENANT}/v2.0"),
        "aud": SERVER,
        "exp": now() + 3600,
        "nbf": now() - 10,
        "iat": now() - 10,
        "tid": TENANT,
        "oid": "44444444-4444-4444-4444-444444444444",
        "name": "Test User",
        "preferred_username": "test@example.org",
        "roles": ["Botabot.User"],
        "scp": "access_as_user",
    });
    edit(&mut claims);
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(KID.into());
    encode(&header, &claims, &tenant().signing).unwrap()
}

async fn get_path(app: &Router, path: &str, bearer: Option<&str>) -> (StatusCode, Value) {
    let mut req = Request::get(path);
    if let Some(t) = bearer {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let res = app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn discovery_tells_the_app_how_to_sign_in() {
    let host = fake_entra().await;
    let app = router(AppState::new(config(&host, None)));
    let (status, body) = get_path(&app, "/.well-known/botabot", None).await;
    assert_eq!(status, StatusCode::OK);
    let d: Discovery = serde_json::from_value(body).unwrap();
    assert_eq!(d.client_id, DESKTOP);
    assert_eq!(d.tenant_id, TENANT);
    assert_eq!(d.scope, format!("api://{SERVER}/access_as_user"));
    assert_eq!(d.issuer, format!("{host}/{TENANT}/v2.0"));
}

#[tokio::test]
async fn me_returns_the_caller_for_a_good_token() {
    let host = fake_entra().await;
    let app = router(AppState::new(config(&host, Some("Botabot.User"))));
    let (status, body) = get_path(&app, "/me", Some(&token(&host, |_| {}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "Test User");
    assert_eq!(body["username"], "test@example.org");
    assert_eq!(body["oid"], "44444444-4444-4444-4444-444444444444");
}

#[tokio::test]
async fn me_rejects_bad_tokens() {
    let host = fake_entra().await;
    let app = router(AppState::new(config(&host, Some("Botabot.User"))));
    let cases: Vec<(&str, Option<String>, StatusCode)> = vec![
        ("no token", None, StatusCode::UNAUTHORIZED),
        ("garbage", Some("not.a.jwt".into()), StatusCode::UNAUTHORIZED),
        ("expired", Some(token(&host, |c| c["exp"] = json!(now() - 3600))), StatusCode::UNAUTHORIZED),
        ("other audience", Some(token(&host, |c| c["aud"] = json!("someone-else"))), StatusCode::UNAUTHORIZED),
        ("other issuer", Some(token(&host, |c| c["iss"] = json!("https://evil.example/v2.0"))), StatusCode::UNAUTHORIZED),
        ("other tenant", Some(token(&host, |c| c["tid"] = json!("99999999-9999-9999-9999-999999999999"))), StatusCode::UNAUTHORIZED),
        ("no role", Some(token(&host, |c| c["roles"] = json!([]))), StatusCode::FORBIDDEN),
    ];
    for (name, bearer, want) in cases {
        let (status, body) = get_path(&app, "/me", bearer.as_deref()).await;
        assert_eq!(status, want, "{name}: {body}");
        assert!(body["error"].is_string(), "{name}: {body}");
    }
}

#[tokio::test]
async fn tampered_signature_is_rejected() {
    let host = fake_entra().await;
    let app = router(AppState::new(config(&host, None)));
    let good = token(&host, |_| {});
    let (head, rest) = good.split_once('.').unwrap();
    let (_, sig) = rest.split_once('.').unwrap();
    let forged_claims = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({
            "iss": format!("{host}/{TENANT}/v2.0"), "aud": SERVER, "exp": now() + 3600,
            "tid": TENANT, "oid": "attacker", "roles": ["Botabot.Admin"],
        }))
        .unwrap(),
    );
    let (status, _) = get_path(&app, "/me", Some(&format!("{head}.{forged_claims}.{sig}"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn role_is_optional() {
    let host = fake_entra().await;
    let app = router(AppState::new(config(&host, None)));
    let (status, _) = get_path(&app, "/me", Some(&token(&host, |c| c["roles"] = json!([])))).await;
    assert_eq!(status, StatusCode::OK);
}
