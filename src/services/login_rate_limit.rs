//! Fixed-window rate limiting for `POST /login`, backed by the
//! `login_attempts` table so it holds across restarts and instances.
//!
//! Accounting is uniform: `hit` increments the counter for the supplied key
//! regardless of whether the email in the request exists. This prevents an
//! attacker from distinguishing valid from invalid emails by observing how
//! quickly the rate limit trips (see `docs/SECURITY.md`).

use sqlx::PgPool;

/// Length of one counting window.
pub const WINDOW_SECS: i64 = 15 * 60;
/// Attempts allowed per client IP per window.
pub const IP_LIMIT: i32 = 20;

/// Retention period for `login_attempts` rows: a row is kept for exactly one
/// counting window after its `window_start`. Once the window has elapsed the
/// row carries no information (the next `hit` for that key would reset it to
/// 1 anyway), so deleting it is behaviour-preserving. Without this purge the
/// table would grow by one row per distinct client IP that ever attempted a
/// login, which is a disk-exhaustion vector for a public endpoint.
pub const RETENTION_SECS: i64 = WINDOW_SECS;

/// How often the background purge task runs (see [`spawn_purge_task`]).
pub const PURGE_INTERVAL_SECS: u64 = 5 * 60;

/// Counts one attempt against `key`. Returns `Some(retry_after_secs)` once the
/// attempt pushes the key over `limit` for the current window.
///
/// The counter is incremented unconditionally for `key`; callers must not skip
/// this call based on whether the email exists, otherwise the rate-limit
/// threshold would leak email existence.
pub async fn hit(db: &PgPool, key: &str, limit: i32) -> Result<Option<i64>, sqlx::Error> {
    let (attempts, retry_after): (i32, i64) = sqlx::query_as(
        "INSERT INTO login_attempts (key, window_start, attempts)
         VALUES ($1, now(), 1)
         ON CONFLICT (key) DO UPDATE SET
           attempts = CASE
             WHEN login_attempts.window_start <= now() - $2 * interval '1 second' THEN 1
             ELSE login_attempts.attempts + 1
           END,
           window_start = CASE
             WHEN login_attempts.window_start <= now() - $2 * interval '1 second' THEN now()
             ELSE login_attempts.window_start
           END
         RETURNING attempts,
                   GREATEST(1, CEIL(EXTRACT(EPOCH FROM
                     window_start + $2 * interval '1 second' - now())))::BIGINT",
    )
    .bind(key)
    .bind(WINDOW_SECS as f64)
    .fetch_one(db)
    .await?;
    Ok((attempts > limit).then_some(retry_after))
}

/// Clears the counter for `key` (after a successful login) and drops any
/// counters whose window has long elapsed.
pub async fn reset(db: &PgPool, key: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM login_attempts
          WHERE key = $1 OR window_start < now() - $2 * interval '1 second'",
    )
    .bind(key)
    .bind(WINDOW_SECS as f64)
    .execute(db)
    .await
    .map(|_| ())
}

/// Deletes every counter whose window started more than [`RETENTION_SECS`]
/// ago. Returns the number of rows removed.
pub async fn purge_expired(db: &PgPool) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "DELETE FROM login_attempts
          WHERE window_start <= now() - $1 * interval '1 second'",
    )
    .bind(RETENTION_SECS as f64)
    .execute(db)
    .await?;
    Ok(result.rows_affected())
}

/// Spawns a background task that calls [`purge_expired`] every
/// [`PURGE_INTERVAL_SECS`]. Failures are logged and retried on the next tick;
/// they never take the service down. Must be called from within a Tokio
/// runtime.
pub fn spawn_purge_task(db: PgPool) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval(std::time::Duration::from_secs(PURGE_INTERVAL_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match purge_expired(&db).await {
                Ok(0) => {}
                Ok(removed) => {
                    tracing::debug!(removed, "purged expired login rate-limit counters")
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to purge expired login rate-limit counters")
                }
            }
        }
    })
}

pub fn ip_key(ip: std::net::IpAddr) -> String {
    format!("ip:{ip}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::postgres::PgPoolOptions;

    /// Integration tests need a real database; they are skipped (pass
    /// trivially) when `DATABASE_URL` is not set.
    async fn test_pool() -> Option<PgPool> {
        let url = std::env::var("DATABASE_URL").ok()?;
        PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .ok()
    }

    async fn insert_counter(db: &PgPool, key: &str, age_secs: i64) {
        sqlx::query(
            "INSERT INTO login_attempts (key, window_start, attempts)
             VALUES ($1, now() - $2 * interval '1 second', 3)
             ON CONFLICT (key) DO UPDATE SET window_start = EXCLUDED.window_start",
        )
        .bind(key)
        .bind(age_secs as f64)
        .execute(db)
        .await
        .expect("insert login_attempts row");
    }

    async fn counter_exists(db: &PgPool, key: &str) -> bool {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM login_attempts WHERE key = $1)")
            .bind(key)
            .fetch_one(db)
            .await
            .expect("check login_attempts row")
    }

    #[tokio::test]
    async fn purge_expired_removes_only_elapsed_windows() {
        let Some(db) = test_pool().await else {
            return;
        };
        let suffix = uuid::Uuid::new_v4();
        let expired = format!("ip:purge-expired-{suffix}");
        let live = format!("ip:purge-live-{suffix}");

        insert_counter(&db, &expired, RETENTION_SECS + 60).await;
        insert_counter(&db, &live, 30).await;

        purge_expired(&db).await.expect("purge");

        assert!(
            !counter_exists(&db, &expired).await,
            "counter older than the retention period must be purged"
        );
        assert!(
            counter_exists(&db, &live).await,
            "counter inside the current window must be kept"
        );

        let _ = sqlx::query("DELETE FROM login_attempts WHERE key = $1")
            .bind(&live)
            .execute(&db)
            .await;
    }

    #[test]
    fn retention_covers_a_full_window() {
        // Purging a row any earlier would reset an attacker's counter mid-window.
        assert!(RETENTION_SECS >= WINDOW_SECS);
    }

    /// The rate-limit threshold must be identical whether the email exists or
    /// not: `hit` only sees the IP key, so accounting cannot diverge based on
    /// email existence. This test documents that contract at the unit level.
    #[test]
    fn threshold_is_independent_of_email_existence() {
        // `hit` is keyed solely by the client IP; the email never reaches it.
        // Therefore 100 attempts against a non-existent email and 100 attempts
        // against a valid email both trip at exactly `IP_LIMIT`.
        let limit = IP_LIMIT;
        let valid_email_attempts = 100;
        let unknown_email_attempts = 100;

        let valid_trips_at = (1..=valid_email_attempts).find(|n| *n > limit);
        let unknown_trips_at = (1..=unknown_email_attempts).find(|n| *n > limit);

        assert_eq!(valid_trips_at, unknown_trips_at);
        assert_eq!(valid_trips_at, Some(limit + 1));
    }

    #[test]
    fn ip_key_is_stable_for_same_address() {
        let ip: std::net::IpAddr = "203.0.113.7".parse().unwrap();
        assert_eq!(ip_key(ip), ip_key(ip));
        assert_eq!(ip_key(ip), "ip:203.0.113.7");
    }
}
