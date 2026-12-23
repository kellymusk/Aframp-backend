mod common;

use aframp::blockchain::stellar::DetectedDeposit;
use aframp::blockchain::worker::poll_once;
use axum::http::StatusCode;
use serde_json::json;

use common::{
    ensure_merchant, send, send_with_headers, send_with_response_headers, state,
    MockBlockchainListener,
};

async fn create_wallet(app: &axum::Router, token: &str) {
    let (status, json) = send(
        app.clone(),
        "POST",
        "/wallet/create",
        Some(token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wallet create failed: {json}");
}

#[tokio::test]
async fn payment_request_requires_wallet() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_no_wallet").await;

    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "expected rejection: {json}"
    );
    assert_eq!(
        json["error"],
        "create a wallet before generating payment requests"
    );
}

#[tokio::test]
async fn payment_request_create_and_fetch_publicly() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "pr_create").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    assert_eq!(created["status"], "pending");
    assert_eq!(
        created["asset"], "XLM",
        "default asset should be XLM, not cNGN"
    );
    assert_eq!(created["merchant_id"], merchant_id);
    assert!(created["memo"].as_str().unwrap().len() >= 8);
    let sep7 = created["sep7_uri"]
        .as_str()
        .expect("XLM requests should have a sep7_uri");
    assert!(sep7.starts_with("web+stellar:pay?destination="));
    assert!(sep7.contains(&format!("memo={}", created["memo"].as_str().unwrap())));

    // Fetch with NO auth token — this must be publicly readable so a
    // customer's wallet app can look it up before paying.
    let id = created["id"].as_str().unwrap();
    let (status, fetched) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "public fetch failed: {fetched}");
    assert_eq!(fetched["id"], created["id"]);
    assert_eq!(fetched["status"], "pending");
}

#[tokio::test]
async fn payment_request_cngn_has_no_sep7_uri_yet() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_cngn").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000, "asset": "cNGN" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    assert_eq!(created["asset"], "cNGN");
    assert!(
        created["sep7_uri"].is_null(),
        "without CNGNX_ISSUER_ADDRESS no cNGN QR should be generated"
    );
}

#[tokio::test]
async fn payment_request_cngn_has_sep7_uri_with_configured_issuer() {
    let mut state = state().await;
    let issuer = "GAAQEAYEAUDAOCAJBIFQYDIOB4IBCEQTCQKRMFYYDENBWHA5DYPSABOV";
    state.cngn_issuer = Some(std::sync::Arc::new(issuer.to_string()));
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_cngn_issuer").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 25_000_000, "asset": "cNGN" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let sep7 = created["sep7_uri"]
        .as_str()
        .expect("cNGN requests should have a sep7_uri once the issuer is configured");
    assert!(sep7.starts_with("web+stellar:pay?destination=G"), "{sep7}");
    assert!(sep7.contains("&amount=2.5000000"), "{sep7}");
    assert!(
        sep7.contains(&format!("&asset_code=cNGN&asset_issuer={issuer}")),
        "{sep7}"
    );
    assert!(
        sep7.contains(&format!("&memo={}", created["memo"].as_str().unwrap())),
        "{sep7}"
    );

    // The public fetch path builds the same URI.
    let id = created["id"].as_str().unwrap();
    let (status, fetched) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "public fetch failed: {fetched}");
    assert_eq!(fetched["sep7_uri"], created["sep7_uri"]);
}

#[tokio::test]
async fn payment_request_reports_expired_past_its_expiry() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_expiry").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 5_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id = created["id"].as_str().unwrap();

    // Force it into the past directly — no need to actually wait.
    sqlx::query(
        "UPDATE payment_requests SET expires_at = now() - interval '1 minute' WHERE id = $1::uuid",
    )
    .bind(id)
    .execute(&state.db)
    .await
    .unwrap();

    let (status, fetched) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fetched["status"], "expired",
        "past-expiry pending row should report as expired"
    );
}

#[tokio::test]
async fn payment_request_list_is_scoped_to_the_authenticated_merchant() {
    let state = state().await;
    let app = aframp::router(state.clone());

    let (token_a, _) = ensure_merchant(&app, "pr_list_a").await;
    create_wallet(&app, &token_a).await;
    let (token_b, _) = ensure_merchant(&app, "pr_list_b").await;
    create_wallet(&app, &token_b).await;

    for amount in [10_000_000, 20_000_000] {
        let (status, json) = send(
            app.clone(),
            "POST",
            "/payment-requests",
            Some(&token_a),
            Some(json!({ "amount_stroops": amount })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "create failed: {json}");
    }
    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token_b),
        Some(json!({ "amount_stroops": 99_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {json}");

    let (status, list_a) = send(
        app.clone(),
        "GET",
        "/payment-requests",
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list failed: {list_a}");
    let rows = list_a["data"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        2,
        "merchant A should see only their own two requests"
    );
    // Newest first.
    assert_eq!(rows[0]["amount_stroops"], 20_000_000);
    assert_eq!(rows[1]["amount_stroops"], 10_000_000);
    assert!(
        rows.iter().all(|r| r["sep7_uri"].is_string()),
        "listed XLM requests should each carry a scannable URI"
    );

    let (status, list_b) = send(
        app.clone(),
        "GET",
        "/payment-requests",
        Some(&token_b),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows_b = list_b["data"].as_array().unwrap();
    assert_eq!(
        rows_b.len(),
        1,
        "merchant B must not see merchant A's requests"
    );
    assert_eq!(rows_b[0]["amount_stroops"], 99_000_000);
}

#[tokio::test]
async fn payment_request_list_requires_auth() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (status, _) = send(app.clone(), "GET", "/payment-requests", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn payment_request_marked_paid_on_memo_correlated_deposit() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_paid").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 25_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id: uuid::Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let memo = created["memo"].as_str().unwrap();

    // Simulates exactly what blockchain::worker::process_deposit does once it
    // detects a deposit whose memo matches a pending request — without needing
    // a real signed Stellar transaction (that's a separate, unbuilt capability;
    // see PRD's "Stellar transaction creation" row).
    let wallet_id: uuid::Uuid =
        sqlx::query_scalar("SELECT wallet_id FROM payment_requests WHERE id = $1")
            .bind(id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    let pending = aframp::services::payment_requests::find_pending_by_wallet_and_memo(
        &state.db, wallet_id, memo,
    )
    .await
    .unwrap();
    assert!(
        pending.is_some(),
        "should find the pending request by wallet_id + memo"
    );

    let fake_payment_id = uuid::Uuid::new_v4();
    // A real payments row is required by the FK — insert one directly, standing
    // in for what payments::record_deposit would have created from a real
    // detected deposit.
    sqlx::query(
        "INSERT INTO payments (id, merchant_id, wallet_id, wallet_address, tx_hash, amount_stroops, asset, network, status)
         VALUES ($1, $2, $3, 'PLACEHOLDER', $4, 25000000, 'XLM', 'stellar', 'confirmed')",
    )
    .bind(fake_payment_id)
    .bind(created["merchant_id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap())
    .bind(wallet_id)
    .bind(format!("test_tx_{memo}"))
    .execute(&state.db)
    .await
    .unwrap();

    aframp::services::payment_requests::mark_paid(&state.db, id, fake_payment_id)
        .await
        .unwrap();

    let (status, fetched) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["status"], "paid");
}

#[tokio::test]
async fn expired_payment_request_is_not_matched_by_deposit_memo() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_expired_deposit").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 25_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id: uuid::Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let memo = created["memo"].as_str().unwrap();

    sqlx::query(
        "UPDATE payment_requests SET expires_at = now() - interval '1 minute' WHERE id = $1",
    )
    .bind(id)
    .execute(&state.db)
    .await
    .unwrap();

    // This is the lookup blockchain::worker::process_deposit uses to decide
    // which request a memo-matched deposit pays — an expired one must not match.
    let wallet_id: uuid::Uuid =
        sqlx::query_scalar("SELECT wallet_id FROM payment_requests WHERE id = $1")
            .bind(id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    let pending = aframp::services::payment_requests::find_pending_by_wallet_and_memo(
        &state.db, wallet_id, memo,
    )
    .await
    .unwrap();
    assert!(
        pending.is_none(),
        "an expired request must not be matched to a deposit"
    );

    let (status, fetched) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["status"], "expired");
}

#[tokio::test]
async fn amount_stroops_rejects_float_string_and_negative() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_memo_batch").await;
    create_wallet(&app, &token).await;

    let mut memos = std::collections::HashSet::new();
    for _ in 0..50 {
        let (status, created) = send(
            app.clone(),
            "POST",
            "/payment-requests",
            Some(&token),
            Some(json!({ "amount_stroops": 10_000_000 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "create failed: {created}");
        let memo = created["memo"].as_str().unwrap().to_string();
        assert_eq!(memo.len(), 28, "memo must fit Stellar's 28-byte MEMO_TEXT");
        assert!(memos.insert(memo), "memo repeated within one wallet");
    }
    let (token, _) = ensure_merchant(&app, "pr_amount_types").await;
    create_wallet(&app, &token).await;

    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 2.5 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "float should be 400: {json}"
    );
    assert_eq!(json["code"], "INVALID_PARAMETERS");
    assert_eq!(json["field"], "amount_stroops");
    assert!(
        json["error"].as_str().unwrap().contains("integer"),
        "error should mention integer: {json}"
    );

    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": "10000000" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "string should be 400: {json}"
    );
    assert_eq!(json["code"], "INVALID_PARAMETERS");
    assert_eq!(json["field"], "amount_stroops");

    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": -1 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "negative should be 400: {json}"
    );
    assert_eq!(json["code"], "INVALID_AMOUNT");
}

#[tokio::test]
async fn status_endpoint_reports_pending_expired_and_paid() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_status_poll").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 15_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id = created["id"].as_str().unwrap();

    let (status, body, headers) = send_with_response_headers(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}/status"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "status poll failed: {body}");
    assert_eq!(body["status"], "pending");
    assert!(body.get("paid_at").is_none() || body["paid_at"].is_null());
    let cache = headers
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        cache.contains("public"),
        "status response should be publicly cacheable, got {cache:?}"
    );
    assert!(
        cache.contains("max-age=5"),
        "expected short Cache-Control TTL, got {cache:?}"
    );

    sqlx::query(
        "UPDATE payment_requests SET expires_at = now() - interval '1 minute' WHERE id = $1::uuid",
    )
    .bind(id)
    .execute(&state.db)
    .await
    .unwrap();

    let (status, body) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}/status"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "expired");

    // Reset expiry and mark paid (same pattern as the full-object paid test).
    sqlx::query("UPDATE payment_requests SET expires_at = now() + interval '15 minutes' WHERE id = $1::uuid")
        .bind(id)
        .execute(&state.db)
        .await
        .unwrap();

    let id_uuid: uuid::Uuid = id.parse().unwrap();
    let wallet_id: uuid::Uuid =
        sqlx::query_scalar("SELECT wallet_id FROM payment_requests WHERE id = $1")
            .bind(id_uuid)
            .fetch_one(&state.db)
            .await
            .unwrap();
    let fake_payment_id = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO payments (id, merchant_id, wallet_id, wallet_address, tx_hash, amount_stroops, asset, network, status)
         VALUES ($1, $2, $3, 'PLACEHOLDER', $4, 15000000, 'XLM', 'stellar', 'confirmed')",
    )
    .bind(fake_payment_id)
    .bind(created["merchant_id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap())
    .bind(wallet_id)
    .bind(format!("status_tx_{id}"))
    .execute(&state.db)
    .await
    .unwrap();

    aframp::services::payment_requests::mark_paid(&state.db, id_uuid, fake_payment_id)
        .await
        .unwrap();

    let (status, body) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}/status"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "paid");
    assert!(
        body["paid_at"].as_str().is_some(),
        "paid_at should be set when status is paid: {body}"
    );
}

/// #1507 — the status endpoint must advertise a short, public cache TTL so
/// CDNs and QR polling clients share the same 5-second freshness window.
#[tokio::test]
async fn status_endpoint_sets_public_cache_control() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_status_cache").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id = created["id"].as_str().unwrap();

    let (status, body, headers) = send_with_response_headers(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}/status"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "status poll failed: {body}");
    let cache = headers
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        cache.contains("public"),
        "status response should be publicly cacheable, got {cache:?}"
    );
    assert!(
        cache.contains("max-age=5"),
        "status response should be cached for 5 seconds, got {cache:?}"
    );
}

#[tokio::test]
async fn status_endpoint_404_for_unknown_id() {
    let state = state().await;
    let app = aframp::router(state);
    let missing = uuid::Uuid::new_v4();
    let (status, json) = send(
        app,
        "GET",
        &format!("/payment-requests/{missing}/status"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json["code"], "PAYMENT_REQUEST_NOT_FOUND");
}

/// Customer-side flow: a browser that scanned the QR code polls
/// `GET /payment-requests/{id}/status` with no credentials at all, and is
/// throttled once it exceeds the per-IP limit.
#[tokio::test]
async fn status_endpoint_unauthenticated_polling_is_rate_limited() {
    // Must match `api::payment_requests::STATUS_POLL_LIMIT`.
    const STATUS_POLL_LIMIT: usize = 60;

    let mut state = state().await;
    // Identify the client by X-Forwarded-For so the test controls its IP.
    state.trust_proxy_headers = true;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_status_rate_limit").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id = created["id"].as_str().unwrap();
    let uri = format!("/payment-requests/{id}/status");

    // A unique IP per run, so other tests sharing the limiter don't interfere.
    let suffix = uuid::Uuid::new_v4().as_u128() as u16;
    let ip = format!("2001:db8::{suffix:x}");
    let headers = [("x-forwarded-for", ip.as_str())];

    for _ in 0..STATUS_POLL_LIMIT {
        let (status, body) =
            send_with_headers(app.clone(), "GET", &uri, None, None, &headers).await;
        assert_eq!(status, StatusCode::OK, "unauthenticated poll failed: {body}");
        assert_eq!(body["status"], "pending");
        assert!(body.get("paid_at").is_none() || body["paid_at"].is_null());
    }

    let (status, body) = send_with_headers(app.clone(), "GET", &uri, None, None, &headers).await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "expected throttling: {body}"
    );
    assert_eq!(body["code"], "TOO_MANY_REQUESTS");
    assert!(body["retry_after_secs"].as_u64().unwrap_or(0) >= 1);

    // Another client is unaffected.
    let other = format!("2001:db8:1::{suffix:x}");
    let (status, _) = send_with_headers(
        app.clone(),
        "GET",
        &uri,
        None,
        None,
        &[("x-forwarded-for", other.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn payment_request_memos_are_unique_and_fit_a_text_memo() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_memo_batch").await;
    create_wallet(&app, &token).await;

    let mut memos = std::collections::HashSet::new();
    for _ in 0..50 {
        let (status, created) = send(
            app.clone(),
            "POST",
            "/payment-requests",
            Some(&token),
            Some(json!({ "amount_stroops": 10_000_000 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "create failed: {created}");
        let memo = created["memo"].as_str().unwrap().to_string();
        assert_eq!(memo.len(), 28, "memo must fit Stellar's 28-byte MEMO_TEXT");
        assert!(memos.insert(memo), "memo repeated within one wallet");
    }
}

#[tokio::test]
async fn payment_request_list_xlm_sep7_uri_is_non_null() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_list_sep7_nonnull").await;
    create_wallet(&app, &token).await;

    // Create two XLM payment requests.
    for amount in [5_000_000i64, 10_000_000i64] {
        let (status, json) = send(
            app.clone(),
            "POST",
            "/payment-requests",
            Some(&token),
            Some(json!({ "amount_stroops": amount })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "create failed: {json}");
    }

    let (status, list) = send(app.clone(), "GET", "/payment-requests", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "list failed: {list}");
    let rows = list["data"]
        .as_array()
        .expect("list response should carry a data array");
    assert!(
        !rows.is_empty(),
        "should have at least one payment request in the list"
    );

    for row in rows {
        assert_eq!(row["asset"], "XLM", "test only creates XLM requests");
        let uri = row["sep7_uri"].as_str().unwrap_or_else(|| {
            panic!(
                "sep7_uri must be non-null for XLM request id={} — \
                 if this is null the list query is missing the wallet JOIN",
                row["id"]
            )
        });
        assert!(
            uri.starts_with("web+stellar:pay?destination="),
            "sep7_uri should be a valid SEP-0007 URI: {uri}"
        );
    }
}

#[tokio::test]
async fn payment_request_list_sep7_uri_matches_get_by_id() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_list_sep7_match").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 15_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id = created["id"].as_str().unwrap();

    // Fetch the single request publicly (as a customer wallet would).
    let (status, by_id) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET by id failed: {by_id}");
    let sep7_by_id = by_id["sep7_uri"]
        .as_str()
        .expect("GET by id should return a sep7_uri for XLM");

    // Fetch via the authenticated list endpoint.
    let (status, list) = send(app.clone(), "GET", "/payment-requests", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "list failed: {list}");
    let rows = list["data"]
        .as_array()
        .expect("list response should carry a data array");

    let list_row = rows
        .iter()
        .find(|r| r["id"] == id)
        .expect("the created request should appear in the list");

    let sep7_in_list = list_row["sep7_uri"]
        .as_str()
        .expect("sep7_uri must be non-null in the list for an XLM request");

    assert_eq!(
        sep7_by_id, sep7_in_list,
        "sep7_uri from GET /payment-requests/{{id}} must match the value in the list \
         — a mismatch means the list query uses a different address or parameters"
    );
}

/// #985 — a merchant can end a pending request early; it then reads `expired`.
#[tokio::test]
async fn payment_request_can_be_expired_by_its_merchant() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_expire").await;
    let (other_token, _) = ensure_merchant(&app, "pr_expire_other").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    let path = format!("/payment-requests/{id}/expire");

    let (status, json) = send(app.clone(), "POST", &path, Some(&other_token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{json}");

    let (status, json) = send(app.clone(), "POST", &path, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["status"], "expired");

    let (status, json) = send(app.clone(), "POST", &path, Some(&token), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "already expired: {json}");
}

/// Creates a wallet for `token` and returns its Stellar address, so a test
/// can build a [`DetectedDeposit`] that targets it.
async fn create_wallet_with_address(app: &axum::Router, token: &str) -> String {
    let (status, wallet) = send(
        app.clone(),
        "POST",
        "/wallet/create",
        Some(token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wallet create failed: {wallet}");
    wallet["address"].as_str().unwrap().to_string()
}

/// End-to-end: create a payment request, feed the worker a synthetic
/// deposit via a mock Horizon listener (no real Stellar node involved),
/// and assert the request is correlated by memo and marked `paid`.
#[tokio::test]
async fn full_qr_payment_flow_marks_request_paid_via_mock_horizon() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "flow_paid").await;
    let address = create_wallet_with_address(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 25_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id = created["id"].as_str().unwrap().to_string();
    let memo = created["memo"].as_str().unwrap().to_string();

    let listener = MockBlockchainListener {
        deposits: vec![DetectedDeposit {
            tx_hash: format!("mock_tx_{memo}"),
            destination: address,
            amount_stroops: 25_000_000,
            asset: "XLM".into(),
            confirmations: 1,
            memo: Some(memo),
        }],
    };
    poll_once(&state.db, &listener)
        .await
        .expect("poll_once failed");

    let (status, fetched) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fetched["status"], "paid",
        "matching deposit should mark the request paid"
    );
}

/// A deposit that under-pays the requested amount should leave the request
/// `partial`, not `paid`.
#[tokio::test]
async fn underpaid_deposit_marks_request_partial() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "flow_partial").await;
    let address = create_wallet_with_address(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 25_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id = created["id"].as_str().unwrap().to_string();
    let memo = created["memo"].as_str().unwrap().to_string();

    let listener = MockBlockchainListener {
        deposits: vec![DetectedDeposit {
            tx_hash: format!("mock_tx_{memo}"),
            destination: address,
            amount_stroops: 10_000_000,
            asset: "XLM".into(),
            confirmations: 1,
            memo: Some(memo),
        }],
    };
    poll_once(&state.db, &listener)
        .await
        .expect("poll_once failed");

    let (status, fetched) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fetched["status"], "partial",
        "underpaid deposit should mark the request partial, not paid"
    );
}

#[tokio::test]
async fn payment_request_zero_amount_is_rejected() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_neg_zero_amount").await;
    create_wallet(&app, &token).await;

    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(serde_json::json!({ "amount_stroops": 0 })),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::BAD_REQUEST,
        "zero amount should be rejected: {json}"
    );
    assert_eq!(
        json["code"], "INVALID_AMOUNT",
        "expected INVALID_AMOUNT code: {json}"
    );
}

#[tokio::test]
async fn payment_request_negative_amount_is_rejected() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_neg_neg_amount").await;
    create_wallet(&app, &token).await;

    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(serde_json::json!({ "amount_stroops": -1 })),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::BAD_REQUEST,
        "negative amount should be rejected: {json}"
    );
    assert_eq!(
        json["code"], "INVALID_AMOUNT",
        "expected INVALID_AMOUNT code: {json}"
    );
}

#[tokio::test]
async fn payment_request_missing_amount_stroops_is_rejected() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_neg_missing_amount").await;
    create_wallet(&app, &token).await;

    // Body with no amount_stroops field at all.
    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(serde_json::json!({})),
    )
    .await;
    assert!(
        status == axum::http::StatusCode::BAD_REQUEST
            || status == axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "missing amount_stroops should be 400 or 422, got {status}: {json}"
    );
}

#[tokio::test]
async fn payment_request_expires_in_secs_too_small_is_rejected() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_neg_expiry_low").await;
    create_wallet(&app, &token).await;

    // 59 is below the 60-second minimum documented in API.md.
    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(serde_json::json!({ "amount_stroops": 10_000_000, "expires_in_secs": 59 })),
    )
    .await;
    // The API documents expires_in_secs as 60–86400. An out-of-range value
    // should be rejected (400) rather than silently clamped, so callers
    // are not misled about the actual expiry they set.
    assert_eq!(
        status,
        axum::http::StatusCode::BAD_REQUEST,
        "expires_in_secs=59 should be rejected (below 60-second minimum): {json}"
    );
}

#[tokio::test]
async fn payment_request_expires_in_secs_too_large_is_rejected() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_neg_expiry_high").await;
    create_wallet(&app, &token).await;

    // 86401 exceeds the 86400-second maximum documented in API.md.
    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(serde_json::json!({ "amount_stroops": 10_000_000, "expires_in_secs": 86401 })),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::BAD_REQUEST,
        "expires_in_secs=86401 should be rejected (above 86400-second maximum): {json}"
    );
}

#[tokio::test]
async fn payment_request_without_wallet_returns_wallet_not_found_error() {
    let state = state().await;
    let app = aframp::router(state.clone());
    // Merchant with no wallet created.
    let (token, _) = ensure_merchant(&app, "pr_neg_no_wallet2").await;

    let (status, json) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(serde_json::json!({ "amount_stroops": 10_000_000 })),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::BAD_REQUEST,
        "no-wallet request should be 400: {json}"
    );
    // The error message must guide the caller toward creating a wallet first.
    let error_msg = json["error"].as_str().unwrap_or("");
    assert!(
        error_msg.contains("wallet"),
        "error should mention wallet: {json}"
    );
}

#[tokio::test]
async fn payment_request_description_round_trips_into_sep7_msg() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_description").await;
    create_wallet(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000, "description": "  Table 5 & co  " })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    assert_eq!(
        created["description"], "Table 5 & co",
        "description is trimmed"
    );
    let uri = created["sep7_uri"].as_str().unwrap();
    assert!(uri.ends_with("&msg=Table%205%20%26%20co"), "{uri}");

    let id = created["id"].as_str().unwrap();
    let (status, fetched, headers) = common::send_with_response_headers(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["description"], "Table 5 & co");
    assert_eq!(headers["cache-control"], "no-cache");

    let (_, _, headers) = common::send_with_response_headers(
        app.clone(),
        "GET",
        "/payment-requests",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(headers["cache-control"], "private, no-cache");
}

#[tokio::test]
async fn payment_request_description_over_140_chars_is_rejected() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_description_long").await;
    create_wallet(&app, &token).await;

    let (status, body) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000, "description": "x".repeat(141) })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["field"], "description");
}

/// #1460 — GET /payment-requests?asset= returns only requests for that asset.
#[tokio::test]
async fn payment_request_list_filters_by_asset() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_asset_filter").await;
    create_wallet(&app, &token).await;

    // Create one XLM and one cNGN payment request under the same merchant.
    let (status, xlm) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000, "asset": "XLM" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "XLM create failed: {xlm}");

    let (status, cngn) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 20_000_000, "asset": "cNGN" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cNGN create failed: {cngn}");

    // Filter to cNGN only — must return exactly the one cNGN request.
    let (status, list) = send(
        app.clone(),
        "GET",
        "/payment-requests?asset=cNGN",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cNGN filter failed: {list}");
    let rows = list["data"].as_array().expect("expected data array");
    assert_eq!(rows.len(), 1, "expected only the cNGN request: {list}");
    assert_eq!(rows[0]["asset"], "cNGN");
    assert_eq!(rows[0]["id"], cngn["id"]);

    // Filter to XLM only — must return exactly the one XLM request.
    let (status, list) = send(
        app.clone(),
        "GET",
        "/payment-requests?asset=XLM",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "XLM filter failed: {list}");
    let rows = list["data"].as_array().expect("expected data array");
    assert_eq!(rows.len(), 1, "expected only the XLM request: {list}");
    assert_eq!(rows[0]["asset"], "XLM");
    assert_eq!(rows[0]["id"], xlm["id"]);

    // No filter — both requests are returned.
    let (status, list) = send(
        app.clone(),
        "GET",
        "/payment-requests",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unfiltered list failed: {list}");
    let rows = list["data"].as_array().expect("expected data array");
    assert_eq!(rows.len(), 2, "expected both requests with no filter: {list}");

    // Unknown asset — empty list, not an error.
    let (status, list) = send(
        app.clone(),
        "GET",
        "/payment-requests?asset=USDC",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unknown asset filter failed: {list}");
    let rows = list["data"].as_array().expect("expected data array");
    assert_eq!(
        rows.len(),
        0,
        "unknown asset should return an empty list, not an error: {list}"
    );
}

/// A deposit whose memo matches a request but in a different asset (XLM
/// sent against a cNGN request) must not mark the request paid.
#[tokio::test]
async fn deposit_in_the_wrong_asset_does_not_pay_the_request() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "flow_wrong_asset").await;
    let address = create_wallet_with_address(&app, &token).await;

    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 25_000_000, "asset": "cNGN" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id = created["id"].as_str().unwrap().to_string();
    let memo = created["memo"].as_str().unwrap().to_string();

    let listener = MockBlockchainListener {
        deposits: vec![DetectedDeposit {
            tx_hash: format!("mock_tx_wrong_asset_{memo}"),
            destination: address,
            amount_stroops: 25_000_000,
            asset: "XLM".into(),
            confirmations: 1,
            memo: Some(memo),
        }],
    };
    poll_once(&state.db, &listener)
        .await
        .expect("poll_once failed");

    let (status, fetched) = send(
        app.clone(),
        "GET",
        &format!("/payment-requests/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fetched["status"], "pending",
        "an XLM deposit must not settle a cNGN request"
    );
}

/// #1453 — QR customers have no session: get, status and qr must be public.
#[tokio::test]
async fn payment_request_public_endpoints_need_no_auth() {
    let app = aframp::router(state().await);
    let (token, _) = ensure_merchant(&app, "pr_public_endpoints").await;
    create_wallet(&app, &token).await;
    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id = created["id"].as_str().unwrap();

    for path in [
        format!("/payment-requests/{id}"),
        format!("/payment-requests/{id}/status"),
    ] {
        let (status, body) = send(app.clone(), "GET", &path, None, None).await;
        assert_eq!(status, StatusCode::OK, "{path} without auth: {body}");
    }

    let req = axum::http::Request::builder()
        .uri(format!("/payment-requests/{id}/qr"))
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = tower::ServiceExt::oneshot(app, req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "image/png");
}

/// #1605: `GET /payment-requests` answers a repeated request carrying the
/// current ETag with `304 Not Modified`, and a mutation invalidates it.
#[tokio::test]
async fn payment_request_list_returns_304_for_matching_etag() {
    let app = aframp::router(state().await);
    let (token, _) = ensure_merchant(&app, "pr_list_etag").await;
    create_wallet(&app, &token).await;
    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(&token),
        Some(json!({ "amount_stroops": 10_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");

    let (status, list, headers) = send_with_response_headers(
        app.clone(),
        "GET",
        "/payment-requests",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list failed: {list}");
    let etag = headers["etag"].to_str().unwrap().to_string();
    assert!(etag.starts_with("W/\""), "list ETag should be weak: {etag}");
    assert_eq!(headers["cache-control"], "private, no-cache");

    let (status, body, headers) = common::send_request_with_response_headers(
        app.clone(),
        "GET",
        "/payment-requests",
        Some(&token),
        None,
        &[("if-none-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED, "expected 304: {body}");
    assert_eq!(headers["etag"].to_str().unwrap(), etag);

    // A different page/filter must not share the ETag.
    let (status, _) = common::send_with_headers(
        app.clone(),
        "GET",
        "/payment-requests?limit=1",
        Some(&token),
        None,
        &[("if-none-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "other params must not 304");

    // Cancelling a request changes the data, so the old ETag no longer matches.
    let id = created["id"].as_str().unwrap();
    let (status, body) = send(
        app.clone(),
        "DELETE",
        &format!("/payment-requests/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cancel failed: {body}");
    let (status, _) = common::send_with_headers(
        app,
        "GET",
        "/payment-requests",
        Some(&token),
        None,
        &[("if-none-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "stale ETag must not 304");
}
