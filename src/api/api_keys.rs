use axum::extract::{Path, State};
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::extractor::{AuthMethod, AuthUser};
use crate::client_ip::client_ip;
use crate::error::{
    bad_request, bad_request_field, conflict, forbidden, internal, not_found, ApiResult, ErrorCode,
};
use crate::models::{ApiKey, ListParams};
use crate::pagination::{Cursor, Page};
use crate::services::api_keys::{self, ApiKeyError};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct CreateApiKeyRequest {
    /// `test` or `live`. Defaults to `test` — the safe half of the choice, so
    /// a client that omits the field cannot accidentally mint a live key.
    pub environment: Option<String>,
}

/// The response to key creation, and the only time the secret is ever
/// transmitted. Everything else in the API refers to a key by `id` or
/// `key_prefix`.
#[derive(Debug, Serialize)]
pub struct CreatedApiKeyView {
    pub id: Uuid,
    pub key_prefix: String,
    pub environment: String,
    pub created_at: DateTime<Utc>,
    pub created_by_ip: Option<std::net::IpAddr>,
    /// The full key. Store it now — it is hashed on our side and cannot be
    /// shown again.
    pub secret: String,
}

pub async fn create(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    extensions: Extensions,
    Json(req): Json<CreateApiKeyRequest>,
) -> ApiResult<(StatusCode, Json<CreatedApiKeyView>)> {
    // An API key must not be able to mint another API key: otherwise a leaked
    // key survives its own revocation by quietly issuing a replacement.
    if auth.via != AuthMethod::Session {
        return Err(forbidden(
            ErrorCode::Forbidden,
            "api keys must be created with a session; log in with email and password",
        ));
    }
    let merchant_id = merchant_of(&auth)?;
    let environment = req.environment.unwrap_or_else(|| "test".into());

    let created = api_keys::create(
        &state.db,
        merchant_id,
        &environment,
        client_ip(&headers, &extensions, state.trust_proxy_headers),
    )
        .await
        .map_err(map_error)?;

    Ok((
        StatusCode::CREATED,
        Json(CreatedApiKeyView {
            id: created.record.id,
            key_prefix: created.record.key_prefix,
            environment: created.record.environment,
            created_at: created.record.created_at,
            created_by_ip: created.record.created_by_ip,
            secret: created.secret,
        }),
    ))
}

/// `GET /api-keys?limit=&cursor=` — the merchant's active keys, newest first,
/// as `{ data, next_cursor }` like the other merchant list endpoints.
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<Page<ApiKey>>> {
    let merchant_id = merchant_of(&auth)?;
    let cursor = match params.cursor.as_deref() {
        Some(raw) => Some(
            Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?,
        ),
        None => None,
    };
    let page = api_keys::list_active_page(&state.db, merchant_id, params.merchant_limit(), cursor)
        .await
        .map_err(internal)?;
    Ok(Json(page))
}

/// Revoking is idempotent from the caller's side only in the sense that a
/// second call 404s: the key is already not a credential, which is what the
/// caller wanted.
pub async fn revoke(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ApiKey>> {
    let merchant_id = merchant_of(&auth)?;
    let revoked = api_keys::revoke(&state.db, id, merchant_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| not_found(ErrorCode::InvalidParameters, "api key not found"))?;
    Ok(Json(revoked))
}

fn merchant_of(auth: &AuthUser) -> Result<Uuid, (StatusCode, Json<crate::error::ApiError>)> {
    auth.merchant_id.ok_or_else(|| {
        bad_request(
            ErrorCode::MerchantNotFound,
            "no merchant associated with this account",
        )
    })
}

fn map_error(err: ApiKeyError) -> (StatusCode, Json<crate::error::ApiError>) {
    match err {
        ApiKeyError::InvalidEnvironment => {
            bad_request_field("environment", "must be `test` or `live`")
        }
        ApiKeyError::LimitReached { limit } => conflict(
            ErrorCode::ApiKeyLimitReached,
            &format!("at most {limit} active api keys are allowed; revoke one before creating another"),
        ),
        other => internal(other),
    }
}
