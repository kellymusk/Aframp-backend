use std::net::SocketAddr;
use std::sync::Arc;

use aframp::{build_state, router, AppConfig};
use axum::http::{HeaderName, HeaderValue, Request};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::request_id::{PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

mod rates;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();

    let env_filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());

    // LOG_FORMAT=json emits structured JSON logs for production log aggregators
    // (Datadog, CloudWatch, etc.); anything else keeps human-readable text for dev.
    let log_format = std::env::var("LOG_FORMAT").unwrap_or_else(|_| "text".to_string());
    if log_format.eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(env_filter)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(env_filter).init();
    }

    // `--rotate-key` runs the WALLET_ENCRYPTION_KEY rotation and exits —
    // it never starts the HTTP server or the deposit worker. See
    // src/rotate_key.rs for the full operational sequence.
    if std::env::args().nth(1).as_deref() == Some("--rotate-key") {
        return aframp::rotate_key::run().await;
    }

    let config = AppConfig::from_env()?;
    let state = Arc::new(build_state(&config).await?);

    // Reconcile pending withdrawals on startup (older than 10 minutes)
    if let Err(err) = aframp::services::withdrawals::reconcile_pending_withdrawals(
        &state.db,
        state.payment_provider.as_ref(),
    )
    .await
    {
        tracing::error!(error = %err, "failed to reconcile pending withdrawals on startup");
    }

    // Flipped to `true` on SIGTERM/Ctrl-C so the deposit worker stops between
    // polls instead of being killed mid-deposit.
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let worker = tokio::spawn(aframp::blockchain::worker::run(
        state.clone(),
        config.stellar_horizon_url.clone(),
        config.stellar_poll_interval_secs,
        config.stellar_poll_concurrency,
        config.stellar_min_confirmations,
        shutdown_rx,
    ));

    // Purge stale OTP challenges (and the PII they hold) on a schedule; see
    // `spawn_otp_challenge_purge` and docs/SECURITY.md for the retention policy.
    spawn_otp_challenge_purge(state.db.clone());

    // Finish webhook retries that were persisted before a restart (#1447).
    spawn_webhook_retry_worker(
        state.db.clone(),
        aframp::services::merchant_webhooks::delivery_client(),
        state.webhook_secret.as_str().to_string(),
    );

    // Auth travels as an HttpOnly cookie for browsers, so credentials are on —
    // which means origins must be listed explicitly, never mirrored back.
    let origins = config
        .cors_allowed_origins
        .iter()
        .map(|origin| origin.parse::<HeaderValue>())
        .collect::<Result<Vec<_>, _>>()?;
    tracing::info!(?origins, "cors allowed origins");

    if config.cookie.same_site == aframp::SameSite::None {
        tracing::warn!(
            "COOKIE_SAME_SITE=none sends the session on cross-site requests; \
             serve the frontend same-origin instead if you can, or add CSRF tokens"
        );
    }

    let cors = aframp::cors_layer(origins);

    // Parsed and validated in AppConfig::from_env (invalid values fail startup).
    let max_request_body_bytes = config.max_request_body_bytes;
    tracing::info!(max_request_body_bytes, "request body limit configured");

    let app = router((*state).clone())
        .merge(rates::router())
        .layer(cors)
        // X-Request-ID: set before Trace so the id is on the request span,
        // propagated after so it lands on the response. Incoming ids are
        // only trusted if they're valid UUIDs (see SanitizingRequestId).
        .layer(SetRequestIdLayer::new(
            HeaderName::from_static("x-request-id"),
            aframp::middleware::SanitizingRequestId,
        ))
        .layer(
            TraceLayer::new_for_http().make_span_with(|req: &Request<axum::body::Body>| {
                let request_id = req
                    .headers()
                    .get("x-request-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                tracing::info_span!(
                    "request",
                    method = %req.method(),
                    uri = %req.uri(),
                    request_id = %request_id,
                )
            }),
        )
        .layer(PropagateRequestIdLayer::new(HeaderName::from_static(
            "x-request-id",
        )))
        .layer(RequestBodyLimitLayer::new(max_request_body_bytes));

    let address: SocketAddr = config.bind_addr.parse()?;
    tracing::info!(%address, "aframp started");
    // Connection info gives `/login` the peer IP for per-IP rate limiting.
    axum::serve(
        tokio::net::TcpListener::bind(address).await?,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    // The server has drained in-flight requests; let the worker finish its
    // current poll, but don't hang shutdown on a stuck Horizon call.
    let _ = shutdown_tx.send(true);
    match tokio::time::timeout(std::time::Duration::from_secs(30), worker).await {
        Ok(Ok(())) => tracing::info!("shutdown complete"),
        Ok(Err(err)) => tracing::error!(error = %err, "deposit worker panicked"),
        Err(_) => tracing::warn!("deposit worker did not stop within 30s; exiting anyway"),
    }
    Ok(())
}

/// How often stale `otp_challenges` rows are purged.
const OTP_PURGE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Runs [`aframp::services::otp::purge_stale_challenges`] immediately and then
/// every [`OTP_PURGE_INTERVAL`], so consumed/expired challenges (which hold
/// pending password hashes) never outlive their 24-hour retention window by
/// more than an hour. Failures are logged and retried on the next tick.
fn spawn_otp_challenge_purge(db: sqlx::PgPool) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(OTP_PURGE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            match aframp::services::otp::purge_stale_challenges(&db).await {
                Ok(purged) => {
                    tracing::info!(purged, "purged stale otp_challenges rows")
                }
                Err(err) => {
                    tracing::error!(error = %err, "otp_challenges purge failed")
                }
            }
        }
    });
}

/// Resolves on Ctrl-C or SIGTERM (what container platforms send on shutdown).
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %err, "failed to listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sigterm) => {
                sigterm.recv().await;
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("shutdown signal received; draining requests");
}
