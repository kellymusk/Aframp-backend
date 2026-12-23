//! #1657 — end-to-end concurrency test for the signup + OTP verification flow.
//!
//! The unit test in `src/services/otp.rs`
//! (`concurrent_signup_same_email_only_one_succeeds`) races two direct
//! `users::create_verified` calls and proves the DB unique constraint keeps
//! a duplicate email out. What it cannot see is the HTTP layer: whether two
//! full `POST /signup` → `POST /verify-otp` flows fired concurrently for the
//! same email leave exactly one account behind, and whether the loser is
//! told about the collision with a 409 / `EMAIL_TAKEN` instead of a 500 or
//! a silently created second account. That is what this file covers.

mod common;

use axum::http::StatusCode;
use serde_json::{json, Value};
use uuid::Uuid;

use common::{extract_otp_code, send};

async fn app_and_db() -> (axum::Router, sqlx::PgPool) {
    let state = common::state().await;
    let db = state.db.clone();
    (aframp::router(state), db)
}

/// Two distinct, collision-free (local form, E.164 form) phone pairs derived
/// from one UUID, so the two racing signups each get their own OTP challenge
/// and their own mock-provider message.
fn fresh_phone_pair() -> [(String, String); 2] {
    let unique = Uuid::new_v4();
    let digits = (unique.as_u128() as u64) % 10_000_000_000;
    let other = (digits + 1) % 10_000_000_000;
    [
        (
            format!("0{digits:010}"),
            format!("+234{digits:010}"),
        ),
        (
            format!("0{other:010}"),
            format!("+234{other:010}"),
        ),
    ]
}

fn signup_body(email: &str, phone_number: &str) -> Value {
    json!({
        "email": email,
        "password": "Password123!",
        "name": "Race Contestant",
        "phone_number": phone_number,
    })
}

/// Two full signup flows race on the same email: both OTP challenges are
/// issued, both verifications run concurrently, exactly one account exists
/// afterwards, and the loser gets 409 Conflict with `EMAIL_TAKEN`.
#[tokio::test]
async fn concurrent_signup_same_email_only_one_account_created() {
    let (app, db) = app_and_db().await;

    let unique = Uuid::new_v4().simple().to_string();
    let email = format!("race1657+{unique}@example.com");
    let [(phone_a, normalized_a), (phone_b, normalized_b)] = fresh_phone_pair();

    // Both signups are in flight at the same time, before either one has had
    // a chance to verify, so neither can see the other's user row in the
    // best-effort pre-check. Both must be accepted as pending challenges.
    let ((status_a, body_a), (status_b, body_b)) = tokio::join!(
        send(
            app.clone(),
            "POST",
            "/signup",
            None,
            Some(signup_body(&email, &phone_a)),
        ),
        send(
            app.clone(),
            "POST",
            "/signup",
            None,
            Some(signup_body(&email, &phone_b)),
        ),
    );
    assert_eq!(status_a, StatusCode::OK, "signup A failed: {body_a}");
    assert_eq!(status_b, StatusCode::OK, "signup B failed: {body_b}");

    let challenge_a = body_a["challenge_id"]
        .as_str()
        .expect("signup A must return a challenge_id")
        .to_string();
    let challenge_b = body_b["challenge_id"]
        .as_str()
        .expect("signup B must return a challenge_id")
        .to_string();
    assert_ne!(
        challenge_a, challenge_b,
        "distinct phones must yield distinct OTP challenges"
    );

    let code_a = extract_otp_code(
        &aframp::otp::mock::last_message_for(&normalized_a)
            .expect("mock provider should have recorded A's message"),
    );
    let code_b = extract_otp_code(
        &aframp::otp::mock::last_message_for(&normalized_b)
            .expect("mock provider should have recorded B's message"),
    );

    // Race the two verifications too: the winner's INSERT commits first and
    // the loser's transaction hits the `users_email_key` unique constraint,
    // which must surface as 409 / EMAIL_TAKEN rather than an internal error.
    let ((status_a, verified_a), (status_b, verified_b)) = tokio::join!(
        send(
            app.clone(),
            "POST",
            "/verify-otp",
            None,
            Some(json!({ "challenge_id": challenge_a, "code": code_a })),
        ),
        send(
            app.clone(),
            "POST",
            "/verify-otp",
            None,
            Some(json!({ "challenge_id": challenge_b, "code": code_b })),
        ),
    );

    let outcomes = [
        (status_a, &verified_a),
        (status_b, &verified_b),
    ];
    let winners = outcomes
        .iter()
        .filter(|(status, _)| *status == StatusCode::OK)
        .count();
    assert_eq!(
        winners, 1,
        "exactly one verification must succeed: A={} {verified_a}, B={} {verified_b}",
        status_a, status_b,
    );

    let loser = if status_a == StatusCode::OK {
        (status_b, &verified_b)
    } else {
        (status_a, &verified_a)
    };
    let winner = if status_a == StatusCode::OK {
        &verified_a
    } else {
        &verified_b
    };
    assert_eq!(loser.0, StatusCode::CONFLICT, "loser body: {}", loser.1);
    assert_eq!(
        loser.1["code"], "EMAIL_TAKEN",
        "loser must be rejected as EMAIL_TAKEN: {}",
        loser.1
    );
    assert!(
        winner["token"].as_str().is_some(),
        "winner must be issued a session: {winner}"
    );

    // The authoritative check: no matter how the requests interleaved, the
    // database ends up with exactly one user row for that email.
    let user_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE email = $1")
        .bind(&email)
        .fetch_one(&db)
        .await
        .expect("counting user rows failed");
    assert_eq!(
        user_rows, 1,
        "the racing flows must leave exactly one user row for {email}"
    );
}
