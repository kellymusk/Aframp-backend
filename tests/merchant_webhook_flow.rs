mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use serde_json::json;

use aframp::services::merchant_webhooks::{self, RetryPolicy};
use common::{ensure_merchant, send, state};

/// What the test receiver saw: (signature header, event header, body).
type Received = Arc<Mutex<Vec<(String, String, String)>>>;

/// Local HTTP receiver that fails the first `failures` requests with 500 and
/// accepts the rest. Returns its URL and what it received.
async fn receiver(failures: usize) -> (String, Received) {
    let received: Received = Arc::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().route(
        "/hook",
        axum::routing::post({
            let received = received.clone();
            move |headers: HeaderMap, body: String| async move {
                let header = |name: &str| {
                    headers
                        .get(name)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_string()
                };
                received.lock().unwrap().push((
                    header(merchant_webhooks::SIGNATURE_HEADER),
                    header(merchant_webhooks::EVENT_HEADER),
                    body,
                ));
                if calls.fetch_add(1, Ordering::SeqCst) < failures {
                    StatusCode::INTERNAL_SERVER_ERROR
                } else {
                    StatusCode::OK
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, received)
}

/// Wait until the delivery leaves `pending`, returning (status, attempts).
async fn wait_for_delivery(db: &sqlx::PgPool, id: uuid::Uuid) -> (String, i32) {
    for _ in 0..200 {
        let row: (String, i32) =
            sqlx::query_as("SELECT status, attempts FROM webhook_deliveries WHERE id = $1")
                .bind(id)
                .fetch_one(db)
                .await
                .unwrap();
        if row.0 != "pending" {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("delivery {id} never left pending");
}

fn fast_retries(max_attempts: u32) -> RetryPolicy {
    RetryPolicy {
        max_attempts,
        base_delay: Duration::from_millis(10),
    }
}

#[tokio::test]
async fn register_and_list_webhooks() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "webhook_register").await;

    let (status, json) = send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token),
        Some(json!({ "url": "not a url" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "invalid url should be rejected: {json}"
    );

    let (status, created) = send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token),
        Some(json!({ "url": "https://merchant.example.com/aframp" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register failed: {created}");
    assert_eq!(created["merchant_id"], merchant_id);

    let (status, json) = send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token),
        Some(json!({ "url": "https://merchant.example.com/aframp" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "duplicate should conflict: {json}"
    );

    let (status, list) = send(app.clone(), "GET", "/webhooks", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "list failed: {list}");
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"][0]["url"], "https://merchant.example.com/aframp");
    assert_eq!(list["has_more"], false);
    assert!(list["next_cursor"].is_null());

    let (status, _) = send(app.clone(), "GET", "/webhooks", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// #1594: `GET /webhooks` pages with a `(created_at, id)` keyset cursor. A
/// page boundary must stay stable when new webhooks are registered between
/// page requests: no row is skipped or repeated, and rows inserted after the
/// first page was fetched appear only after the existing ones.
#[tokio::test]
async fn list_pagination_is_stable_under_concurrent_inserts() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "webhook_list_cursor").await;
    let merchant_id: uuid::Uuid = merchant_id.parse().unwrap();

    sqlx::query("DELETE FROM merchant_webhooks WHERE merchant_id = $1")
        .bind(merchant_id)
        .execute(&state.db)
        .await
        .unwrap();

    let mut expected = Vec::new();
    for i in 0..5 {
        let hook = merchant_webhooks::register(
            &state.db,
            merchant_id,
            &format!("https://merchant.example.com/hook/{i}"),
            true,
        )
        .await
        .unwrap();
        expected.push(hook.id.to_string());
    }

    let (status, page1) = send(app.clone(), "GET", "/webhooks?limit=2", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "page 1 failed: {page1}");
    assert_eq!(page1["has_more"], true);
    let cursor = page1["next_cursor"].as_str().expect("next_cursor").to_owned();

    // Concurrent inserts between page requests.
    let inserts = (5..8).map(|i| {
        let db = state.db.clone();
        tokio::spawn(async move {
            merchant_webhooks::register(
                &db,
                merchant_id,
                &format!("https://merchant.example.com/hook/{i}"),
                true,
            )
            .await
            .unwrap()
        })
    });
    for handle in inserts {
        handle.await.unwrap();
    }

    let mut seen: Vec<String> = page1["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["id"].as_str().unwrap().to_owned())
        .collect();
    let mut next = Some(cursor);
    while let Some(c) = next {
        let (status, page) = send(
            app.clone(),
            "GET",
            &format!("/webhooks?limit=2&cursor={c}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "page failed: {page}");
        seen.extend(
            page["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| w["id"].as_str().unwrap().to_owned()),
        );
        next = page["next_cursor"].as_str().map(str::to_owned);
    }

    assert_eq!(seen.len(), 8, "every webhook is listed exactly once: {seen:?}");
    let mut deduped = seen.clone();
    deduped.sort();
    deduped.dedup();
    assert_eq!(deduped.len(), seen.len(), "no webhook repeated across pages");
    assert_eq!(&seen[..5], &expected[..], "pre-existing rows keep their order");

    let (status, _) = send(
        app.clone(),
        "GET",
        "/webhooks?cursor=not-a-cursor",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "malformed cursor is rejected");
}

#[tokio::test]
async fn register_rejects_private_targets_by_default() {
    let mut state = state().await;
    state.webhook_allow_private_targets = false;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "webhook_private_target").await;

    for url in [
        "http://127.0.0.1:8080/hook",
        "http://localhost/hook",
        "http://169.254.169.254/latest/meta-data",
        "http://10.0.0.5/hook",
        "http://[::1]/hook",
    ] {
        let (status, json) = send(
            app.clone(),
            "POST",
            "/webhooks",
            Some(&token),
            Some(json!({ "url": url })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{url} must be rejected: {json}"
        );
    }
}

#[tokio::test]
async fn dispatch_delivers_signed_payment_confirmed_event() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "webhook_dispatch").await;
    let (url, received) = receiver(0).await;
    let (status, json) = send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token),
        Some(json!({ "url": url })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register failed: {json}");

    let payload = json!({
        "type": merchant_webhooks::PAYMENT_CONFIRMED,
        "data": { "tx_hash": "abc123", "amount_stroops": 10_000_000 }
    });
    let ids = merchant_webhooks::dispatch(
        &state.db,
        &reqwest::Client::new(),
        state.webhook_secret.as_str(),
        merchant_id.parse().unwrap(),
        merchant_webhooks::PAYMENT_CONFIRMED,
        &payload,
        fast_retries(3),
    )
    .await
    .unwrap();
    assert_eq!(ids.len(), 1);

    assert_eq!(
        wait_for_delivery(&state.db, ids[0]).await,
        ("delivered".to_string(), 1)
    );

    let received = received.lock().unwrap();
    let (signature, event, body) = &received[0];
    assert_eq!(event, "payment.confirmed");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap(),
        payload
    );
    assert_eq!(
        signature,
        &merchant_webhooks::sign(state.webhook_secret.as_str(), body.as_bytes()),
        "signature must be HMAC-SHA256 of the exact body with WEBHOOK_SECRET"
    );
}

#[tokio::test]
async fn dispatch_retries_until_the_receiver_succeeds() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "webhook_retry").await;
    let (url, received) = receiver(2).await;
    send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token),
        Some(json!({ "url": url })),
    )
    .await;

    let ids = merchant_webhooks::dispatch(
        &state.db,
        &reqwest::Client::new(),
        state.webhook_secret.as_str(),
        merchant_id.parse().unwrap(),
        merchant_webhooks::PAYMENT_CONFIRMED,
        &json!({ "type": "payment.confirmed" }),
        fast_retries(5),
    )
    .await
    .unwrap();

    assert_eq!(
        wait_for_delivery(&state.db, ids[0]).await,
        ("delivered".to_string(), 3)
    );
    assert_eq!(
        received.lock().unwrap().len(),
        3,
        "two failures, then success"
    );
}

#[tokio::test]
async fn dispatch_marks_delivery_failed_after_max_attempts() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "webhook_exhausted").await;
    let (url, received) = receiver(usize::MAX).await;
    send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token),
        Some(json!({ "url": url })),
    )
    .await;

    let ids = merchant_webhooks::dispatch(
        &state.db,
        &reqwest::Client::new(),
        state.webhook_secret.as_str(),
        merchant_id.parse().unwrap(),
        merchant_webhooks::PAYMENT_CONFIRMED,
        &json!({ "type": "payment.confirmed" }),
        fast_retries(3),
    )
    .await
    .unwrap();

    assert_eq!(
        wait_for_delivery(&state.db, ids[0]).await,
        ("failed".to_string(), 3)
    );
    assert_eq!(received.lock().unwrap().len(), 3);
    let last_error: Option<String> =
        sqlx::query_scalar("SELECT last_error FROM webhook_deliveries WHERE id = $1")
            .bind(ids[0])
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(
        last_error.as_deref(),
        Some("HTTP 500 Internal Server Error")
    );
}
