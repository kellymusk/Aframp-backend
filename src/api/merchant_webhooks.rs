use axum::extract::{Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::auth::extractor::AuthUser;
use crate::error::{bad_request, bad_request_field, conflict, internal, ApiResult, ErrorCode};
use crate::pagination::Cursor;
use crate::services::merchant_webhooks::{
    self, MerchantWebhook, RegisterWebhookError, DEFAULT_LIST_LIMIT, MAX_LIST_LIMIT,
};
use crate::AppState;

#[derive(Deserialize)]
pub struct RegisterWebhookRequest {
    pub url: String,
}

#[derive(Deserialize)]
pub struct ListWebhooksQuery {
    /// Opaque cursor returned as `next_cursor` by a previous page.
    pub cursor: Option<String>,
    /// Maximum number of webhooks to return (defaults to 50, capped at 100).
    pub limit: Option<i64>,
}

#[derive(Serialize)]
pub struct ListWebhooksResponse {
    pub data: Vec<MerchantWebhook>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// Register a URL to receive this merchant's outbound events
/// (`payment.confirmed`), signed with `X-Aframp-Signature`.
pub async fn create(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(req): Json<RegisterWebhookRequest>,
) -> ApiResult<Json<MerchantWebhook>> {
    let merchant_id = auth.merchant_id.ok_or_else(|| {
        bad_request(
            ErrorCode::MerchantNotFound,
            "no merchant associated with this account",
        )
    })?;

    let webhook = merchant_webhooks::register(
        &state.db,
        merchant_id,
        &req.url,
        state.webhook_allow_private_targets,
    )
    .await
    .map_err(|e| match e {
        RegisterWebhookError::InvalidUrl | RegisterWebhookError::PrivateTarget => {
            bad_request_field("url", &e.to_string())
        }
        RegisterWebhookError::AlreadyRegistered => {
            conflict(ErrorCode::InvalidParameters, &e.to_string())
        }
        RegisterWebhookError::Database(e) => internal(e),
    })?;
    Ok(Json(webhook))
}

/// List this merchant's registered webhooks with cursor-based pagination.
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ListWebhooksQuery>,
) -> ApiResult<Json<ListWebhooksResponse>> {
    let merchant_id = auth.merchant_id.ok_or_else(|| {
        bad_request(
            ErrorCode::MerchantNotFound,
            "no merchant associated with this account",
        )
    })?;

    let limit = query
        .limit
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .clamp(1, MAX_LIST_LIMIT);

    // Decode the opaque cursor up front so the query can compare
    // `(created_at, id)` directly instead of looking the cursor row up again.
    let cursor = match query.cursor.as_deref() {
        Some(raw) => {
            let c = Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?;
            Some((c.created_at, c.id))
        }
        None => None,
    };

    let mut webhooks = merchant_webhooks::list(&state.db, merchant_id, cursor, Some(limit))
        .await
        .map_err(internal)?;

    let has_more = webhooks.len() as i64 > limit;
    webhooks.truncate(limit as usize);
    let next_cursor = if has_more {
        webhooks.last().map(|w| {
            Cursor {
                created_at: w.created_at,
                id: w.id,
            }
            .encode()
        })
    } else {
        None
    };

    Ok(Json(ListWebhooksResponse {
        data: webhooks,
        next_cursor,
        has_more,
    }))
}
