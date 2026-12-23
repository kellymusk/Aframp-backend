//! The `/admin/*` JSON routes are guarded only by the `AdminUser` extractor
//! (the `is_admin` JWT claim). These tests pin that guard down across every
//! admin data route, so an accidental change to the extractor — or a new
//! admin route that forgets it — can't silently expose admin data.

mod common;

use axum::http::StatusCode;
use serde_json::json;
use sqlx::PgPool;

use common::{ensure_merchant, extract_otp_code, send, state};

/// Every admin route that returns data. `/admin` itself is the static
/// dashboard shell and is deliberately unauthenticated, so it's excluded.
const ADMIN_DATA_ROUTES: &[&str] = &[
    "/admin/overview",
    "/admin/merchants",
    "/admin/users",
    "/admin/wallets",
    "/admin/transactions",
    "/admin/payments/00000000-0000-0000-0000-000000000000",
    "/admin/withdrawals",
    "/admin/payment-requests",
    "/admin/webhooks/health",
];

/// The subset of [`ADMIN_DATA_ROUTES`] that return lists.
const ADMIN_LIST_ROUTES: &[&str] = &[
    "/admin/merchants",
    "/admin/users",
    "/admin/wallets",
    "/admin/transactions",
    "/admin/withdrawals",
    "/admin/payment-requests",
];

async fn app_and_db() -> (axum::Router, PgPool) {
    let state = state().await;
    let db = state.db.clone();
    (aframp::router(state), db)
}

/// Signs up a merchant, promotes its user to admin directly in the database,
/// then logs in again through the real login + OTP flow — the `is_admin`
/// claim is only baked into tokens issued after the flag is set.
async fn admin_token(app: &axum::Router, db: &PgPool) -> String {
    let (_, merchant_id) = ensure_merchant(app, "admin_guard_admin").await;

    let (email, phone): (String, String) = sqlx::query_as(
        "UPDATE users SET is_admin = true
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

    let code = extract_otp_code(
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
    assert_eq!(
        status,
        StatusCode::OK,
        "admin verify-otp failed: {verified}"
    );
    verified["token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn merchant_token_is_forbidden_on_every_admin_route() {
    let (app, _) = app_and_db().await;
    let (token, _) = ensure_merchant(&app, "admin_guard_merchant").await;

    for path in ADMIN_DATA_ROUTES {
        let (status, json) = send(app.clone(), "GET", path, Some(&token), None).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "merchant must get 403 on GET {path}: {json}"
        );
        assert_eq!(json["code"], "FORBIDDEN", "GET {path}");
        assert!(
            !json.is_array(),
            "GET {path} must not leak rows to a merchant"
        );
    }
}

#[tokio::test]
async fn unauthenticated_request_is_unauthorized_on_every_admin_route() {
    let (app, _) = app_and_db().await;

    for path in ADMIN_DATA_ROUTES {
        let (status, json) = send(app.clone(), "GET", path, None, None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "anonymous must get 401 on GET {path}: {json}"
        );
        assert_eq!(json["code"], "INVALID_CREDENTIALS", "GET {path}");
    }
}

#[tokio::test]
async fn invalid_token_is_unauthorized_on_every_admin_route() {
    let (app, _) = app_and_db().await;

    for path in ADMIN_DATA_ROUTES {
        let (status, json) = send(app.clone(), "GET", path, Some("not-a-real-jwt"), None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "garbage token must get 401 on GET {path}: {json}"
        );
    }
}

#[tokio::test]
async fn admin_token_can_read_overview() {
    let (app, db) = app_and_db().await;
    let token = admin_token(&app, &db).await;

    let (status, json) = send(app.clone(), "GET", "/admin/overview", Some(&token), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "admin should read /admin/overview: {json}"
    );
    assert!(json.is_object(), "overview should be a JSON object: {json}");
}

#[tokio::test]
async fn admin_token_can_read_every_admin_list_route() {
    let (app, db) = app_and_db().await;
    let token = admin_token(&app, &db).await;

    for path in ADMIN_LIST_ROUTES {
        let (status, json) = send(app.clone(), "GET", path, Some(&token), None).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "admin should read GET {path}: {json}"
        );
        assert!(
            json["data"].is_array(),
            "GET {path} should return a page: {json}"
        );
        assert!(
            json.get("next_cursor").is_some(),
            "GET {path} should carry next_cursor: {json}"
        );
    }
}

#[tokio::test]
async fn admin_routes_matrix_covers_every_list_route() {
    // Guards the matrix itself: every list route must also be in the
    // 401/403 sweep, so adding a route to one list but not the other fails.
    for path in ADMIN_LIST_ROUTES {
        assert!(
            ADMIN_DATA_ROUTES.contains(path),
            "{path} is tested for admin access but not for the 401/403 guard"
        );
    }
}

#[tokio::test]
async fn admin_dashboard_sends_security_headers() {
    let app = aframp::router(common::state().await);
    let (status, _, headers) =
        common::send_with_response_headers(app, "GET", "/admin", None, None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let csp = headers["content-security-policy"].to_str().unwrap();
    assert!(csp.starts_with("default-src 'self'"), "{csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    assert_eq!(headers["x-frame-options"], "DENY");
    assert_eq!(headers["x-content-type-options"], "nosniff");
}

/// #1603: a proxy or CDN must never cache the dashboard shell, or a stale
/// inline script could outlive a security fix to it.
#[tokio::test]
async fn admin_dashboard_is_not_cacheable() {
    let app = aframp::router(common::state().await);
    let (status, _, headers) =
        common::send_with_response_headers(app, "GET", "/admin", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    assert!(
        headers.get("etag").is_some(),
        "dashboard should carry an ETag derived from the page"
    );
}

/// Revalidating with the dashboard's ETag returns `304` while the security
/// headers (including `no-store`) are still present.
#[tokio::test]
async fn admin_dashboard_revalidates_with_etag() {
    let app = aframp::router(common::state().await);
    let (_, _, headers) =
        common::send_with_response_headers(app.clone(), "GET", "/admin", None, None).await;
    let etag = headers["etag"].to_str().unwrap().to_string();

    let (status, _, headers) = common::send_request_with_response_headers(
        app,
        "GET",
        "/admin",
        None,
        None,
        &[("if-none-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert_eq!(headers["cache-control"], "no-store");
    assert!(headers.get("content-security-policy").is_some());
/// The CSP on `GET /admin` must pin the SHA-256 of the exact inline script
/// the same response serves (#1592), so the page's own script runs and any
/// other inline script is blocked.
#[tokio::test]
async fn admin_dashboard_csp_pins_the_served_script_hash() {
    use sha2::Digest;
    use tower::ServiceExt;

    let app = aframp::router(common::state().await);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri("/admin")
                .header("content-type", "application/json")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let csp = response.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let html = std::str::from_utf8(&bytes).unwrap();

    let start = html.find("<script>").expect("inline script") + "<script>".len();
    let end = start + html[start..].find("</script>").expect("closing tag");
    let digest = sha2::Sha256::digest(html[start..end].as_bytes());
    let expected = format!("script-src 'sha256-{}'", base64_std(&digest));
    assert!(csp.contains(&expected), "expected {expected} in {csp}");
    assert!(!csp.contains("script-src 'unsafe-inline'"), "{csp}");
}

/// Standard padded base64, enough to render a CSP hash source.
fn base64_std(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Creates a user (via the merchant signup flow) and returns its email and
/// phone number so search tests can look it up by either field.
async fn create_searchable_user(app: &axum::Router, prefix: &str) -> (String, String) {
    let (_, merchant_id) = ensure_merchant(app, prefix).await;
    let (email, phone): (String, String) = sqlx::query_as(
        "SELECT email, phone_number FROM users
          WHERE id = (SELECT user_id FROM merchants WHERE id = $1::uuid)",
    )
    .bind(&merchant_id)
    .fetch_one(&state().await.db)
    .await
    .unwrap();
    (email, phone)
}

/// Extracts the `id` of every user row in an `/admin/users` page.
fn user_ids(page: &serde_json::Value) -> Vec<String> {
    page["data"]
        .as_array()
        .expect("admin users page should carry a data array")
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn admin_users_search_by_email_returns_only_the_match() {
    let (app, db) = app_and_db().await;
    let token = admin_token(&app, &db).await;

    let (email, _) = create_searchable_user(&app, "admin_guard_search_email").await;
    // A second, unrelated user that must not show up in the results.
    let (other_email, _) = create_searchable_user(&app, "admin_guard_search_other").await;

    let (_, me) = send(app.clone(), "GET", "/me", Some(&token), None).await;
    let admin_id = me["user_id"].as_str().unwrap().to_string();

    let path = format!("/admin/users?q={}", urlencoding::encode(&email));
    let (status, json) = send(app.clone(), "GET", &path, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "search should succeed: {json}");

    let ids = user_ids(&json);
    assert!(
        ids.iter().any(|id| id != &admin_id),
        "search for {email} should return the matching user: {json}"
    );
    let emails: Vec<&str> = json["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["email"].as_str().unwrap())
        .collect();
    assert!(
        emails.contains(&email.as_str()),
        "search for {email} should include that user: {json}"
    );
    assert!(
        !emails.contains(&other_email.as_str()),
        "search for {email} must not include unrelated users: {json}"
    );
}

#[tokio::test]
async fn admin_users_search_by_phone_prefix_returns_the_match() {
    let (app, db) = app_and_db().await;
    let token = admin_token(&app, &db).await;

    let (email, phone) = create_searchable_user(&app, "admin_guard_search_phone").await;
    let (other_email, _) = create_searchable_user(&app, "admin_guard_search_phone_other").await;

    // Search on a prefix of the phone number, not the whole value.
    let prefix = &phone[..phone.len().min(8)];
    let path = format!("/admin/users?q={}", urlencoding::encode(prefix));
    let (status, json) = send(app.clone(), "GET", &path, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "phone search should succeed: {json}");

    let emails: Vec<&str> = json["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["email"].as_str().unwrap())
        .collect();
    assert!(
        emails.contains(&email.as_str()),
        "phone prefix {prefix} should match {email}: {json}"
    );
    assert!(
        !emails.contains(&other_email.as_str()),
        "phone prefix {prefix} must not match unrelated users: {json}"
    );
}

#[tokio::test]
async fn admin_users_search_is_guarded_for_non_admins() {
    let (app, _) = app_and_db().await;
    let (token, _) = ensure_merchant(&app, "admin_guard_search_merchant").await;

    let (status, json) = send(
        app.clone(),
        "GET",
        "/admin/users?q=alice@example.com",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "merchant must not search admin users: {json}"
    );
    assert_eq!(json["code"], "FORBIDDEN");
    assert!(
        !json.is_array(),
        "search must not leak rows to a merchant: {json}"
    );

    let (status, json) = send(
        app.clone(),
        "GET",
        "/admin/users?q=alice@example.com",
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "anonymous must not search admin users: {json}"
    );
    assert_eq!(json["code"], "INVALID_CREDENTIALS");
}

/// Gives the admin behind `token` the given `admin_role` (read per request).
async fn set_admin_role(app: &axum::Router, db: &PgPool, token: &str, role: Option<&str>) {
    let (_, me) = send(app.clone(), "GET", "/me", Some(token), None).await;
    sqlx::query("UPDATE users SET admin_role = $2 WHERE id = $1::uuid")
        .bind(me["user_id"].as_str().unwrap())
        .bind(role)
        .execute(db)
        .await
        .unwrap();
}

async fn status_of(app: &axum::Router, token: &str, path: &str) -> StatusCode {
    send(app.clone(), "GET", path, Some(token), None).await.0
}

#[tokio::test]
async fn admin_roles_gate_financial_and_personal_data() {
    let (app, db) = app_and_db().await;

    let support = admin_token(&app, &db).await;
    set_admin_role(&app, &db, &support, Some("support")).await;
    assert_eq!(
        status_of(&app, &support, "/admin/users").await,
        StatusCode::OK
    );
    assert_eq!(
        status_of(&app, &support, "/admin/merchants").await,
        StatusCode::OK
    );
    assert_eq!(
        status_of(&app, &support, "/admin/wallets").await,
        StatusCode::OK
    );
    assert_eq!(
        status_of(&app, &support, "/admin/webhooks/health").await,
        StatusCode::OK
    );
    // A view-only (support) admin must not read any financial route.
    for path in [
        "/admin/overview",
        "/admin/transactions",
        "/admin/withdrawals",
        "/admin/payment-requests",
    ] {
        assert_eq!(
            status_of(&app, &support, path).await,
            StatusCode::FORBIDDEN,
            "support admin must not read {path}"
        );
    }

    let finance = admin_token(&app, &db).await;
    set_admin_role(&app, &db, &finance, Some("finance")).await;
    // A finance admin can read every financial route, including the
    // transactions endpoint a view-only admin is blocked from.
    for path in [
        "/admin/overview",
        "/admin/transactions",
        "/admin/withdrawals",
        "/admin/payment-requests",
    ] {
        assert_eq!(
            status_of(&app, &finance, path).await,
            StatusCode::OK,
            "finance admin should read {path}"
        );
    }
    for path in ["/admin/users", "/admin/merchants"] {
        assert_eq!(
            status_of(&app, &finance, path).await,
            StatusCode::FORBIDDEN,
            "finance admin must not read personal data at {path}"
        );
    }

    // No role recorded (an admin from before roles) keeps full access.
    let legacy = admin_token(&app, &db).await;
    set_admin_role(&app, &db, &legacy, None).await;
    for path in ["/admin/users", "/admin/withdrawals", "/admin/overview"] {
        assert_eq!(
            status_of(&app, &legacy, path).await,
            StatusCode::OK,
            "{path}"
        );
    }
}

#[tokio::test]
async fn admin_can_read_one_payment_by_id() {
    let (app, db) = app_and_db().await;
    let (merchant_token, merchant_id) = ensure_merchant(&app, "admin_payment_by_id").await;
    let (status, wallet) = send(
        app.clone(),
        "POST",
        "/wallet/create",
        Some(&merchant_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wallet create failed: {wallet}");

    let mut ids = Vec::new();
    for flagged in [true, false] {
        let tx_hash = format!("tx_admin_{}", uuid::Uuid::new_v4().simple());
        let id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO payments
               (merchant_id, wallet_id, wallet_address, tx_hash, amount_stroops,
                asset, network, status, confirmations, flagged)
             VALUES ($1::uuid, $2::uuid, $3, $4, 50000000, 'XLM', 'stellar', 'confirmed', 7, $5)
             RETURNING id",
        )
        .bind(&merchant_id)
        .bind(wallet["id"].as_str().unwrap())
        .bind(wallet["address"].as_str().unwrap())
        .bind(&tx_hash)
        .bind(flagged)
        .fetch_one(&db)
        .await
        .unwrap();
        ids.push((id, tx_hash, flagged));
    }

    let finance = admin_token(&app, &db).await;
    set_admin_role(&app, &db, &finance, Some("finance")).await;

    for (id, tx_hash, flagged) in &ids {
        let path = format!("/admin/payments/{id}");
        let (status, row) = send(app.clone(), "GET", &path, Some(&finance), None).await;
        assert_eq!(status, StatusCode::OK, "GET {path}: {row}");
        assert_eq!(row["id"], id.to_string());
        assert_eq!(row["merchant_id"], merchant_id);
        assert_eq!(row["merchant_name"], "Test Merchant");
        assert_eq!(row["wallet_address"], wallet["address"]);
        assert_eq!(row["tx_hash"], *tx_hash);
        assert_eq!(row["amount_stroops"], 50_000_000);
        assert_eq!(row["asset"], "XLM");
        assert_eq!(row["network"], "stellar");
        assert_eq!(row["status"], "confirmed");
        assert_eq!(row["confirmations"], 7);
        assert_eq!(row["flagged"], *flagged);
        assert!(row["created_at"].is_string(), "{row}");
        assert!(row["updated_at"].is_string(), "{row}");
    }

    let path = format!("/admin/payments/{}", ids[0].0);

    // An admin without financials access is refused, even for a real payment.
    let support = admin_token(&app, &db).await;
    set_admin_role(&app, &db, &support, Some("support")).await;
    assert_eq!(
        status_of(&app, &support, &path).await,
        StatusCode::FORBIDDEN
    );
    // So is the merchant that owns the payment.
    assert_eq!(
        status_of(&app, &merchant_token, &path).await,
        StatusCode::FORBIDDEN
    );

    let unknown = format!("/admin/payments/{}", uuid::Uuid::new_v4());
    let (status, body) = send(app.clone(), "GET", &unknown, Some(&finance), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "PAYMENT_NOT_FOUND");

    assert_eq!(
        status_of(&app, &finance, "/admin/payments/not-a-uuid").await,
        StatusCode::BAD_REQUEST
    );
}
