use anyhow::Context as _;
use botabot_server::{AppState, Config, router};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let config = Config::from_env().context("configuring the server (see server/README.md)")?;
    let listen = std::env::var("BOTABOT_LISTEN").unwrap_or_else(|_| "127.0.0.1:8787".into());
    log::info!(
        "trusting {} for audience {}{}",
        config.issuer(),
        config.server_client_id,
        config.required_role.as_deref().map(|r| format!(", role {r}")).unwrap_or_default()
    );
    let listener = tokio::net::TcpListener::bind(&listen).await.with_context(|| format!("binding {listen}"))?;
    log::info!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, router(AppState::new(config))).await?;
    Ok(())
}
