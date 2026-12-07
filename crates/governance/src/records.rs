//! Canonical consent records per profile, and the activation-time gate.
//!
//! `PCH_CONSENT_MODE` selects the behaviour:
//!
//! * `legacy` (default): a consent-gated action needs a current `granted`
//!   consent event for its purpose (`POST /consent`), as before.
//! * `canonical`: actions that map to a pyconsent purpose are checked against
//!   the latest `consent.v1` record of every CMP subject linked to the profile;
//!   all of them must permit it. No record is UNKNOWN, which blocks. A
//!   withdrawn record blocks every consent-gated action, including channels
//!   the canonical taxonomy does not name (SMS, push, WhatsApp), which keep
//!   the legacy per-purpose check.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::canonical::{self, ConsentRecord, Context, Decision, Outcome, Target};
use crate::mapping::consent_purpose_for_action;
use crate::model::Reason;
use crate::repo::{ConsentRepo, GovernanceError, PgGovernanceRepo};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentMode {
    Legacy,
    Canonical,
}

impl ConsentMode {
    /// From `PCH_CONSENT_MODE` (`legacy` | `canonical`); unset is legacy.
    pub fn from_env() -> Self {
        match std::env::var("PCH_CONSENT_MODE").ok().as_deref() {
            Some("canonical") => ConsentMode::Canonical,
            _ => ConsentMode::Legacy,
        }
    }
}

/// The pyconsent purpose an action needs in canonical mode. `None` means the
/// canonical taxonomy has no purpose for it; the legacy check then applies.
/// Actions an Art. 21(2) objection to direct marketing stops, including
/// profiling for it.
pub fn is_direct_marketing_action(action: &str) -> bool {
    matches!(
        action,
        "EMAIL_MARKETING"
            | "SMS_MARKETING"
            | "PUSH_MARKETING"
            | "WHATSAPP_MARKETING"
            | "PERSONALIZATION"
            | "ADVERTISING"
            | "CROSS_SITE_TARGETING"
            | "THIRD_PARTY_EXPORT"
    )
}

/// Which restriction scopes block `action`.
pub fn restriction_blocks(scope: &str, action: &str) -> bool {
    match scope {
        "all" => true,
        "direct_marketing" => is_direct_marketing_action(action),
        other => other == action,
    }
}

pub fn canonical_purpose_for_action(action: &str) -> Option<&'static str> {
    match action {
        "EMAIL_MARKETING" => Some("marketing_email"),
        "PERSONALIZATION" => Some("personalization"),
        "ADVERTISING" | "CROSS_SITE_TARGETING" => Some("advertising"),
        "THIRD_PARTY_EXPORT" => Some("sale_sharing"),
        "ANALYTICS" => Some("analytics"),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordWrite {
    Applied,
    Duplicate,
}

/// Most restrictive decision over several subjects' latest records. With no
/// record at all, the result is pyconsent's `no_record` (UNKNOWN).
pub fn decide(
    records: &[ConsentRecord],
    purpose: &str,
    vendor: Option<&str>,
    now: DateTime<Utc>,
) -> Decision {
    let target = Target {
        vendor,
        purposes: &[],
    };
    let target = vendor.map(|_| &target);
    let policy = canonical::Policy::default();
    let ctx = Context {
        now,
        fetched_at: None,
        latest_known_revision: None,
    };
    if records.is_empty() {
        return canonical::evaluate(None, purpose, target, &policy, ctx);
    }
    let mut worst: Option<Decision> = None;
    for record in records {
        let decision = canonical::evaluate(Some(record), purpose, target, &policy, ctx);
        let rank = |d: &Decision| match d.outcome {
            Outcome::Deny => 3,
            Outcome::RequireRevalidation => 2,
            Outcome::Unknown => 1,
            Outcome::Allow | Outcome::Restrict => 0,
        };
        if worst.as_ref().is_none_or(|w| rank(&decision) > rank(w)) {
            worst = Some(decision);
        }
    }
    worst.expect("at least one record")
}

fn reason_for(purpose: &str, decision: &Decision) -> Option<Reason> {
    match decision.outcome {
        Outcome::Allow | Outcome::Restrict => None,
        Outcome::Deny => Some(Reason::ConsentDenied {
            purpose: purpose.to_string(),
            reason: decision.reason.to_string(),
        }),
        Outcome::Unknown | Outcome::RequireRevalidation => Some(Reason::ConsentUnknown {
            purpose: purpose.to_string(),
            reason: decision.reason.to_string(),
        }),
    }
}

/// Pure part of the gate: given the profile's latest records and its legacy
/// grant for the action's legacy purpose, why (if at all) is it blocked?
pub fn gate_reasons(
    mode: ConsentMode,
    action: &str,
    vendor: Option<&str>,
    records: &[ConsentRecord],
    legacy_granted: Option<bool>,
    now: DateTime<Utc>,
) -> Vec<Reason> {
    let legacy_purpose = consent_purpose_for_action(action);
    let canonical_purpose = canonical_purpose_for_action(action);
    let legacy_check = |reasons: &mut Vec<Reason>| {
        if let Some(purpose) = legacy_purpose {
            if legacy_granted != Some(true) {
                reasons.push(Reason::ConsentMissing {
                    purpose: purpose.to_string(),
                });
            }
        }
    };
    let mut reasons = Vec::new();
    match mode {
        ConsentMode::Legacy => legacy_check(&mut reasons),
        ConsentMode::Canonical => {
            if let Some(purpose) = canonical_purpose {
                if let Some(reason) = reason_for(purpose, &decide(records, purpose, vendor, now)) {
                    reasons.push(reason);
                }
            } else if legacy_purpose.is_some() {
                let withdrawn = records
                    .iter()
                    .any(|r| r.status == "withdrawn" || r.withdrawn_at.is_some_and(|w| w <= now));
                if withdrawn {
                    reasons.push(Reason::ConsentDenied {
                        purpose: legacy_purpose.unwrap_or_default().to_string(),
                        reason: "withdrawn".into(),
                    });
                } else {
                    legacy_check(&mut reasons);
                }
            }
        }
    }
    reasons
}

/// A record as returned to API callers.
#[derive(Debug, Clone, Serialize)]
pub struct StoredRecord {
    pub subject_id: String,
    pub consent_revision: i64,
    pub status: String,
    pub received_at: DateTime<Utc>,
    pub record: Value,
}

impl PgGovernanceRepo {
    /// Store a `consent.v1` record for a profile. Errors: invalid record,
    /// stale revision, or a subject already linked to another profile.
    pub async fn put_consent_record(
        &self,
        tenant_id: Uuid,
        profile_id: Uuid,
        raw: &Value,
    ) -> Result<(RecordWrite, i64), GovernanceError> {
        let record = canonical::parse_record(raw).map_err(GovernanceError::InvalidRecord)?;
        let mut tx = self.pool().begin().await?;

        let linked: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO consent_subjects (tenant_id, subject_id, profile_id) VALUES ($1, $2, $3)
             ON CONFLICT (tenant_id, subject_id) DO UPDATE SET tenant_id = EXCLUDED.tenant_id
             RETURNING profile_id",
        )
        .bind(tenant_id)
        .bind(&record.subject_id)
        .bind(profile_id)
        .fetch_optional(&mut *tx)
        .await?;
        if linked.is_some_and(|p| p != profile_id) {
            return Err(GovernanceError::SubjectLinkedElsewhere);
        }

        let held: Option<(i64, Value)> = sqlx::query_as(
            "SELECT consent_revision, record FROM consent_records
             WHERE tenant_id = $1 AND subject_id = $2
             ORDER BY consent_revision DESC LIMIT 1 FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(&record.subject_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((revision, held_raw)) = held {
            if record.consent_revision < revision {
                return Err(GovernanceError::StaleRecord { held: revision });
            }
            if record.consent_revision == revision {
                let same = canonical::parse_record(&held_raw).ok().as_ref() == Some(&record);
                tx.commit().await?;
                return if same {
                    Ok((RecordWrite::Duplicate, revision))
                } else {
                    Err(GovernanceError::StaleRecord { held: revision })
                };
            }
        }

        let inserted = sqlx::query(
            "INSERT INTO consent_records
                (id, tenant_id, subject_id, consent_id, consent_revision, status, record, received_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, now())
             ON CONFLICT (tenant_id, subject_id, consent_revision) DO NOTHING",
        )
        .bind(Uuid::new_v4())
        .bind(tenant_id)
        .bind(&record.subject_id)
        .bind(&record.consent_id)
        .bind(record.consent_revision)
        .bind(&record.status)
        .bind(raw)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 0 {
            // A concurrent writer stored this revision first.
            return Err(GovernanceError::StaleRecord {
                held: record.consent_revision,
            });
        }
        tx.commit().await?;
        Ok((RecordWrite::Applied, record.consent_revision))
    }

    /// The newest record of every subject linked to the profile.
    pub async fn latest_consent_records(
        &self,
        tenant_id: Uuid,
        profile_id: Uuid,
    ) -> Result<Vec<ConsentRecord>, GovernanceError> {
        let rows: Vec<(Value,)> = sqlx::query_as(
            "SELECT DISTINCT ON (r.subject_id) r.record
             FROM consent_records r
             JOIN consent_subjects s ON s.tenant_id = r.tenant_id AND s.subject_id = r.subject_id
             WHERE s.tenant_id = $1 AND s.profile_id = $2
             ORDER BY r.subject_id, r.consent_revision DESC",
        )
        .bind(tenant_id)
        .bind(profile_id)
        .fetch_all(self.pool())
        .await?;
        // Records were validated on write. One that no longer parses is an
        // error, so the caller's gate fails closed rather than skipping it.
        rows.into_iter()
            .map(|(raw,)| canonical::parse_record(&raw).map_err(GovernanceError::InvalidRecord))
            .collect()
    }

    /// Every record (all revisions) of every subject linked to the profile.
    pub async fn consent_record_history(
        &self,
        tenant_id: Uuid,
        profile_id: Uuid,
    ) -> Result<Vec<StoredRecord>, GovernanceError> {
        let rows: Vec<(String, i64, String, DateTime<Utc>, Value)> = sqlx::query_as(
            "SELECT r.subject_id, r.consent_revision, r.status, r.received_at, r.record
             FROM consent_records r
             JOIN consent_subjects s ON s.tenant_id = r.tenant_id AND s.subject_id = r.subject_id
             WHERE s.tenant_id = $1 AND s.profile_id = $2
             ORDER BY r.subject_id, r.consent_revision",
        )
        .bind(tenant_id)
        .bind(profile_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(subject_id, consent_revision, status, received_at, record)| StoredRecord {
                    subject_id,
                    consent_revision,
                    status,
                    received_at,
                    record,
                },
            )
            .collect())
    }

    /// Why `action` to a destination of `vendor` is blocked for this profile,
    /// under the configured [`ConsentMode`]. Empty means consent allows it.
    pub async fn consent_gate(
        &self,
        tenant_id: Uuid,
        profile_id: Uuid,
        action: &str,
        vendor: Option<&str>,
    ) -> Result<Vec<Reason>, GovernanceError> {
        let scopes: Vec<String> = sqlx::query_scalar(
            "SELECT scope FROM processing_restrictions WHERE tenant_id = $1 AND profile_id = $2 ORDER BY scope",
        )
        .bind(tenant_id)
        .bind(profile_id)
        .fetch_all(self.pool())
        .await?;
        let restricted: Vec<Reason> = scopes
            .into_iter()
            .filter(|scope| restriction_blocks(scope, action))
            .map(|scope| Reason::ProcessingRestricted { scope })
            .collect();
        if !restricted.is_empty() {
            return Ok(restricted);
        }
        let mode = ConsentMode::from_env();
        let records = match mode {
            ConsentMode::Canonical => self.latest_consent_records(tenant_id, profile_id).await?,
            ConsentMode::Legacy => Vec::new(),
        };
        let legacy_granted = match consent_purpose_for_action(action) {
            Some(purpose) => Some(
                self.get_current(tenant_id, profile_id, purpose)
                    .await?
                    .is_some_and(|s| s.granted),
            ),
            None => None,
        };
        Ok(gate_reasons(
            mode,
            action,
            vendor,
            &records,
            legacy_granted,
            Utc::now(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(subject: &str, status: &str, purposes: &str, vendors: &str) -> ConsentRecord {
        let withdrawn = if status == "withdrawn" {
            r#","withdrawn_at":"2026-01-02T00:00:00Z""#
        } else {
            ""
        };
        let raw = format!(
            r#"{{"schema":"consent.v1","consent_id":"c-{subject}","subject_id":"{subject}","source":"cmp",
            "policy_version":"p","consent_revision":1,"status":"{status}","purposes":{purposes},
            "vendors":{vendors},"collected_at":"2026-01-01T00:00:00Z",
            "effective_at":"2026-01-01T00:00:00Z"{withdrawn}}}"#
        );
        canonical::parse_record(&serde_json::from_str(&raw).unwrap()).unwrap()
    }

    fn now() -> DateTime<Utc> {
        "2026-06-01T00:00:00Z".parse().unwrap()
    }

    #[test]
    fn restriction_scopes() {
        assert!(restriction_blocks("all", "ANALYTICS"));
        assert!(restriction_blocks("direct_marketing", "EMAIL_MARKETING"));
        assert!(restriction_blocks("direct_marketing", "PERSONALIZATION"));
        assert!(!restriction_blocks("direct_marketing", "ANALYTICS"));
        assert!(restriction_blocks("ADVERTISING", "ADVERTISING"));
    }

    #[test]
    fn canonical_mapping() {
        assert_eq!(
            canonical_purpose_for_action("EMAIL_MARKETING"),
            Some("marketing_email")
        );
        assert_eq!(
            canonical_purpose_for_action("THIRD_PARTY_EXPORT"),
            Some("sale_sharing")
        );
        assert_eq!(canonical_purpose_for_action("SMS_MARKETING"), None);
        assert_eq!(canonical_purpose_for_action("DATA_ENRICHMENT"), None);
    }

    #[test]
    fn legacy_mode_is_unchanged() {
        let r = gate_reasons(
            ConsentMode::Legacy,
            "EMAIL_MARKETING",
            None,
            &[],
            Some(true),
            now(),
        );
        assert!(r.is_empty());
        let r = gate_reasons(
            ConsentMode::Legacy,
            "EMAIL_MARKETING",
            None,
            &[],
            Some(false),
            now(),
        );
        assert_eq!(
            r,
            vec![Reason::ConsentMissing {
                purpose: "email".into()
            }]
        );
        let r = gate_reasons(
            ConsentMode::Legacy,
            "DATA_ENRICHMENT",
            None,
            &[],
            None,
            now(),
        );
        assert!(r.is_empty());
    }

    #[test]
    fn canonical_no_record_blocks_even_with_legacy_grant() {
        let r = gate_reasons(
            ConsentMode::Canonical,
            "EMAIL_MARKETING",
            None,
            &[],
            Some(true),
            now(),
        );
        assert_eq!(
            r,
            vec![Reason::ConsentUnknown {
                purpose: "marketing_email".into(),
                reason: "no_record".into()
            }]
        );
    }

    #[test]
    fn canonical_checks_vendor() {
        let rec = record(
            "s1",
            "active",
            r#"{"advertising":"granted"}"#,
            r#"{"meta":"denied"}"#,
        );
        let r = gate_reasons(
            ConsentMode::Canonical,
            "ADVERTISING",
            Some("meta"),
            std::slice::from_ref(&rec),
            None,
            now(),
        );
        assert_eq!(
            r,
            vec![Reason::ConsentDenied {
                purpose: "advertising".into(),
                reason: "vendor_denied".into()
            }]
        );
        let r = gate_reasons(
            ConsentMode::Canonical,
            "ADVERTISING",
            None,
            &[rec],
            None,
            now(),
        );
        assert!(r.is_empty());
    }

    #[test]
    fn merged_subjects_most_restrictive_wins() {
        let granted = record("s1", "active", r#"{"marketing_email":"granted"}"#, "{}");
        let denied = record("s2", "active", r#"{"marketing_email":"denied"}"#, "{}");
        let r = gate_reasons(
            ConsentMode::Canonical,
            "EMAIL_MARKETING",
            None,
            &[granted.clone(), denied],
            Some(true),
            now(),
        );
        assert_eq!(
            r,
            vec![Reason::ConsentDenied {
                purpose: "marketing_email".into(),
                reason: "purpose_denied".into()
            }]
        );
        assert!(gate_reasons(
            ConsentMode::Canonical,
            "EMAIL_MARKETING",
            None,
            &[granted],
            None,
            now()
        )
        .is_empty());
    }

    #[test]
    fn withdrawal_blocks_channels_outside_the_taxonomy() {
        let withdrawn = record("s1", "withdrawn", r#"{"marketing_email":"granted"}"#, "{}");
        let r = gate_reasons(
            ConsentMode::Canonical,
            "SMS_MARKETING",
            None,
            &[withdrawn],
            Some(true),
            now(),
        );
        assert_eq!(
            r,
            vec![Reason::ConsentDenied {
                purpose: "sms".into(),
                reason: "withdrawn".into()
            }]
        );
        // Without a withdrawal, SMS keeps the legacy per-purpose check.
        let r = gate_reasons(
            ConsentMode::Canonical,
            "SMS_MARKETING",
            None,
            &[],
            Some(true),
            now(),
        );
        assert!(r.is_empty());
    }
}
