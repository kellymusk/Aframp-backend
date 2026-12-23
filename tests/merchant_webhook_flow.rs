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
        max_delay: Duration::from_millis(100),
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
        "http://169.254.169.254/latest/meta-data/",
        "http://[::ffff:169.254.169.254]/latest/meta-data/",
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
async fn dispatch_deduplicates_the_same_payment_event() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "webhook_dedup").await;
    let (url, received) = receiver(0).await;
    send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token),
        Some(json!({ "url": url })),
    )
    .await;
    let payload = json!({
        "type": merchant_webhooks::PAYMENT_CONFIRMED,
        "data": { "payment_id": "payment-dedup-fixture" }
    });

    let first = merchant_webhooks::dispatch(
        &state.db,
        &reqwest::Client::new(),
        state.webhook_secret.as_str(),
        merchant_id.parse().unwrap(),
        merchant_webhooks::PAYMENT_CONFIRMED,
        &payload,
        fast_retries(2),
    )
    .await
    .unwrap();
    let second = merchant_webhooks::dispatch(
        &state.db,
        &reqwest::Client::new(),
        state.webhook_secret.as_str(),
        merchant_id.parse().unwrap(),
        merchant_webhooks::PAYMENT_CONFIRMED,
        &payload,
        fast_retries(2),
    )
    .await
    .unwrap();
    assert_eq!(first.len(), 1);
    assert!(second.is_empty(), "the same payment must have one delivery row");
    assert_eq!(wait_for_delivery(&state.db, first[0]).await.0, "delivered");
    assert_eq!(received.lock().unwrap().len(), 1);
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

/// #1647: uniqueness on `merchant_webhooks` is (merchant_id, url), so two
/// different merchants registering the same URL both succeed. Independent
/// merchants must not be able to block each other's endpoint registration.
#[tokio::test]
async fn two_merchants_can_register_the_same_url() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token_a, _) = ensure_merchant(&app, "webhook_shared_a").await;
    let (token_b, _) = ensure_merchant(&app, "webhook_shared_b").await;
    let url = format!("https://shared.example.com/hook/{}", uuid::Uuid::new_v4());

    let (status, first) = send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token_a),
        Some(json!({ "url": url })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "first merchant register failed: {first}");

    let (status, second) = send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token_b),
        Some(json!({ "url": url })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "second merchant registering the same URL must not conflict: {second}"
    );
    assert_ne!(
        first["id"], second["id"],
        "each merchant keeps its own webhook row"
    );
    assert_ne!(first["merchant_id"], second["merchant_id"]);

    // The same merchant repeating its own URL still conflicts.
    let (status, json) = send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token_a),
        Some(json!({ "url": url })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "per-merchant duplicate must still conflict: {json}"
    );
}

/// #1447 / #1649: a retry persisted to `webhook_retry_queue` before a restart
/// is completed by draining the queue afterwards — nothing is lost when the
/// process that owed the retry is gone.
#[tokio::test]
async fn queued_retries_survive_a_simulated_process_restart() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "webhook_queue_restart").await;
    let merchant_id: uuid::Uuid = merchant_id.parse().unwrap();
    let (url, received) = receiver(0).await;
    send(
        app.clone(),
        "POST",
        "/webhooks",
        Some(&token),
        Some(json!({ "url": url })),
    )
    .await;

    // The state a crashed process leaves behind: one pending delivery whose
    // retry was queued (attempt 1 done, attempt 2 due now).
    let delivery_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO webhook_deliveries (webhook_id, event_type, payload, status, attempts)
         SELECT id, 'payment.confirmed', '{\"type\":\"payment.confirmed\"}', 'pending', 1
           FROM merchant_webhooks WHERE merchant_id = $1
         RETURNING id",
    )
    .bind(merchant_id)
    .fetch_one(&state.db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO webhook_retry_queue (webhook_id, delivery_id, event_type, payload, attempt, next_retry_at)
         SELECT webhook_id, $1, event_type, payload, 1, now() - interval '1 second'
           FROM webhook_deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .execute(&state.db)
    .await
    .unwrap();

    // The "new process" drains the queue — this is what the background
    // worker spawned at startup does.
    let attempted = merchant_webhooks::drain_retry_queue(
        &state.db,
        &reqwest::Client::new(),
        state.webhook_secret.as_str(),
        fast_retries(3),
        10,
    )
    .await
    .unwrap();
    assert_eq!(attempted, 1, "exactly one queued retry should be drained");

    let (status, attempts): (String, i32) =
        sqlx::query_as("SELECT status, attempts FROM webhook_deliveries WHERE id = $1")
            .bind(delivery_id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(status, "delivered");
    assert_eq!(attempts, 2, "the queued second attempt is recorded");

    let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM webhook_retry_queue")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(queued, 0, "resolved retries leave the queue");

    assert_eq!(received.lock().unwrap().len(), 1, "the event was delivered");

    let attempted_again = merchant_webhooks::drain_retry_queue(
        &state.db,
        &reqwest::Client::new(),
        state.webhook_secret.as_str(),
        fast_retries(3),
        10,
    )
    .await
    .unwrap();
    assert_eq!(attempted_again, 0, "an empty queue drains nothing");
    assert_eq!(received.lock().unwrap().len(), 1, "no duplicate delivery");
}

// ---------------------------------------------------------------------------
// Webhook health: `unhealthy_webhooks` and `GET /admin/webhooks/health` (#1590)
// ---------------------------------------------------------------------------

const THRESHOLD: usize = merchant_webhooks::UNHEALTHY_FAILURE_THRESHOLD as usize;

/// Registers a fresh webhook (unique URL, so results from earlier runs can't
/// leak in) for the merchant and records `history` as its deliveries, oldest
/// first, one minute apart. Returns the webhook URL.
async fn webhook_with_history(db: &sqlx::PgPool, merchant_id: &str, history: &[&str]) -> String {
    let url = format!(
        "https://hooks.example.com/{}",
        uuid::Uuid::new_v4().simple()
    );
    let webhook_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO merchant_webhooks (merchant_id, url) VALUES ($1::uuid, $2) RETURNING id",
    )
    .bind(merchant_id)
    .bind(&url)
    .fetch_one(db)
    .await
    .expect("insert webhook");

    let n = history.len() as i32;
    for (i, status) in history.iter().enumerate() {
        sqlx::query(
            "INSERT INTO webhook_deliveries
               (webhook_id, event_type, payload, status, attempts, created_at, updated_at)
             VALUES ($1, 'payment.confirmed', '{}', $2, 1,
                     now() - make_interval(mins => $3), now() - make_interval(mins => $3))",
        )
        .bind(webhook_id)
        .bind(*status)
        .bind(n - i as i32)
        .execute(db)
        .await
        .expect("insert delivery");
    }
    url
}

fn failures(n: usize) -> Vec<&'static str> {
    vec!["failed"; n]
}

/// The four health scenarios from #1590, each on its own fresh webhook.
struct HealthFixture {
    at_threshold: String,
    below_threshold: String,
    no_deliveries: String,
    recovered: String,
}

async fn health_fixture(db: &sqlx::PgPool, app: &axum::Router, seed: &str) -> HealthFixture {
    let (_, merchant_id) = ensure_merchant(app, seed).await;
    let mut recovered = failures(THRESHOLD);
    recovered.push("delivered");
    HealthFixture {
        at_threshold: webhook_with_history(db, &merchant_id, &failures(THRESHOLD)).await,
        below_threshold: webhook_with_history(db, &merchant_id, &failures(THRESHOLD - 1)).await,
        no_deliveries: webhook_with_history(db, &merchant_id, &[]).await,
        recovered: webhook_with_history(db, &merchant_id, &recovered).await,
    }
}

async fn unhealthy_urls(db: &sqlx::PgPool, threshold: Option<i64>) -> Vec<String> {
    merchant_webhooks::unhealthy_webhooks(db, threshold)
        .await
        .expect("unhealthy_webhooks")
        .into_iter()
        .map(|w| w.url)
        .collect()
}

#[tokio::test]
async fn webhook_with_exactly_threshold_failures_is_unhealthy() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let f = health_fixture(&state.db, &app, "webhook_health_at_threshold").await;

    let rows = merchant_webhooks::unhealthy_webhooks(&state.db, None)
        .await
        .unwrap();
    let row = rows
        .iter()
        .find(|w| w.url == f.at_threshold)
        .expect("a webhook with exactly THRESHOLD consecutive failures must be reported");
    assert_eq!(row.consecutive_failures, THRESHOLD as i64);
}

#[tokio::test]
async fn webhook_one_failure_short_of_threshold_is_healthy() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let f = health_fixture(&state.db, &app, "webhook_health_below_threshold").await;

    let urls = unhealthy_urls(&state.db, None).await;
    assert!(
        !urls.contains(&f.below_threshold),
        "THRESHOLD - 1 failures must not be reported"
    );
}

#[tokio::test]
async fn webhook_with_no_deliveries_is_healthy() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let f = health_fixture(&state.db, &app, "webhook_health_no_deliveries").await;

    let urls = unhealthy_urls(&state.db, None).await;
    assert!(
        !urls.contains(&f.no_deliveries),
        "a webhook with no deliveries must not be reported"
    );
}

#[tokio::test]
async fn webhook_whose_latest_delivery_succeeded_is_healthy() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let f = health_fixture(&state.db, &app, "webhook_health_recovered").await;

    let urls = unhealthy_urls(&state.db, None).await;
    assert!(
        !urls.contains(&f.recovered),
        "a webhook whose most recent delivery succeeded must not be reported"
    );
}

#[tokio::test]
async fn unhealthy_webhooks_honours_threshold_override() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let f = health_fixture(&state.db, &app, "webhook_health_override").await;

    // Lowering the threshold by one pulls in the THRESHOLD - 1 webhook.
    let urls = unhealthy_urls(&state.db, Some(THRESHOLD as i64 - 1)).await;
    assert!(urls.contains(&f.at_threshold));
    assert!(urls.contains(&f.below_threshold));
    assert!(!urls.contains(&f.no_deliveries));
    assert!(!urls.contains(&f.recovered));

    // Raising it above the run length excludes everything here.
    let urls = unhealthy_urls(&state.db, Some(THRESHOLD as i64 + 1)).await;
    assert!(!urls.contains(&f.at_threshold));
    assert!(!urls.contains(&f.below_threshold));
}

/// Logs in as an admin through the real login + OTP flow (the `is_admin`
/// claim is only baked into tokens issued after the flag is set).
async fn admin_token(app: &axum::Router, db: &sqlx::PgPool) -> String {
    let (_, merchant_id) = ensure_merchant(app, "webhook_health_admin").await;
    let (email, phone): (String, String) = sqlx::query_as(
        "UPDATE users SET is_admin = true, admin_role = 'super_admin'
          WHERE id = (SELECT user_id FROM merchants WHERE id = $1::uuid)
          RETURNING email, phone_number",
    )
    .bind(&merchant_id)
    .fetch_one(db)
    .await
    .unwrap();

    let (status, challenge) = send(
        app.clone(),
        "POST",
        "/login",
        None,
        Some(json!({ "email": email, "password": "Password123!" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin login failed: {challenge}");
    let code = common::extract_otp_code(
        &aframp::otp::mock::last_message_for(&phone).expect("login should send an OTP"),
    );
    let (status, verified) = send(
        app.clone(),
        "POST",
        "/verify-otp",
        None,
        Some(json!({ "challenge_id": challenge["challenge_id"], "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin verify-otp failed: {verified}");
    verified["token"].as_str().unwrap().to_string()
}

fn urls_in(body: &serde_json::Value) -> Vec<String> {
    body.as_array()
        .unwrap_or_else(|| panic!("expected an array: {body}"))
        .iter()
        .map(|row| row["url"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn admin_webhooks_health_uses_default_threshold() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let f = health_fixture(&state.db, &app, "webhook_health_admin_default").await;
    let token = admin_token(&app, &state.db).await;

    let (status, body) = send(app, "GET", "/admin/webhooks/health", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let urls = urls_in(&body);
    assert!(urls.contains(&f.at_threshold), "{body}");
    assert!(!urls.contains(&f.below_threshold), "{body}");
    assert!(!urls.contains(&f.no_deliveries), "{body}");
    assert!(!urls.contains(&f.recovered), "{body}");

    let row = body
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["url"] == f.at_threshold.as_str())
        .unwrap();
    assert_eq!(row["consecutive_failures"].as_i64(), Some(THRESHOLD as i64));
    assert!(row["last_failure_at"].is_string(), "{row}");
}

#[tokio::test]
async fn admin_webhooks_health_accepts_threshold_parameter() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let f = health_fixture(&state.db, &app, "webhook_health_admin_param").await;
    let token = admin_token(&app, &state.db).await;

    let uri = format!("/admin/webhooks/health?threshold={}", THRESHOLD - 1);
    let (status, body) = send(app.clone(), "GET", &uri, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let urls = urls_in(&body);
    assert!(urls.contains(&f.at_threshold), "{body}");
    assert!(urls.contains(&f.below_threshold), "{body}");
    assert!(!urls.contains(&f.no_deliveries), "{body}");
    assert!(!urls.contains(&f.recovered), "{body}");

    let (status, body) = send(
        app,
        "GET",
        "/admin/webhooks/health?threshold=0",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "INVALID_PARAMETERS");
}
