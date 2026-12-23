use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::AppError,
    services::sessions as session_service,
    state::AppState,
};

#[derive(Debug, Serialize, FromRow)]
pub struct SessionResponse {
    pub id: Uuid,
    pub device: Option<String>,
    pub ip: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    pub current: bool,
}

/// GET /sessions
///
/// List the authenticated merchant's active sessions.
pub async fn list_sessions(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<impl IntoResponse, AppError> {
    let rows = session_service::list_active_sessions(&state.db, auth.merchant_id).await?;

    let sessions = rows
        .into_iter()
        .map(|mut s| {
            s.current = s.id == auth.session_id;
            s
        })
        .collect::<Vec<_>>();

    Ok(Json(sessions))
}

/// DELETE /sessions/{id}
///
/// Revoke a specific session. Revoked sessions stop working immediately
/// because the auth middleware checks the revocation list.
pub async fn revoke_session(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, AppError> {
    let revoked = session_service::revoke_session(&state.db, auth.merchant_id, id).await?;

    if !revoked {
        return Err(AppError::NotFound);
    }

    Ok(StatusCode::NO_CONTENT)
}
