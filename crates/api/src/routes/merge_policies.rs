//! Merge policy management (Section 10): which source wins when the CRM, the
//! web and mobile streams and other sources disagree about a profile field.

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use pch_merge_policy::{validate_policy, MergePolicy, MergePolicyRepo, Strategy};

use crate::error::ApiError;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct RegisterMergePolicy {
    pub tenant_id: Uuid,
    pub name: String,
    pub strategy: Strategy,
    #[serde(default)]
    pub config: serde_json::Value,
}

/// Registers a new version of a policy; it becomes the tenant's active
/// policy for events processed from now on. Rejected up front if it could
/// not be applied, so ingestion never meets a broken policy.
pub async fn register_merge_policy(
    State(state): State<AppState>,
    Json(req): Json<RegisterMergePolicy>,
) -> Result<Json<MergePolicy>, ApiError> {
    if req.name.trim().is_empty() {
        return Err(ApiError::BadRequest("name is required".into()));
    }
    let config = if req.config.is_null() {
        serde_json::json!({})
    } else {
        req.config
    };
    let mut candidate = MergePolicy::default_for_tenant(req.tenant_id);
    candidate.strategy = req.strategy;
    candidate.config = config.clone();
    validate_policy(&candidate).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let policy = state
        .merge_policies
        .register(req.tenant_id, req.name.trim(), req.strategy, config)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(policy))
}

#[derive(Deserialize)]
pub struct TenantQuery {
    pub tenant_id: Uuid,
}

/// The policy in force for a tenant: the latest registered one, or the
/// built-in default (CRM first, then other server sources, then the web and
/// mobile streams) when none has been registered.
pub async fn get_active_merge_policy(
    State(state): State<AppState>,
    Query(q): Query<TenantQuery>,
) -> Result<Json<MergePolicy>, ApiError> {
    let policy = state
        .merge_policies
        .get_active(q.tenant_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(policy))
}
