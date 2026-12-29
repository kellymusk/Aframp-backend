//! Integration tests for the admin audit log (issue #1267).
//!
//! These tests pin the contract described in
//! `docs/proposals/1267-admin-audit-log.md`:
//!
//! - Every admin endpoint call inserts exactly one row into `admin_audit_log`.
//! - The row carries the correct `admin_user_id` and `action`.
//! - Non-admin requests do not insert rows.
//! - The admin endpoint itself still returns the correct status code
//!   (the audit insert must not break the response).
//! - Failed logins are recorded with the targeted account, reason and are
//!   listed by `GET /admin/audit-log` (#1608).

mod common;

use axum::http::StatusCode;
use serde_json::json;
use sqlx::PgPool;

async fn app_and_db() -> (axum::Router, PgPool) {
    let state = common::state().await;
    let db = state.db.clone();
    (aframp::router(state), db)
}

/// Counts rows in `admin_audit_log` for a given `admin_user_id`.
async fn audit_rows_for_admin(db: &PgPool, admin_user_id: &str) -> i64 {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM admin_audit_log WHERE admin_user_id = $1::uuid")
            .bind(admin_user_id)
            .fetch_one(db)
            .await
            .expect("count audit rows");
    count
}

/// Returns the most recent audit row for a given `admin_user_id` as
/// `(action, resource_type, ip_address)`, or `None` when there are none.
async fn latest_audit_row(
    db: &PgPool,
    admin_user_id: &str,
) -> Option<(String, Option<String>, Option<String>)> {
    sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
        "SELECT action, resource_type, ip_address \
         FROM admin_audit_log \
         WHERE admin_user_id = $1::uuid \
         ORDER BY created_at DESC \
         LIMIT 1",
    )
    .bind(admin_user_id)
    .fetch_optional(db)
    .await
    .expect("fetch latest audit row")
}

/// Promotes an existing merchant's user to admin in the DB, then re-logs-in
/// through the OTP flow to obtain a token that has `is_admin = true`.
async fn promote_to_admin(app: &axum::Router, db: &PgPool, seed: &str) -> (String, String) {
    let (_, merchant_id) = common::ensure_merchant(app, seed).await;

    let (email, phone): (String, String) = sqlx::query_as(
        "UPDATE users SET is_admin = true \
          WHERE id = (SELECT user_id FROM merchants WHERE id = $1::uuid) \
          RETURNING email, phone_number",
    )
    .bind(&merchant_id)
    .fetch_one(db)
    .await
    .unwrap();

    // Re-login to get a token that carries is_admin = true.
    let (status, challenge) = common::send(
        app.clone(),
        "POST",
        "/login",
        None,
        Some(json!({ "email": email, "password": "Password123!" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "login failed: {challenge}");
    let challenge_id = challenge["challenge_id"].as_str().unwrap().to_string();

    let message =
        aframp::otp::mock::last_message_for(&phone).expect("mock otp should have a message");
    let code = common::extract_otp_code(&message);

    let (status, body) = common::send(
        app.clone(),
        "POST",
        "/verify-otp",
        None,
        Some(json!({ "challenge_id": challenge_id, "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "verify-otp failed: {body}");

    let token = body["token"].as_str().unwrap().to_string();
    let user_id: String = sqlx::query_scalar("SELECT id::text FROM users WHERE email = $1")
        .bind(&email)
        .fetch_one(db)
        .await
        .unwrap();

    (token, user_id)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// An admin calling GET /admin/overview inserts one audit row.
#[tokio::test]
async fn admin_overview_inserts_audit_row() {
    let (app, db) = app_and_db().await;
    let (admin_token, admin_user_id) = promote_to_admin(&app, &db, "audit_overview").await;

    let before = audit_rows_for_admin(&db, &admin_user_id).await;

    let (status, body) =
        common::send(app, "GET", "/admin/overview", Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "overview failed: {body}");

    let after = audit_rows_for_admin(&db, &admin_user_id).await;
    assert_eq!(
        after,
        before + 1,
        "expected exactly one new audit row after GET /admin/overview: before={before}, after={after}"
    );
}

/// An admin calling GET /admin/users inserts an audit row with the correct action.
#[tokio::test]
async fn admin_users_inserts_audit_row_with_action() {
    let (app, db) = app_and_db().await;
    let (admin_token, admin_user_id) = promote_to_admin(&app, &db, "audit_users").await;

    let (status, body) = common::send(app, "GET", "/admin/users", Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "users list failed: {body}");

    let (action, resource_type, _ip) = latest_audit_row(&db, &admin_user_id)
        .await
        .expect("an audit row");
    assert_eq!(action, "GET /admin/users", "unexpected action: {action}");
    assert_eq!(
        resource_type.as_deref(),
        Some("users"),
        "resource_type should be 'users': {resource_type:?}"
    );
}

/// An admin calling multiple endpoints inserts one row per call.
#[tokio::test]
async fn admin_multiple_calls_insert_multiple_rows() {
    let (app, db) = app_and_db().await;
    let (admin_token, admin_user_id) = promote_to_admin(&app, &db, "audit_multi").await;

    let before = audit_rows_for_admin(&db, &admin_user_id).await;

    let endpoints = ["/admin/overview", "/admin/merchants", "/admin/wallets"];
    for path in &endpoints {
        let (status, _) = common::send(app.clone(), "GET", path, Some(&admin_token), None).await;
        assert_eq!(status, StatusCode::OK, "call to {path} failed");
    }

    let after = audit_rows_for_admin(&db, &admin_user_id).await;
    assert_eq!(
        after,
        before + endpoints.len() as i64,
        "expected {} new audit rows, got {} (before={before}, after={after})",
        endpoints.len(),
        after - before
    );
}

/// A non-admin user calling an admin endpoint gets 403 and NO audit row is
/// inserted (the audit only fires for successful admin authentication).
#[tokio::test]
async fn non_admin_call_does_not_insert_audit_row() {
    let (app, db) = app_and_db().await;

    // Create a regular (non-admin) merchant.
    let (user_token, merchant_id) = common::ensure_merchant(&app, "audit_nonadmin").await;

    // Resolve the user_id behind this merchant.
    let user_id: String =
        sqlx::query_scalar("SELECT user_id::text FROM merchants WHERE id = $1::uuid")
            .bind(&merchant_id)
            .fetch_one(&db)
            .await
            .unwrap();

    let before = audit_rows_for_admin(&db, &user_id).await;

    let (status, _) = common::send(app, "GET", "/admin/overview", Some(&user_token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "expected 403 for non-admin");

    let after = audit_rows_for_admin(&db, &user_id).await;
    assert_eq!(
        after, before,
        "no audit row should be inserted for a rejected non-admin request"
    );
}

/// An unauthenticated call to an admin endpoint gets 401; the extractor
/// rejects it before the audit write, so no row can be attributed to it.
#[tokio::test]
async fn unauthenticated_call_is_rejected_before_auditing() {
    let (app, _db) = app_and_db().await;
    let (status, _) = common::send(app, "GET", "/admin/overview", None, None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "expected 401 for no token"
    );
}

/// #1455 — suspend/unsuspend record audit rows naming the merchant and actor.
#[tokio::test]
async fn suspend_and_unsuspend_merchant_insert_audit_rows() {
    let (app, db) = app_and_db().await;
    let (admin_token, admin_user_id) = promote_to_admin(&app, &db, "audit_suspend_admin").await;
    let (_, merchant_id) = common::ensure_merchant(&app, "audit_suspend_target").await;

    for verb in ["suspend", "unsuspend"] {
        let path = format!("/admin/merchants/{merchant_id}/{verb}");
        let (status, body) =
            common::send(app.clone(), "POST", &path, Some(&admin_token), None).await;
        assert_eq!(status, StatusCode::OK, "{verb} failed: {body}");

        let (actor, action, resource_id): (String, String, Option<String>) = sqlx::query_as(
            "SELECT admin_user_id::text, action, resource_id::text FROM admin_audit_log \
             WHERE admin_user_id = $1::uuid ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&admin_user_id)
        .fetch_one(&db)
        .await
        .expect("audit row");
        assert_eq!(actor, admin_user_id);
        assert_eq!(action, format!("POST {path}"));
        assert_eq!(resource_id.as_deref(), Some(merchant_id.as_str()));
    }
}

/// #1608 — a wrong password is recorded as a `failed_login` row naming the
/// targeted account and the reason, without changing the 401 the caller gets.
#[tokio::test]
async fn wrong_password_login_inserts_failed_login_row() {
    let (app, db) = app_and_db().await;
    let (_, merchant_id) = common::ensure_merchant(&app, "audit_failed_login").await;
    let (user_id, email): (String, String) = sqlx::query_as(
        "SELECT id::text, email FROM users \
          WHERE id = (SELECT user_id FROM merchants WHERE id = $1::uuid)",
    )
    .bind(&merchant_id)
    .fetch_one(&db)
    .await
    .unwrap();

    let (status, _) = common::send(
        app,
        "POST",
        "/login",
        None,
        Some(json!({ "email": email, "password": "Definitely-Wrong-1!" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (admin_user_id, resource_type, reason): (Option<String>, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT admin_user_id::text, resource_type, reason FROM admin_audit_log \
              WHERE action = 'failed_login' AND resource_id = $1::uuid \
              ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&user_id)
        .fetch_one(&db)
        .await
        .expect("a failed_login audit row for the targeted account");
    assert_eq!(admin_user_id, None, "a failed login has no acting admin");
    assert_eq!(resource_type.as_deref(), Some("users"));
    assert_eq!(reason.as_deref(), Some("wrong_password"));
}

/// #1608 — an unknown email is recorded too, with no account attached.
#[tokio::test]
async fn unknown_email_login_inserts_failed_login_row_without_a_user() {
    let (app, db) = app_and_db().await;
    let count = |db: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM admin_audit_log \
              WHERE action = 'failed_login' AND reason = 'unknown_email' AND resource_id IS NULL",
        )
        .fetch_one(&db)
        .await
        .unwrap()
    };
    let before = count(db.clone()).await;

    let (status, _) = common::send(
        app,
        "POST",
        "/login",
        None,
        Some(json!({ "email": "nobody-1608@example.com", "password": "Whatever-123!" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Other tests may fail logins concurrently, so only growth is asserted.
    assert!(count(db).await > before, "expected a new unknown_email row");
}

/// #1608 — `GET /admin/audit-log` lists failed logins, filtered by action.
#[tokio::test]
async fn admin_audit_log_endpoint_lists_failed_logins() {
    let (app, db) = app_and_db().await;
    let (admin_token, _) = promote_to_admin(&app, &db, "audit_list_admin").await;
    let (_, merchant_id) = common::ensure_merchant(&app, "audit_list_target").await;
    let (user_id, email): (String, String) = sqlx::query_as(
        "SELECT id::text, email FROM users \
          WHERE id = (SELECT user_id FROM merchants WHERE id = $1::uuid)",
    )
    .bind(&merchant_id)
    .fetch_one(&db)
    .await
    .unwrap();

    let (status, _) = common::send(
        app.clone(),
        "POST",
        "/login",
        None,
        Some(json!({ "email": email, "password": "Definitely-Wrong-1!" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = common::send(
        app.clone(),
        "GET",
        "/admin/audit-log?action=failed_login&limit=500",
        Some(&admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "audit-log failed: {body}");
    let rows = body["data"].as_array().expect("data array");
    assert!(
        rows.iter().all(|r| r["action"] == "failed_login"),
        "the action filter must only return failed_login rows"
    );
    let row = rows
        .iter()
        .find(|r| r["resource_id"] == user_id.as_str())
        .expect("the failed login for the targeted account is listed");
    assert_eq!(row["reason"], "wrong_password");
    assert!(row["created_at"].is_string());

    // Not an admin: no access.
    let (user_token, _) = common::ensure_merchant(&app, "audit_list_nonadmin").await;
    let (status, _) =
        common::send(app, "GET", "/admin/audit-log", Some(&user_token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
