use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use crate::common::{create_test_admin, create_test_app, login_admin};

#[tokio::test]
async fn admin_wallets_requires_pii_or_financials_role() {
    let app = create_test_app().await;

    // Admin authenticated but without PII/financials role.
    let admin = create_test_admin(&app, "wallets-no-role@example.com", vec![]).await;
    let token = login_admin(&app, &admin).await;

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/admin/wallets")
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn admin_wallets_allows_pii_role() {
    let app = create_test_app().await;

    let admin = create_test_admin(&app, "wallets-pii@example.com", vec!["pii".to_string()]).await;
    let token = login_admin(&app, &admin).await;

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/admin/wallets")
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

/// #1664 — GET /admin/transactions/{id} requires financials role.
#[tokio::test]
async fn admin_transaction_by_id_requires_financials_role() {
    let app = create_test_app().await;

    // Admin without the financials role must get 403.
    let admin = create_test_admin(
        &app,
        "tx-no-financials@example.com",
        vec!["pii".to_string()],
    )
    .await;
    let token = login_admin(&app, &admin).await;

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/admin/transactions/00000000-0000-0000-0000-000000000001")
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

/// #1664 — GET /admin/transactions/{id} returns 404 for an unknown ID.
#[tokio::test]
async fn admin_transaction_by_id_returns_404_for_unknown_id() {
    let app = create_test_app().await;

    let admin = create_test_admin(
        &app,
        "tx-financials@example.com",
        vec!["financials".to_string()],
    )
    .await;
    let token = login_admin(&app, &admin).await;

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/admin/transactions/00000000-0000-0000-0000-000000000001")
                .header("Authorization", format!("Bearer {}", token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// #1664 — GET /admin/transactions/{id} requires authentication.
#[tokio::test]
async fn admin_transaction_by_id_requires_authentication() {
    let app = create_test_app().await;

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/admin/transactions/00000000-0000-0000-0000-000000000001")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
