use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Merge strategies (Section 10). `ConfidenceWeighted` and `Custom` are
/// named for forward compatibility only: a policy using one is rejected when
/// it is registered, and applying one returns `NotImplemented` rather than
/// silently behaving like a different strategy.
///
/// JSON uses the same `SCREAMING_SNAKE_CASE` names as the database; the
/// Rust variant names are accepted too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "SCREAMING_SNAKE_CASE")]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Strategy {
    #[serde(alias = "SourcePriority")]
    SourcePriority,
    #[serde(alias = "LatestTimestamp")]
    LatestTimestamp,
    #[serde(alias = "EarliestTimestamp")]
    EarliestTimestamp,
    #[serde(alias = "MostTrustedSource")]
    MostTrustedSource,
    #[serde(alias = "ConfidenceWeighted")]
    ConfidenceWeighted,
    #[serde(alias = "FieldLevel")]
    FieldLevel,
    #[serde(alias = "Custom")]
    Custom,
}

impl Strategy {
    pub fn is_implemented(self) -> bool {
        !matches!(self, Strategy::ConfidenceWeighted | Strategy::Custom)
    }

    /// The database / JSON name, e.g. `SOURCE_PRIORITY`.
    pub fn as_str(self) -> &'static str {
        match self {
            Strategy::SourcePriority => "SOURCE_PRIORITY",
            Strategy::LatestTimestamp => "LATEST_TIMESTAMP",
            Strategy::EarliestTimestamp => "EARLIEST_TIMESTAMP",
            Strategy::MostTrustedSource => "MOST_TRUSTED_SOURCE",
            Strategy::ConfidenceWeighted => "CONFIDENCE_WEIGHTED",
            Strategy::FieldLevel => "FIELD_LEVEL",
            Strategy::Custom => "CUSTOM",
        }
    }
}

/// Source groups a policy can name with `@crm`, `@streaming` or `@other`,
/// so it does not have to list every SDK or connector by name.
///
/// Grouping is by the event's `source.type`: anything with `crm` in it is a
/// CRM; the device and tracking SDKs (`web`, `ios`, `android`,
/// `http-tracking`) are streaming; the rest (back-office imports, server
/// integrations) are other.
pub fn source_group(source_type: &str) -> &'static str {
    let kind = source_type.to_ascii_lowercase();
    if kind.contains("crm") {
        "crm"
    } else if matches!(
        kind.as_str(),
        "web" | "ios" | "android" | "http-tracking" | "mobile" | "js"
    ) {
        "streaming"
    } else {
        "other"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct MergePolicy {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub name: String,
    pub strategy: Strategy,
    /// Strategy-specific config, e.g. `{"sources": ["crm", "commerce", "mobile"]}`
    /// for `SourcePriority`.
    pub config: serde_json::Value,
    pub version: i32,
    pub created_at: DateTime<Utc>,
}

impl MergePolicy {
    /// The implicit policy used when a tenant hasn't configured one: the
    /// CRM is the system of record, then other server-side sources, then
    /// the web and mobile streams; within a group the most recent change
    /// wins. A busy device stream therefore never overwrites what the CRM
    /// says, but still fills fields the CRM leaves empty.
    pub fn default_for_tenant(tenant_id: Uuid) -> Self {
        Self {
            id: Uuid::nil(),
            tenant_id,
            name: "default".to_string(),
            strategy: Strategy::SourcePriority,
            config: serde_json::json!({ "sources": ["@crm", "@other", "@streaming"] }),
            version: 0,
            created_at: Utc::now(),
        }
    }
}

/// One value observed for a profile field, from one source event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldCandidate {
    /// The source's name, e.g. `squid-webhook` or `ios-sdk`.
    pub source: String,
    /// The source's type, e.g. `squid-crm` or `ios`; empty when unknown
    /// (provenance written before this was recorded).
    #[serde(default)]
    pub source_type: String,
    pub value: serde_json::Value,
    /// When the source says the value was true (the event's timestamp),
    /// not when it reached us, so a delayed sync cannot look newer than it is.
    pub observed_at: DateTime<Utc>,
}

impl FieldCandidate {
    /// Whether a policy entry names this candidate: its source name, its
    /// source type, or its group (`@crm`, `@streaming`, `@other`).
    pub fn matches(&self, entry: &str) -> bool {
        match entry.strip_prefix('@') {
            Some(group) => !self.source_type.is_empty() && source_group(&self.source_type) == group,
            None => {
                entry == self.source || (!self.source_type.is_empty() && entry == self.source_type)
            }
        }
    }
}
