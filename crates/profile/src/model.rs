use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The unified customer profile: a projection built from event streams via
/// mixin composition and a merge policy, not a hand-maintained record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Profile {
    pub id: Uuid,
    pub tenant_id: Uuid,
    /// `{"core/person@1.0": {"first_name": "Jane"}, "core/contact@1.0": {...}}`
    pub mixins: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Which source won a field, and from which event — the seed for full
/// lineage (Section 12). Only the winning value's provenance is kept in
/// this phase; a full "every observation" ledger is a later enhancement.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct FieldProvenance {
    pub profile_id: Uuid,
    pub mixin_key: String,
    pub field_path: String,
    pub value: serde_json::Value,
    pub source: String,
    /// The source's type (`squid-crm`, `web`, `ios`, ...); empty for values
    /// recorded before types were tracked.
    pub source_type: String,
    pub event_id: Uuid,
    pub applied_policy: String,
    /// When the winning value was observed at its source (the event time).
    pub updated_at: DateTime<Utc>,
}

/// Two sources disagreed on a field. Kept whichever side won, so a team can
/// see where the CRM and the device streams differ and tune the policy.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct FieldConflict {
    pub id: Uuid,
    pub profile_id: Uuid,
    pub mixin_key: String,
    pub field_path: String,
    pub winning_value: serde_json::Value,
    pub winning_source: String,
    pub winning_observed_at: DateTime<Utc>,
    pub losing_value: serde_json::Value,
    pub losing_source: String,
    pub losing_observed_at: DateTime<Utc>,
    pub applied_policy: String,
    /// `ingest` or `profile_merge`.
    pub reason: String,
    pub created_at: DateTime<Utc>,
}

/// Where a batch of field values came from.
#[derive(Debug, Clone)]
pub struct Observation<'a> {
    pub source: &'a str,
    pub source_type: &'a str,
    pub event_id: Uuid,
    /// The event's own timestamp, not the time it was processed.
    pub observed_at: DateTime<Utc>,
}

/// What folding one profile into another did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbsorbReport {
    /// Fields the surviving profile took from the merged one.
    pub fields_taken: usize,
    /// Fields where both profiles had different values.
    pub conflicts: usize,
    pub events_moved: u64,
}
