use pch_merge_policy::{
    apply_policy, is_empty_value, FieldCandidate, MergePolicy, MergePolicyError,
};

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// The existing value already wins under the policy; nothing to write.
    /// `rejected` is the incoming value when it genuinely disagreed.
    Unchanged { rejected: Option<FieldCandidate> },
    /// The incoming value wins and should be persisted. `displaced` is the
    /// previous value when it genuinely disagreed.
    Updated {
        winner: FieldCandidate,
        displaced: Option<FieldCandidate>,
    },
}

/// Two values disagree when both say something and say different things;
/// an empty value or a repeat is not a conflict worth recording.
pub fn is_conflict(a: &FieldCandidate, b: &FieldCandidate) -> bool {
    a.value != b.value && !is_empty_value(&a.value) && !is_empty_value(&b.value)
}

/// `field` is `"{mixin_key}.{field_path}"`, used by field-level policies.
pub fn decide(
    policy: &MergePolicy,
    field: &str,
    existing: Option<FieldCandidate>,
    incoming: FieldCandidate,
) -> Result<Decision, MergePolicyError> {
    let Some(existing) = existing else {
        return Ok(Decision::Updated {
            winner: incoming,
            displaced: None,
        });
    };

    let candidates = vec![existing.clone(), incoming.clone()];
    let winner = apply_policy(policy, field, &candidates)?.expect("candidates is non-empty");
    let conflict = is_conflict(&existing, &incoming);

    if *winner == existing {
        Ok(Decision::Unchanged {
            rejected: conflict.then_some(incoming),
        })
    } else {
        Ok(Decision::Updated {
            winner: incoming,
            displaced: conflict.then_some(existing),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use pch_merge_policy::Strategy;
    use uuid::Uuid;

    const FIELD: &str = "core/person@1.0.first_name";

    fn policy() -> MergePolicy {
        MergePolicy {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4(),
            name: "test".into(),
            strategy: Strategy::LatestTimestamp,
            config: serde_json::json!({}),
            version: 1,
            created_at: Utc::now(),
        }
    }

    fn candidate(source: &str, source_type: &str, value: &str, age_secs: i64) -> FieldCandidate {
        FieldCandidate {
            source: source.into(),
            source_type: source_type.into(),
            value: serde_json::json!(value),
            observed_at: Utc::now() - Duration::seconds(age_secs),
        }
    }

    #[test]
    fn no_existing_value_always_updates() {
        let incoming = candidate("web-sdk", "web", "Jane", 0);
        assert_eq!(
            decide(&policy(), FIELD, None, incoming.clone()).unwrap(),
            Decision::Updated {
                winner: incoming,
                displaced: None
            }
        );
    }

    #[test]
    fn newer_incoming_value_updates_and_reports_what_it_displaced() {
        let existing = candidate("squid-webhook", "squid-crm", "old", 60);
        let incoming = candidate("web-sdk", "web", "new", 0);
        assert_eq!(
            decide(&policy(), FIELD, Some(existing.clone()), incoming.clone()).unwrap(),
            Decision::Updated {
                winner: incoming,
                displaced: Some(existing)
            }
        );
    }

    #[test]
    fn older_incoming_value_is_unchanged_and_reported() {
        let existing = candidate("squid-webhook", "squid-crm", "current", 0);
        let incoming = candidate("web-sdk", "web", "stale", 60);
        assert_eq!(
            decide(&policy(), FIELD, Some(existing), incoming.clone()).unwrap(),
            Decision::Unchanged {
                rejected: Some(incoming)
            }
        );
    }

    #[test]
    fn default_policy_keeps_crm_value_against_a_newer_app_value() {
        let policy = MergePolicy::default_for_tenant(Uuid::new_v4());
        let crm = candidate("squid-webhook", "squid-crm", "Janet", 3600);
        let app = candidate("ios-sdk", "ios", "Jan", 0);
        assert_eq!(
            decide(&policy, FIELD, Some(crm), app.clone()).unwrap(),
            Decision::Unchanged {
                rejected: Some(app)
            }
        );
    }

    #[test]
    fn repeats_and_empty_values_are_not_conflicts() {
        let a = candidate("squid-webhook", "squid-crm", "Jane", 60);
        let same = candidate("web-sdk", "web", "Jane", 0);
        let empty = candidate("web-sdk", "web", "", 0);
        assert!(!is_conflict(&a, &same));
        assert!(!is_conflict(&a, &empty));
        assert_eq!(
            decide(&policy(), FIELD, Some(a), empty).unwrap(),
            Decision::Unchanged { rejected: None }
        );
    }
}
