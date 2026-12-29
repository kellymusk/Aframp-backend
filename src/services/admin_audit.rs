//! Durable audit trail of admin requests (#1267), written by the `AdminUser`
//! extractor once a caller has passed every admin check.

use std::net::IpAddr;

use sqlx::PgPool;
use uuid::Uuid;

use crate::services::users::UserError;

/// `action` stored on a failed login row (#1608).
pub const FAILED_LOGIN_ACTION: &str = "failed_login";

/// Why a login attempt failed, as stored in `admin_audit_log.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedLoginReason {
    /// The email exists but the password did not match.
    WrongPassword,
    /// No account has this email. The client is still told only "invalid
    /// email or password"; the distinction is for operators.
    UnknownEmail,
    /// The account is locked after too many failed attempts.
    AccountLocked,
    /// The password was right but the merchant account is suspended.
    MerchantSuspended,
}

impl FailedLoginReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WrongPassword => "wrong_password",
            Self::UnknownEmail => "unknown_email",
            Self::AccountLocked => "account_locked",
            Self::MerchantSuspended => "merchant_suspended",
        }
    }

    /// The reason for a login error, or `None` when the failure was ours (a
    /// database error), not the caller's. `account_exists` says whether the
    /// email matched an account, which separates a wrong password from an
    /// unknown email.
    pub fn from_error(err: &UserError, account_exists: bool) -> Option<Self> {
        match err {
            UserError::InvalidCredentials if account_exists => Some(Self::WrongPassword),
            UserError::InvalidCredentials => Some(Self::UnknownEmail),
            UserError::AccountLocked { .. } => Some(Self::AccountLocked),
            UserError::MerchantSuspended => Some(Self::MerchantSuspended),
            UserError::Database(_) => None,
        }
    }
}

/// Longest `action` stored; paths are bounded but query strings are not.
const MAX_ACTION_LEN: usize = 255;

/// `("users", Some(id))` for `/admin/users/{id}/...`, `("overview", None)`
/// for `/admin/overview`, `(None, None)` for `/admin` itself.
fn resource_from_path(path: &str) -> (Option<String>, Option<Uuid>) {
    let mut segments = path
        .trim_start_matches('/')
        .split('/')
        .skip(1)
        .filter(|s| !s.is_empty());
    let resource_type = segments.next().map(str::to_string);
    let resource_id = segments.next().and_then(|s| Uuid::parse_str(s).ok());
    (resource_type, resource_id)
}

pub async fn record(
    db: &PgPool,
    admin_user_id: Uuid,
    method: &str,
    path: &str,
    ip_address: Option<String>,
) -> Result<(), sqlx::Error> {
    let mut action = format!("{method} {path}");
    if action.len() > MAX_ACTION_LEN {
        let mut end = MAX_ACTION_LEN;
        while !action.is_char_boundary(end) {
            end -= 1;
        }
        action.truncate(end);
    }
    let (resource_type, resource_id) = resource_from_path(path);
    sqlx::query(
        "INSERT INTO admin_audit_log (admin_user_id, action, resource_type, resource_id, ip_address)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(admin_user_id)
    .bind(action)
    .bind(resource_type)
    .bind(resource_id)
    .bind(ip_address)
    .execute(db)
    .await?;
    Ok(())
}

/// Persists a failed login (#1608): the targeted account (when `email`
/// matches one), the client address and the reason. Both the unknown-email and
/// wrong-password paths run the same lookup and insert, so recording does not
/// add a timing difference between them.
pub async fn record_failed_login(
    db: &PgPool,
    email: &str,
    ip: Option<IpAddr>,
    err: &UserError,
) -> Result<(), sqlx::Error> {
    let user_id: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM users WHERE email = $1 AND deleted_at IS NULL")
            .bind(email)
            .fetch_optional(db)
            .await?;
    let Some(reason) = FailedLoginReason::from_error(err, user_id.is_some()) else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO admin_audit_log (admin_user_id, action, resource_type, resource_id, ip_address, reason)
         VALUES (NULL, $1, 'users', $2, $3, $4)",
    )
    .bind(FAILED_LOGIN_ACTION)
    .bind(user_id)
    .bind(ip.map(|ip| ip.to_string()))
    .bind(reason.as_str())
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_login_reasons_follow_the_error_and_whether_the_account_exists() {
        let invalid = UserError::InvalidCredentials;
        assert_eq!(
            FailedLoginReason::from_error(&invalid, true),
            Some(FailedLoginReason::WrongPassword)
        );
        assert_eq!(
            FailedLoginReason::from_error(&invalid, false),
            Some(FailedLoginReason::UnknownEmail)
        );
        let locked = UserError::AccountLocked {
            until: chrono::Utc::now(),
        };
        assert_eq!(
            FailedLoginReason::from_error(&locked, true),
            Some(FailedLoginReason::AccountLocked)
        );
        assert_eq!(
            FailedLoginReason::from_error(&UserError::MerchantSuspended, true),
            Some(FailedLoginReason::MerchantSuspended)
        );
        let database = UserError::Database(sqlx::Error::PoolClosed);
        assert_eq!(FailedLoginReason::from_error(&database, true), None);
        assert_eq!(FailedLoginReason::MerchantSuspended.as_str(), "merchant_suspended");
    }

    #[test]
    fn resource_is_derived_from_the_admin_path() {
        let id = Uuid::new_v4();
        assert_eq!(resource_from_path("/admin"), (None, None));
        assert_eq!(
            resource_from_path("/admin/overview"),
            (Some("overview".into()), None)
        );
        assert_eq!(
            resource_from_path(&format!("/admin/users/{id}/unlock")),
            (Some("users".into()), Some(id))
        );
        assert_eq!(
            resource_from_path("/admin/users/not-a-uuid"),
            (Some("users".into()), None)
        );
    }
}
