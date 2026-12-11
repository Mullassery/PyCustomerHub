use pch_core::EventEnvelope;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

pub async fn persist_event(
    pool: &PgPool,
    envelope: &EventEnvelope,
    profile_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO events (id, tenant_id, event_type, schema_name, schema_version, identity, context, data, profile_id, received_at, occurred_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now(), $10)
        ON CONFLICT (id) DO NOTHING
        "#,
    )
    .bind(envelope.event_id)
    .bind(envelope.tenant_id.0)
    .bind(&envelope.event_type)
    .bind(&envelope.schema.name)
    .bind(&envelope.schema.version)
    .bind(serde_json::to_value(&envelope.identity).expect("identity claims always serialize"))
    .bind(&envelope.context)
    .bind(&envelope.data)
    .bind(profile_id)
    .bind(envelope.timestamp)
    .execute(pool)
    .await?;
    Ok(())
}

/// Postgres text cannot hold NUL, and an event with one must still be storable
/// as a dead letter.
fn without_nul(value: &mut Value) {
    match value {
        Value::String(s) if s.contains('\0') => *s = s.replace('\0', "\u{FFFD}"),
        Value::Array(items) => items.iter_mut().for_each(without_nul),
        Value::Object(map) => {
            *map = std::mem::take(map)
                .into_iter()
                .map(|(key, mut value)| {
                    without_nul(&mut value);
                    (key.replace('\0', "\u{FFFD}"), value)
                })
                .collect()
        }
        _ => {}
    }
}

pub async fn persist_dead_letter(
    pool: &PgPool,
    envelope: &EventEnvelope,
    reason: &str,
) -> Result<(), sqlx::Error> {
    let mut raw_payload = serde_json::to_value(envelope).expect("envelope always serializes");
    without_nul(&mut raw_payload);
    let text = |s: &str| s.replace('\0', "\u{FFFD}");
    sqlx::query(
        r#"
        INSERT INTO dead_letter_events (id, tenant_id, event_id, schema_name, schema_version, source, reason, raw_payload, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())
        ON CONFLICT (event_id) DO NOTHING
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(envelope.tenant_id.0)
    .bind(envelope.event_id)
    .bind(text(&envelope.schema.name))
    .bind(text(&envelope.schema.version))
    .bind(text(&envelope.source.name))
    .bind(text(reason))
    .bind(raw_payload)
    .execute(pool)
    .await?;
    Ok(())
}
