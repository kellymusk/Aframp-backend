mod common;

use axum::http::StatusCode;

use common::{ensure_merchant, send, state};

async fn user_id_for(db: &sqlx::PgPool, merchant_id: &str) -> uuid::Uuid {
    sqlx::query_scalar("SELECT user_id FROM merchants WHERE id = $1::uuid")
        .bind(merchant_id)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn verify_email_token_is_single_use() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (_, merchant_id) = ensure_merchant(&app, "email_verify").await;
    let user_id = user_id_for(&state.db, &merchant_id).await;

    let token = aframp::services::email_verification::issue_token(&state.db, user_id)
        .await
        .unwrap();

    let (status, body) = send(
        app.clone(),
        "GET",
        &format!("/verify-email?token={token}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "verify failed: {body}");
    assert_eq!(body["email_verified"], true);

    let verified: bool = sqlx::query_scalar("SELECT email_verified FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert!(verified);

    let (status, _) = send(
        app.clone(),
        "GET",
        &format!("/verify-email?token={token}"),
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a consumed token must not verify twice"
    );
}

#[tokio::test]
async fn verify_email_rejects_unknown_token() {
    let state = state().await;
    let app = aframp::router(state);
    let (status, _) = send(
        app,
        "GET",
        "/verify-email?token=not-a-real-token",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn resend_email_verification_requires_auth_and_replaces_token() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "email_resend").await;
    let user_id = user_id_for(&state.db, &merchant_id).await;

    let (status, _) = send(app.clone(), "POST", "/verify-email/resend", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let old = aframp::services::email_verification::issue_token(&state.db, user_id)
        .await
        .unwrap();
    let (status, body) = send(
        app.clone(),
        "POST",
        "/verify-email/resend",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resend failed: {body}");

    let (status, _) = send(
        app.clone(),
        "GET",
        &format!("/verify-email?token={old}"),
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "resend must invalidate the previous token"
    );
}

/// #1606 — reusing a link is a clean `400 INVALID_PARAMETERS`, never a 500, and
/// does not disturb the account that the first use verified.
#[tokio::test]
async fn verify_email_link_used_twice_is_a_400_with_an_error_body() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (_, merchant_id) = ensure_merchant(&app, "email_verify_twice").await;
    let user_id = user_id_for(&state.db, &merchant_id).await;

    let token = aframp::services::email_verification::issue_token(&state.db, user_id)
        .await
        .unwrap();
    let uri = format!("/verify-email?token={token}");

    let (status, _) = send(app.clone(), "GET", &uri, None, None).await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send(app.clone(), "GET", &uri, None, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "INVALID_PARAMETERS");
    assert_eq!(body["error"], "invalid or expired email verification token");

    // A third attempt behaves the same: the failure is stable, not a one-off.
    let (status, _) = send(app, "GET", &uri, None, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let verified: bool = sqlx::query_scalar("SELECT email_verified FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert!(verified, "a rejected reuse must not undo the verification");
}

/// #1606 — a link past its 24-hour lifetime is rejected, and rejecting it
/// leaves the account unverified.
#[tokio::test]
async fn verify_email_rejects_an_expired_link() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (_, merchant_id) = ensure_merchant(&app, "email_verify_expired").await;
    let user_id = user_id_for(&state.db, &merchant_id).await;

    let token = aframp::services::email_verification::issue_token(&state.db, user_id)
        .await
        .unwrap();
    // Age the token past its expiry instead of sleeping for 24 hours.
    sqlx::query(
        "UPDATE users SET email_verification_expires_at = now() - interval '1 minute' \
          WHERE id = $1",
    )
    .bind(user_id)
    .execute(&state.db)
    .await
    .unwrap();

    let (status, body) = send(
        app,
        "GET",
        &format!("/verify-email?token={token}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "INVALID_PARAMETERS");

    let verified: bool = sqlx::query_scalar("SELECT email_verified FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert!(!verified, "an expired link must not verify the account");
}

/// #1606 — between signup and verification the account is unverified; issuing
/// a link does not change that, and a fresh link issued after an expired one
/// works.
#[tokio::test]
async fn account_stays_unverified_until_a_live_link_is_used() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (session, merchant_id) = ensure_merchant(&app, "email_verify_state").await;
    let user_id = user_id_for(&state.db, &merchant_id).await;

    let is_verified = || async {
        sqlx::query_scalar::<_, bool>("SELECT email_verified FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&state.db)
            .await
            .unwrap()
    };

    // Signup completed (the helper walks the OTP flow) but the email is not confirmed.
    assert!(!is_verified().await, "a new account starts unverified");

    // Issuing a link is not verifying.
    let stale = aframp::services::email_verification::issue_token(&state.db, user_id)
        .await
        .unwrap();
    assert!(!is_verified().await, "issuing a link must not verify the account");
    sqlx::query(
        "UPDATE users SET email_verification_expires_at = now() - interval '1 minute' WHERE id = $1",
    )
    .bind(user_id)
    .execute(&state.db)
    .await
    .unwrap();

    let (status, _) = send(
        app.clone(),
        "GET",
        &format!("/verify-email?token={stale}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!is_verified().await);

    // Asking for a new link recovers the account.
    let (status, body) = send(
        app.clone(),
        "POST",
        "/verify-email/resend",
        Some(&session),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let fresh = aframp::services::email_verification::issue_token(&state.db, user_id)
        .await
        .unwrap();
    let (status, body) = send(
        app,
        "GET",
        &format!("/verify-email?token={fresh}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(is_verified().await);
}
