//! Data-subject request tasks from PyDSR (`dsr-task.v1`).
//!
//! `POST /v1/dsr/tasks?tenant_id=<uuid>` carries one system's part of a
//! request, signed with `X-DSR-Signature: t=<unix>,v1=<hex HMAC-SHA256 of
//! "<t>." + body>` under `PCH_DSR_SECRET`. The route sits outside the API key
//! gate (PyDSR authenticates by signature) and fails closed: with no secret
//! configured it answers 503.
//!
//! The subject is found through its identifiers (hashed exactly as identity
//! resolution hashes them), its CMP subject id (`consent_subjects`), or an
//! explicit `profile_id` identifier. The answer is PyDSR's outcome:
//!
//! * `erasure`: every row for the subject's profiles is deleted in one
//!   transaction, and their identity hashes, plus those of the identifiers
//!   in the task, are kept in `erased_identities`, so the worker drops later
//!   events for them instead of recreating the profile. `identity_audit`
//!   is kept: it holds only hashes and profile ids, and is the record that a
//!   link or merge happened.
//! * `access` / `portability`: the subject's profile, identities, events,
//!   consent, audiences, journeys and messages, as JSON in `data`.
//! * `rectification`: keys `"<mixin_key>:<field>"`, e.g.
//!   `"core/person@1.0:first_name"`, set on the profile.
//! * `restriction`: Art. 18; the consent gate blocks every action.
//! * `objection`: Art. 21; scope `direct_marketing` (default) or an action.
//!
//! Nothing personal is written to logs or `dsr_task_log`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::Sha256;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::state::AppState;

const SECRET_ENV: &str = "PCH_DSR_SECRET";
const TOLERANCE_SECS: i64 = 300;

#[derive(Debug, Deserialize)]
pub struct TenantQuery {
    pub tenant_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub struct DsrTask {
    pub schema: String,
    pub task_id: String,
    pub request_id: String,
    pub request_type: String,
    pub subject_id: String,
    #[serde(default)]
    pub identifiers: BTreeMap<String, String>,
    #[serde(default)]
    pub rectification: Map<String, Value>,
    #[serde(default)]
    pub scope: Vec<String>,
}

/// Check a PyDSR `X-DSR-Signature` header (`t=<unix>,v1=<hex>`).
pub fn verify_signature(secret: &[u8], header: &str, body: &[u8], now: i64) -> bool {
    let mut t = None;
    let mut v1 = None;
    for part in header.split(',') {
        match part.trim().split_once('=') {
            Some(("t", value)) => t = value.parse::<i64>().ok(),
            Some(("v1", value)) => v1 = hex::decode(value).ok(),
            _ => {}
        }
    }
    let (Some(t), Some(given)) = (t, v1) else {
        return false;
    };
    if (now - t).abs() > TOLERANCE_SECS {
        return false;
    }
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else {
        return false;
    };
    mac.update(format!("{t}.").as_bytes());
    mac.update(body);
    mac.verify_slice(&given).is_ok()
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub async fn task(
    State(state): State<AppState>,
    Query(q): Query<TenantQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(secret) = env::var(SECRET_ENV).ok().filter(|s| !s.is_empty()) else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "DSR tasks are not configured; set PCH_DSR_SECRET",
        );
    };
    let signature = headers
        .get("x-dsr-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_signature(
        secret.as_bytes(),
        signature,
        &body,
        chrono::Utc::now().timestamp(),
    ) {
        return error(StatusCode::UNAUTHORIZED, "invalid or stale X-DSR-Signature");
    }
    let task: DsrTask = match serde_json::from_slice(&body) {
        Ok(task) => task,
        Err(_) => return error(StatusCode::BAD_REQUEST, "body is not a dsr-task.v1"),
    };
    if task.schema != "dsr-task.v1" {
        return error(StatusCode::BAD_REQUEST, "unsupported schema");
    }
    match handle(&state.pool, q.tenant_id, &task).await {
        Ok((answer, profiles)) => {
            let outcome = answer["outcome"].as_str().unwrap_or("failed").to_string();
            let detail = answer
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Err(e) = log_task(
                &state.pool,
                q.tenant_id,
                &task,
                &outcome,
                detail.as_deref(),
                profiles,
            )
            .await
            {
                tracing::error!(request_id = %task.request_id, error = %e, "dsr task log failed");
            }
            tracing::info!(request_id = %task.request_id, request_type = %task.request_type, %outcome, profiles, "dsr task handled");
            (StatusCode::OK, Json(answer)).into_response()
        }
        Err(e) => {
            tracing::error!(request_id = %task.request_id, error = %e, "dsr task failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "dsr task failed; retry")
        }
    }
}

async fn log_task(
    pool: &PgPool,
    tenant_id: Uuid,
    task: &DsrTask,
    outcome: &str,
    detail: Option<&str>,
    profiles: usize,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO dsr_task_log (id, tenant_id, request_id, task_id, request_type, outcome, detail, profiles)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(Uuid::new_v4())
    .bind(tenant_id)
    .bind(&task.request_id)
    .bind(&task.task_id)
    .bind(&task.request_type)
    .bind(outcome)
    .bind(detail)
    .bind(profiles as i32)
    .execute(pool)
    .await?;
    Ok(())
}

/// The identity hashes to look up for each identifier: the value as given,
/// trimmed, and (for email) lowercased, because PCH hashes values exactly as
/// they arrived.
pub fn identity_hashes(identifiers: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut out = BTreeSet::new();
    for (kind, value) in identifiers {
        if kind == "subject_id" || kind == "profile_id" || value.trim().is_empty() {
            continue;
        }
        let mut variants = vec![value.clone(), value.trim().to_string()];
        if kind == "email" {
            variants.push(value.trim().to_lowercase());
        }
        for v in variants {
            out.insert((kind.clone(), pch_identity::hash_value(kind, &v)));
        }
    }
    out.into_iter().collect()
}

async fn find_profiles(
    pool: &PgPool,
    tenant_id: Uuid,
    task: &DsrTask,
    hashes: &[(String, String)],
) -> Result<Vec<Uuid>, sqlx::Error> {
    let namespaces: Vec<&str> = hashes.iter().map(|(n, _)| n.as_str()).collect();
    let values: Vec<&str> = hashes.iter().map(|(_, h)| h.as_str()).collect();
    let mut subjects = vec![task.subject_id.clone()];
    if let Some(s) = task.identifiers.get("subject_id") {
        subjects.push(s.clone());
    }
    let explicit: Vec<Uuid> = task
        .identifiers
        .get("profile_id")
        .and_then(|p| Uuid::parse_str(p.trim()).ok())
        .into_iter()
        .collect();
    sqlx::query_scalar(
        r#"
        SELECT profile_id FROM identity_nodes
         WHERE tenant_id = $1 AND (namespace, value_hash) IN (SELECT * FROM UNNEST($2::text[], $3::text[]))
        UNION
        SELECT profile_id FROM consent_subjects WHERE tenant_id = $1 AND subject_id = ANY($4)
        UNION
        SELECT id FROM profiles WHERE tenant_id = $1 AND id = ANY($5)
        "#,
    )
    .bind(tenant_id)
    .bind(&namespaces)
    .bind(&values)
    .bind(&subjects)
    .bind(&explicit)
    .fetch_all(pool)
    .await
}

async fn handle(
    pool: &PgPool,
    tenant_id: Uuid,
    task: &DsrTask,
) -> Result<(Value, usize), sqlx::Error> {
    let hashes = identity_hashes(&task.identifiers);
    let profiles = find_profiles(pool, tenant_id, task, &hashes).await?;
    let n = profiles.len();
    let answer = match task.request_type.as_str() {
        "erasure" => {
            erase(pool, tenant_id, task, &profiles, &hashes).await?;
            if profiles.is_empty() {
                json!({"outcome": "not_found", "detail": "tombstoned"})
            } else {
                json!({"outcome": "done", "detail": format!("profiles:{n}")})
            }
        }
        _ if profiles.is_empty() => json!({"outcome": "not_found"}),
        "access" | "portability" => {
            json!({"outcome": "done", "data": export(pool, tenant_id, &profiles).await?})
        }
        "rectification" => rectify(pool, tenant_id, &profiles, &task.rectification).await?,
        "restriction" => {
            restrict(
                pool,
                tenant_id,
                &profiles,
                &["all".to_string()],
                &task.request_id,
            )
            .await?;
            json!({"outcome": "done", "detail": "restricted:all"})
        }
        "objection" => {
            let scope = if task.scope.is_empty() {
                vec!["direct_marketing".to_string()]
            } else {
                task.scope.clone()
            };
            restrict(pool, tenant_id, &profiles, &scope, &task.request_id).await?;
            json!({"outcome": "done", "detail": format!("objection:{}", scope.join("+"))})
        }
        "automated_decision_review" => {
            json!({"outcome": "not_found", "detail": "no_automated_decisions"})
        }
        _ => json!({"outcome": "failed", "detail": "unsupported_request_type"}),
    };
    Ok((answer, n))
}

async fn erase(
    pool: &PgPool,
    tenant_id: Uuid,
    task: &DsrTask,
    profiles: &[Uuid],
    hashes: &[(String, String)],
) -> Result<(), sqlx::Error> {
    let mut tx: Transaction<'_, Postgres> = pool.begin().await?;
    let namespaces: Vec<&str> = hashes.iter().map(|(n, _)| n.as_str()).collect();
    let values: Vec<&str> = hashes.iter().map(|(_, h)| h.as_str()).collect();

    // Tombstones first: the profile's own identity hashes and the task's.
    sqlx::query(
        "INSERT INTO erased_identities (tenant_id, namespace, value_hash, request_id)
         SELECT $1, namespace, value_hash, $3 FROM identity_nodes
          WHERE tenant_id = $1 AND profile_id = ANY($2)
         ON CONFLICT DO NOTHING",
    )
    .bind(tenant_id)
    .bind(profiles)
    .bind(&task.request_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO erased_identities (tenant_id, namespace, value_hash, request_id)
         SELECT $1, n, h, $4 FROM UNNEST($2::text[], $3::text[]) AS t(n, h)
         ON CONFLICT DO NOTHING",
    )
    .bind(tenant_id)
    .bind(&namespaces)
    .bind(&values)
    .bind(&task.request_id)
    .execute(&mut *tx)
    .await?;

    let by_profile = [
        "DELETE FROM journey_run_events WHERE run_id IN (SELECT id FROM journey_runs WHERE tenant_id = $1 AND profile_id = ANY($2))",
        "DELETE FROM journey_runs WHERE tenant_id = $1 AND profile_id = ANY($2)",
        "DELETE FROM messages_sent WHERE tenant_id = $1 AND profile_id = ANY($2)",
        "DELETE FROM audience_membership_events WHERE tenant_id = $1 AND profile_id = ANY($2)",
        "DELETE FROM audience_memberships WHERE profile_id = ANY($2) AND $1 = $1",
        "DELETE FROM activation_log WHERE tenant_id = $1 AND profile_id = ANY($2)",
        "DELETE FROM consent_events WHERE tenant_id = $1 AND profile_id = ANY($2)",
        "DELETE FROM pyreverseetl_export_staging WHERE tenant_id = $1 AND profile_id = ANY($2)",
        "DELETE FROM events WHERE tenant_id = $1 AND profile_id = ANY($2)",
        "DELETE FROM profile_field_provenance WHERE profile_id = ANY($2) AND $1 = $1",
        "DELETE FROM processing_restrictions WHERE tenant_id = $1 AND profile_id = ANY($2)",
        "DELETE FROM identity_nodes WHERE tenant_id = $1 AND profile_id = ANY($2)",
    ];
    // Consent records of every CMP subject linked to these profiles, and of
    // the task's own subject id, go before the links themselves.
    sqlx::query(
        "DELETE FROM consent_records WHERE tenant_id = $1 AND (subject_id = $3 OR subject_id IN
           (SELECT subject_id FROM consent_subjects WHERE tenant_id = $1 AND profile_id = ANY($2)))",
    )
    .bind(tenant_id)
    .bind(profiles)
    .bind(&task.subject_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM consent_subjects WHERE tenant_id = $1 AND (profile_id = ANY($2) OR subject_id = $3)")
        .bind(tenant_id)
        .bind(profiles)
        .bind(&task.subject_id)
        .execute(&mut *tx)
        .await?;
    for sql in by_profile {
        sqlx::query(sql)
            .bind(tenant_id)
            .bind(profiles)
            .execute(&mut *tx)
            .await?;
    }
    // Events that failed validation never got a profile; match their raw
    // identity claims against the task's identifiers.
    for (kind, value) in &task.identifiers {
        if kind == "subject_id" || kind == "profile_id" {
            continue;
        }
        let mut variants = BTreeSet::from([value.clone(), value.trim().to_string()]);
        if kind == "email" {
            variants.insert(value.trim().to_lowercase());
        }
        for v in variants {
            sqlx::query(
                "DELETE FROM dead_letter_events WHERE tenant_id = $1 AND raw_payload->'identity' @> $2",
            )
            .bind(tenant_id)
            .bind(json!([{"namespace": kind, "value": v}]))
            .execute(&mut *tx)
            .await?;
        }
    }
    sqlx::query("DELETE FROM profiles WHERE tenant_id = $1 AND id = ANY($2)")
        .bind(tenant_id)
        .bind(profiles)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Erase whole profiles outside a PyDSR task, e.g. people found again in
/// an older backup after a restore. Same deletions as an erasure task.
pub(crate) async fn erase_profiles(
    pool: &PgPool,
    tenant_id: Uuid,
    request_id: &str,
    profiles: &[Uuid],
) -> Result<(), sqlx::Error> {
    let task = DsrTask {
        schema: "dsr-task.v1".into(),
        task_id: request_id.into(),
        request_id: request_id.into(),
        request_type: "erasure".into(),
        subject_id: String::new(),
        identifiers: BTreeMap::new(),
        rectification: Map::new(),
        scope: Vec::new(),
    };
    erase(pool, tenant_id, &task, profiles, &[]).await
}

async fn rows(
    pool: &PgPool,
    sql: &str,
    tenant_id: Uuid,
    profiles: &[Uuid],
) -> Result<Value, sqlx::Error> {
    let found: Vec<Value> = sqlx::query_scalar(sql)
        .bind(tenant_id)
        .bind(profiles)
        .fetch_all(pool)
        .await?;
    Ok(Value::Array(found))
}

async fn export(pool: &PgPool, tenant_id: Uuid, profiles: &[Uuid]) -> Result<Value, sqlx::Error> {
    Ok(json!({
        "profiles": rows(pool, "SELECT jsonb_build_object('id', id, 'attributes', mixins, 'created_at', created_at, 'updated_at', updated_at) FROM profiles WHERE tenant_id = $1 AND id = ANY($2) ORDER BY created_at", tenant_id, profiles).await?,
        "identities": rows(pool, "SELECT jsonb_build_object('namespace', namespace, 'source', source, 'first_seen_at', first_seen_at, 'last_seen_at', last_seen_at) FROM identity_nodes WHERE tenant_id = $1 AND profile_id = ANY($2) ORDER BY first_seen_at", tenant_id, profiles).await?,
        "events": rows(pool, "SELECT jsonb_build_object('event_type', event_type, 'occurred_at', occurred_at, 'identity', identity, 'context', context, 'data', data) FROM events WHERE tenant_id = $1 AND profile_id = ANY($2) ORDER BY occurred_at", tenant_id, profiles).await?,
        "consent_records": rows(pool, "SELECT record FROM consent_records WHERE tenant_id = $1 AND subject_id IN (SELECT subject_id FROM consent_subjects WHERE tenant_id = $1 AND profile_id = ANY($2)) ORDER BY consent_revision", tenant_id, profiles).await?,
        "consent_events": rows(pool, "SELECT to_jsonb(c) - 'tenant_id' FROM consent_events c WHERE tenant_id = $1 AND profile_id = ANY($2) ORDER BY created_at", tenant_id, profiles).await?,
        "audiences": rows(pool, "SELECT jsonb_build_object('audience', a.name, 'entered_at', m.entered_at, 'exited_at', m.exited_at) FROM audience_memberships m JOIN audiences a ON a.id = m.audience_id WHERE a.tenant_id = $1 AND m.profile_id = ANY($2)", tenant_id, profiles).await?,
        "journeys": rows(pool, "SELECT jsonb_build_object('journey_id', journey_id, 'status', status, 'started_at', started_at) FROM journey_runs WHERE tenant_id = $1 AND profile_id = ANY($2) ORDER BY started_at", tenant_id, profiles).await?,
        "messages": rows(pool, "SELECT to_jsonb(m) - 'tenant_id' FROM messages_sent m WHERE tenant_id = $1 AND profile_id = ANY($2) ORDER BY created_at", tenant_id, profiles).await?,
        "restrictions": rows(pool, "SELECT jsonb_build_object('scope', scope, 'created_at', created_at) FROM processing_restrictions WHERE tenant_id = $1 AND profile_id = ANY($2)", tenant_id, profiles).await?,
    }))
}

async fn rectify(
    pool: &PgPool,
    tenant_id: Uuid,
    profiles: &[Uuid],
    changes: &Map<String, Value>,
) -> Result<Value, sqlx::Error> {
    if changes.is_empty() {
        return Ok(json!({"outcome": "failed", "detail": "no_changes"}));
    }
    let mut parsed = Vec::new();
    for (key, value) in changes {
        match key.rsplit_once(':') {
            Some((mixin, field)) if !mixin.is_empty() && !field.is_empty() => {
                parsed.push((mixin.to_string(), field.to_string(), value.clone()))
            }
            _ => return Ok(json!({"outcome": "failed", "detail": "rectification_key_format"})),
        }
    }
    let mut tx = pool.begin().await?;
    for (mixin, field, value) in &parsed {
        sqlx::query(
            "UPDATE profiles SET updated_at = now(), mixins = jsonb_set(
                 CASE WHEN mixins ? $3 THEN mixins ELSE mixins || jsonb_build_object($3, '{}'::jsonb) END,
                 ARRAY[$3, $4], $5, true)
             WHERE tenant_id = $1 AND id = ANY($2)",
        )
        .bind(tenant_id)
        .bind(profiles)
        .bind(mixin)
        .bind(field)
        .bind(value)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE profile_field_provenance SET value = $4, source = 'dsr', source_type = 'dsr', applied_policy = 'dsr_rectification', updated_at = now()
             WHERE profile_id = ANY($1) AND mixin_key = $2 AND field_path = $3",
        )
        .bind(profiles)
        .bind(mixin)
        .bind(field)
        .bind(value)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(json!({"outcome": "done", "detail": format!("fields:{}", parsed.len())}))
}

async fn restrict(
    pool: &PgPool,
    tenant_id: Uuid,
    profiles: &[Uuid],
    scopes: &[String],
    request_id: &str,
) -> Result<(), sqlx::Error> {
    for scope in scopes {
        sqlx::query(
            "INSERT INTO processing_restrictions (tenant_id, profile_id, scope, request_id)
             SELECT $1, p, $3, $4 FROM UNNEST($2::uuid[]) AS p
             ON CONFLICT DO NOTHING",
        )
        .bind(tenant_id)
        .bind(profiles)
        .bind(scope)
        .bind(request_id)
        .execute(pool)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(secret: &[u8], body: &[u8], t: i64) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
        mac.update(format!("{t}.").as_bytes());
        mac.update(body);
        format!("t={t},v1={}", hex::encode(mac.finalize().into_bytes()))
    }

    #[test]
    fn signatures_match_pydsr() {
        // Produced by pydsr.sign(b"shared-secret", b'{"a":1}', timestamp=1000).
        let from_pydsr =
            "t=1000,v1=3e5d5dac3cdd1fe2aa15cde4037099d2f050940a00bc8441faff6a4c578ff645";
        let body = br#"{"a":1}"#;
        assert!(verify_signature(b"shared-secret", from_pydsr, body, 1000));
        let good = sign(b"shared-secret", body, 1000);
        assert!(verify_signature(b"shared-secret", &good, body, 1100));
        assert!(!verify_signature(
            b"shared-secret",
            &good,
            br#"{"a":2}"#,
            1100
        ));
        assert!(
            !verify_signature(b"shared-secret", &good, body, 2000),
            "stale"
        );
        assert!(!verify_signature(b"other", &good, body, 1100));
        assert!(!verify_signature(b"shared-secret", "garbage", body, 1100));
    }

    #[test]
    fn identity_hash_variants() {
        let ids = BTreeMap::from([
            ("email".to_string(), " Ada@Example.com".to_string()),
            ("subject_id".to_string(), "sub_1".to_string()),
        ]);
        let hashes = identity_hashes(&ids);
        assert_eq!(
            hashes.len(),
            3,
            "raw, trimmed and lowercased email; subject_id is not an identity"
        );
        assert!(hashes.contains(&(
            "email".into(),
            pch_identity::hash_value("email", "ada@example.com")
        )));
    }
}
