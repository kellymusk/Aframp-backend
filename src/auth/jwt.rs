use chrono::{Duration, Utc};
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: Uuid,
    pub merchant_id: Option<Uuid>,
    #[serde(default)]
    pub is_admin: bool,
    pub exp: usize,
    pub iat: usize,
    /// When the session was first issued (login/verify-otp). Carried
    /// unchanged through refreshes so a session can't be extended past
    /// [`MAX_SESSION_DAYS`]. `0` on tokens issued before this claim existed,
    /// which then fall back to `iat`.
    #[serde(default)]
    pub orig_iat: usize,
    /// Unique token id, used to revoke a single token on logout. Tokens
    /// issued before this claim existed have none and can't be revoked.
    #[serde(default)]
    pub jti: Option<Uuid>,
}

pub const TOKEN_TTL_HOURS: i64 = 24;

/// Upper bound on a refreshed session, measured from the original login.
pub const MAX_SESSION_DAYS: i64 = 7;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RefreshError {
    #[error("session can no longer be refreshed; log in again")]
    WindowExpired,
    #[error("token issue time is invalid")]
    InvalidIssuedAt,
    #[error("failed to sign token")]
    Signing,
}

pub fn sign(
    secret: &str,
    user_id: Uuid,
    merchant_id: Option<Uuid>,
    is_admin: bool,
) -> Result<String, jsonwebtoken::errors::Error> {
    sign_with_ttl(
        secret,
        user_id,
        merchant_id,
        is_admin,
        Duration::hours(TOKEN_TTL_HOURS),
    )
}

/// Like [`sign`] but with an explicit token lifetime. Primarily used by tests
/// that need a token expiring almost immediately (e.g. JWT-expiry enforcement).
pub fn sign_with_ttl(
    secret: &str,
    user_id: Uuid,
    merchant_id: Option<Uuid>,
    is_admin: bool,
    ttl: Duration,
) -> Result<String, jsonwebtoken::errors::Error> {
    let now = Utc::now();
    let iat = now.timestamp() as usize;
    let claims = Claims {
        sub: user_id,
        merchant_id,
        is_admin,
        iat,
        exp: (now + ttl).timestamp() as usize,
        orig_iat: iat,
        jti: Some(Uuid::new_v4()),
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
}

pub fn verify(secret: &str, token: &str) -> Result<Claims, jsonwebtoken::errors::Error> {
    decode::<Claims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &Validation::default(),
    )
    .map(|d| d.claims)
}

/// Issue a fresh token for an already-verified, unexpired session. The new
/// token keeps the original login time, expires [`TOKEN_TTL_HOURS`] from now
/// but never later than [`MAX_SESSION_DAYS`] after that login, and is refused
/// once that window has passed, so refreshes can't chain forever.
pub fn refresh(secret: &str, claims: &Claims) -> Result<String, RefreshError> {
    refresh_at(secret, claims, Utc::now().timestamp())
}

fn refresh_at(secret: &str, claims: &Claims, now: i64) -> Result<String, RefreshError> {
    let iat = claims.iat as i64;
    let orig_iat = if claims.orig_iat == 0 {
        iat
    } else {
        claims.orig_iat as i64
    };
    // A token issued in the future, or before its own session began, wasn't
    // produced by this server's sign/refresh.
    if iat > now || iat < orig_iat {
        return Err(RefreshError::InvalidIssuedAt);
    }
    let window_end = orig_iat + Duration::days(MAX_SESSION_DAYS).num_seconds();
    if now >= window_end {
        return Err(RefreshError::WindowExpired);
    }

    let refreshed = Claims {
        sub: claims.sub,
        merchant_id: claims.merchant_id,
        is_admin: claims.is_admin,
        iat: now as usize,
        exp: (now + Duration::hours(TOKEN_TTL_HOURS).num_seconds()).min(window_end) as usize,
        orig_iat: orig_iat as usize,
        jti: Some(Uuid::new_v4()),
    };
    encode(
        &Header::default(),
        &refreshed,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|_| RefreshError::Signing)
}

#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    #[error(transparent)]
    Invalid(#[from] jsonwebtoken::errors::Error),
    #[error("token has been revoked")]
    Revoked,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// [`verify`], plus a check that the token's `jti` hasn't been revoked and
/// that the token wasn't issued before a per-user revocation cutoff (see
/// [`revoke_all_for_user`]).
pub async fn verify_active(db: &PgPool, secret: &str, token: &str) -> Result<Claims, VerifyError> {
    let claims = verify(secret, token)?;
    if let Some(jti) = claims.jti {
        let revoked: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM revoked_tokens WHERE jti = $1)")
                .bind(jti)
                .fetch_one(db)
                .await?;
        if revoked {
            return Err(VerifyError::Revoked);
        }
    }
    let user_revoked: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM revoked_tokens
             WHERE jti = $1 AND expires_at > now()
         )",
    )
    .bind(user_revocation_jti(claims.sub))
    .fetch_one(db)
    .await?;
    if user_revoked {
        return Err(VerifyError::Revoked);
    }
    Ok(claims)
}

/// Revokes the token identified by `claims` until it would have expired.
///
/// # Legacy tokens
///
/// Tokens issued before the `jti` claim existed (pre-migration) decode with
/// `jti = None`. For those this returns `Ok(())` **without** inserting anything
/// into `revoked_tokens`, so they cannot be revoked via the logout path and
/// remain valid on protected routes until they expire. [`verify_active`] also
/// skips the revocation lookup for such tokens, so the two stay consistent.
pub async fn revoke(db: &PgPool, claims: &Claims) -> Result<(), sqlx::Error> {
    let Some(jti) = claims.jti else {
        return Ok(());
    };
    let expires_at = chrono::DateTime::<Utc>::from_timestamp(claims.exp as i64, 0)
        .unwrap_or_else(|| Utc::now() + Duration::hours(TOKEN_TTL_HOURS));
    sqlx::query("DELETE FROM revoked_tokens WHERE expires_at < now()")
        .execute(db)
        .await?;
    sqlx::query(
        "INSERT INTO revoked_tokens (jti, expires_at) VALUES ($1, $2)
         ON CONFLICT (jti) DO NOTHING",
    )
    .bind(jti)
    .bind(expires_at)
    .execute(db)
    .await
    .map(|_| ())
}

/// Revokes every outstanding token for `user_id`. Used when an account is
/// deleted so any in-flight JWT held by a client (or a copy on another
/// device) is rejected by [`verify_active`].
///
/// JWTs are stateless and are not persisted anywhere, so there is no
/// per-user token table to enumerate. Instead we record a per-user
/// revocation cutoff in `revoked_tokens` (with `jti` set to a sentinel and
/// `user_id` populated); [`verify_active`] rejects any token for that user
/// whose `iat` is at or before the cutoff. This covers legacy tokens with
/// `jti = None` as well, which the per-`jti` revocation path cannot.
pub async fn revoke_all_for_user(db: &PgPool, user_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM revoked_tokens WHERE expires_at < now()")
        .execute(db)
        .await?;
    let cutoff = Utc::now();
    let expires_at = cutoff + Duration::days(MAX_SESSION_DAYS);
    sqlx::query(
        "INSERT INTO revoked_tokens (jti, user_id, expires_at)
         VALUES ($1, $2, $3)
         ON CONFLICT (jti) DO UPDATE SET expires_at = EXCLUDED.expires_at",
    )
    .bind(user_revocation_jti(user_id))
    .bind(user_id)
    .bind(expires_at)
    .execute(db)
    .await
    .map(|_| ())
}

/// Deterministic sentinel `jti` used to store a per-user revocation cutoff
/// in `revoked_tokens`.
fn user_revocation_jti(user_id: Uuid) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("revoke-all:{user_id}").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "test-secret";
    const DAY: i64 = 86_400;

    fn claims(iat: i64, orig_iat: i64) -> Claims {
        Claims {
            sub: Uuid::new_v4(),
            merchant_id: None,
            is_admin: false,
            iat: iat as usize,
            exp: (iat + DAY) as usize,
            orig_iat: orig_iat as usize,
            jti: None,
        }
    }

    fn decode_unchecked(token: &str) -> Claims {
        let mut validation = Validation::default();
        validation.validate_exp = false;
        decode::<Claims>(
            token,
            &DecodingKey::from_secret(SECRET.as_bytes()),
            &validation,
        )
        .unwrap()
        .claims
    }

    #[test]
    fn refresh_keeps_the_original_login_time_and_extends_expiry() {
        let now = 1_800_000_000;
        let login = now - 2 * DAY;
        let original = claims(now - 60, login);
        let token = refresh_at(SECRET, &original, now).unwrap();
        let refreshed = decode_unchecked(&token);
        assert_eq!(refreshed.orig_iat, login as usize);
        assert_eq!(refreshed.iat, now as usize);
        assert_eq!(refreshed.exp, (now + DAY) as usize);
        assert_eq!(refreshed.sub, original.sub);
    }

    #[test]
    fn refresh_issues_a_new_jti() {
        let now = 1_800_000_000;
        let mut original = claims(now - 60, now - 60);
        original.jti = Some(Uuid::new_v4());
        let token = refresh_at(SECRET, &original, now).unwrap();
        let refreshed = decode_unchecked(&token);
        assert!(refreshed.jti.is_some());
        assert_ne!(refreshed.jti, original.jti);
    }

    #[test]
    fn refresh_caps_expiry_at_the_session_window() {
        let now = 1_800_000_000;
        let login = now - (MAX_SESSION_DAYS * DAY) + 3600;
        let original = claims(now - 60, login);
        let token = refresh_at(SECRET, &original, now).unwrap();
        let refreshed = decode_unchecked(&token);
        assert_eq!(refreshed.exp, (login + MAX_SESSION_DAYS * DAY) as usize);
    }

    #[test]
    fn refresh_refuses_after_the_session_window() {
        let now = 1_800_000_000;
        let login = now - MAX_SESSION_DAYS * DAY;
        let original = claims(now - 60, login);
        assert_eq!(
            refresh_at(SECRET, &original, now),
            Err(RefreshError::WindowExpired)
        );
    }

    #[test]
    fn refresh_refuses_a_future_issued_token() {
        let now = 1_800_000_000;
        let original = claims(now + 60, now - 60);
        assert_eq!(
            refresh_at(SECRET, &original, now),
            Err(RefreshError::InvalidIssuedAt)
        );
    }

    #[test]
    fn refresh_refuses_a_token_issued_before_its_session() {
        let now = 1_800_000_000;
        let original = claims(now - 60, now - 30);
        assert_eq!(
            refresh_at(SECRET, &original, now),
            Err(RefreshError::InvalidIssuedAt)
        );
    }
}
