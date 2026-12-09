use std::cmp::Ordering;
use std::collections::HashMap;

use serde_json::Value;
use thiserror::Error;

use crate::model::{FieldCandidate, MergePolicy, Strategy};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MergePolicyError {
    #[error("merge strategy {0:?} is not implemented")]
    NotImplemented(Strategy),
    #[error("invalid merge policy config: {0}")]
    InvalidConfig(String),
}

/// One resolved rule: the strategy that decides a field and its settings.
#[derive(Debug, Clone, PartialEq)]
struct Rule {
    strategy: Strategy,
    /// `SOURCE_PRIORITY`: earlier in the list wins.
    sources: Vec<String>,
    /// `MOST_TRUSTED_SOURCE`: higher wins; unlisted sources score 0.
    trust: HashMap<String, f64>,
}

impl Rule {
    fn parse(strategy: Strategy, config: &Value) -> Result<Self, MergePolicyError> {
        if !matches!(
            strategy,
            Strategy::SourcePriority
                | Strategy::LatestTimestamp
                | Strategy::EarliestTimestamp
                | Strategy::MostTrustedSource
        ) {
            return Err(MergePolicyError::NotImplemented(strategy));
        }
        let sources = match config.get("sources") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| {
                    v.as_str().map(String::from).ok_or_else(|| {
                        MergePolicyError::InvalidConfig("`sources` must be strings".into())
                    })
                })
                .collect::<Result<_, _>>()?,
            Some(_) => {
                return Err(MergePolicyError::InvalidConfig(
                    "`sources` must be an array of source names".into(),
                ))
            }
        };
        let trust = match config.get("trust") {
            None | Some(Value::Null) => HashMap::new(),
            Some(Value::Object(map)) => map
                .iter()
                .map(|(source, v)| match v.as_f64() {
                    Some(score) if (0.0..=1.0).contains(&score) => Ok((source.clone(), score)),
                    _ => Err(MergePolicyError::InvalidConfig(format!(
                        "trust for `{source}` must be a number from 0 to 1"
                    ))),
                })
                .collect::<Result<_, _>>()?,
            Some(_) => {
                return Err(MergePolicyError::InvalidConfig(
                    "`trust` must map source names to numbers".into(),
                ))
            }
        };
        if strategy == Strategy::MostTrustedSource && trust.is_empty() {
            return Err(MergePolicyError::InvalidConfig(
                "MOST_TRUSTED_SOURCE needs a `trust` map".into(),
            ));
        }
        Ok(Self {
            strategy,
            sources,
            trust,
        })
    }

    /// `Less` means `a` should win over `b` on this rule's own criterion.
    fn compare(&self, a: &FieldCandidate, b: &FieldCandidate) -> Ordering {
        match self.strategy {
            Strategy::LatestTimestamp => b.observed_at.cmp(&a.observed_at),
            Strategy::EarliestTimestamp => a.observed_at.cmp(&b.observed_at),
            Strategy::SourcePriority => {
                let rank = |c: &FieldCandidate| {
                    self.sources
                        .iter()
                        .position(|s| c.matches(s))
                        .unwrap_or(self.sources.len())
                };
                rank(a).cmp(&rank(b))
            }
            Strategy::MostTrustedSource => {
                // Most specific entry wins: name, then type, then group.
                let score = |c: &FieldCandidate| {
                    let group = format!("@{}", crate::model::source_group(&c.source_type));
                    [c.source.as_str(), c.source_type.as_str(), group.as_str()]
                        .iter()
                        .filter(|key| {
                            !key.is_empty() && !(key.starts_with('@') && c.source_type.is_empty())
                        })
                        .find_map(|key| self.trust.get(*key).copied())
                        .unwrap_or(0.0)
                };
                score(b).total_cmp(&score(a))
            }
            _ => Ordering::Equal,
        }
    }
}

/// Parses a policy's per-field rules once.
#[derive(Debug, Clone)]
struct Compiled {
    default: Rule,
    fields: HashMap<String, Rule>,
    empty_values_overwrite: bool,
}

fn compile(policy: &MergePolicy) -> Result<Compiled, MergePolicyError> {
    let config = &policy.config;
    if !(config.is_object() || config.is_null()) {
        return Err(MergePolicyError::InvalidConfig(
            "config must be a JSON object".into(),
        ));
    }
    let empty_values_overwrite = match config.get("empty_values_overwrite") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(MergePolicyError::InvalidConfig(
                "`empty_values_overwrite` must be true or false".into(),
            ))
        }
    };
    if policy.strategy != Strategy::FieldLevel {
        return Ok(Compiled {
            default: Rule::parse(policy.strategy, config)?,
            fields: HashMap::new(),
            empty_values_overwrite,
        });
    }

    let default = match config.get("default") {
        None | Some(Value::Null) => Rule::parse(Strategy::LatestTimestamp, &Value::Null)?,
        Some(rule) => parse_rule_object(rule, "default")?,
    };
    let fields = match config.get("fields") {
        None | Some(Value::Null) => HashMap::new(),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(key, rule)| Ok((key.clone(), parse_rule_object(rule, key)?)))
            .collect::<Result<_, MergePolicyError>>()?,
        Some(_) => {
            return Err(MergePolicyError::InvalidConfig(
                "`fields` must map field keys to rules".into(),
            ))
        }
    };
    Ok(Compiled {
        default,
        fields,
        empty_values_overwrite,
    })
}

fn parse_rule_object(rule: &Value, key: &str) -> Result<Rule, MergePolicyError> {
    let strategy = rule
        .get("strategy")
        .cloned()
        .ok_or_else(|| MergePolicyError::InvalidConfig(format!("rule `{key}` needs a `strategy`")))
        .and_then(|s| {
            serde_json::from_value::<Strategy>(s).map_err(|_| {
                MergePolicyError::InvalidConfig(format!("rule `{key}` has an unknown strategy"))
            })
        })?;
    if strategy == Strategy::FieldLevel {
        return Err(MergePolicyError::InvalidConfig(format!(
            "rule `{key}` cannot itself be FIELD_LEVEL"
        )));
    }
    Rule::parse(strategy, rule)
}

impl Compiled {
    /// Exact `mixin_key.field_path`, then `mixin_key.*`, then the default.
    fn rule_for(&self, field: &str) -> &Rule {
        if let Some(rule) = self.fields.get(field) {
            return rule;
        }
        if let Some((mixin, _)) = field.rsplit_once('.') {
            if let Some(rule) = self.fields.get(&format!("{mixin}.*")) {
                return rule;
            }
        }
        &self.default
    }
}

/// Checks a policy before it is stored, so ingestion never meets a policy it
/// cannot apply.
pub fn validate_policy(policy: &MergePolicy) -> Result<(), MergePolicyError> {
    compile(policy).map(|_| ())
}

/// The strategy that decides `field` under `policy` (for provenance labels).
pub fn strategy_for_field(policy: &MergePolicy, field: &str) -> Result<Strategy, MergePolicyError> {
    Ok(compile(policy)?.rule_for(field).strategy)
}

/// The source name a data-subject rectification is written under.
pub const RECTIFICATION_SOURCE: &str = "dsr";

/// `null`, `""` (after trimming), `[]` and `{}` carry no information: a
/// source that sends one does not erase what another source said.
pub fn is_empty_value(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// Picks the winning candidate for one profile field.
///
/// `field` is `"{mixin_key}.{field_path}"`; only `FIELD_LEVEL` policies use it.
/// The result is deterministic whatever order candidates arrive in: ties on
/// the rule fall back to the latest observation, then the source name, then
/// the value, so replaying the same events always gives the same profile.
/// Returns `None` if there are no candidates.
pub fn apply_policy<'a>(
    policy: &MergePolicy,
    field: &str,
    candidates: &'a [FieldCandidate],
) -> Result<Option<&'a FieldCandidate>, MergePolicyError> {
    let compiled = compile(policy)?;
    let rule = compiled.rule_for(field);
    // A data-subject rectification holds against anything observed before
    // it, whatever the policy; only a later observation competes with it.
    let rectified_at = candidates
        .iter()
        .filter(|c| c.source == RECTIFICATION_SOURCE)
        .map(|c| c.observed_at)
        .max();
    let current: Vec<&FieldCandidate> = candidates
        .iter()
        .filter(|c| match rectified_at {
            Some(at) => {
                c.observed_at > at || (c.source == RECTIFICATION_SOURCE && c.observed_at == at)
            }
            None => true,
        })
        .collect();
    if let (Some(_), [only]) = (rectified_at, current.as_slice()) {
        return Ok(Some(*only));
    }
    let informative = current.iter().any(|c| !is_empty_value(&c.value));
    Ok(current
        .into_iter()
        .filter(|c| compiled.empty_values_overwrite || !informative || !is_empty_value(&c.value))
        .min_by(|a, b| {
            rule.compare(a, b)
                .then(b.observed_at.cmp(&a.observed_at))
                .then(a.source.cmp(&b.source))
                .then(a.value.to_string().cmp(&b.value.to_string()))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone, Utc};
    use serde_json::json;
    use uuid::Uuid;

    fn at(offset_secs: i64) -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + Duration::seconds(offset_secs)
    }

    fn candidate(source: &str, value: Value, offset_secs: i64) -> FieldCandidate {
        let source_type = match source {
            "crm" => "squid-crm",
            "web" => "web",
            "ios" => "ios",
            other => other,
        };
        FieldCandidate {
            source: source.to_string(),
            source_type: source_type.to_string(),
            value,
            observed_at: at(offset_secs),
        }
    }

    fn policy(strategy: Strategy, config: Value) -> MergePolicy {
        MergePolicy {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4(),
            name: "test".into(),
            strategy,
            config,
            version: 1,
            created_at: Utc::now(),
        }
    }

    const EMAIL: &str = "core/contact@1.0.email";

    fn winner(p: &MergePolicy, field: &str, candidates: &[FieldCandidate]) -> Value {
        apply_policy(p, field, candidates)
            .unwrap()
            .unwrap()
            .value
            .clone()
    }

    #[test]
    fn latest_timestamp_picks_most_recent() {
        let p = policy(Strategy::LatestTimestamp, json!({}));
        let c = [
            candidate("crm", json!("old"), -10),
            candidate("web", json!("new"), 0),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!("new"));
    }

    #[test]
    fn earliest_timestamp_keeps_first_seen() {
        let p = policy(Strategy::EarliestTimestamp, json!({}));
        let c = [
            candidate("web", json!("new"), 0),
            candidate("crm", json!("first"), -10),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!("first"));
    }

    #[test]
    fn source_priority_honors_configured_order() {
        let p = policy(Strategy::SourcePriority, json!({"sources": ["crm", "web"]}));
        let c = [
            candidate("web", json!("web"), 0),
            candidate("crm", json!("crm"), -100),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!("crm"));
    }

    #[test]
    fn source_priority_falls_back_to_latest_when_unconfigured() {
        let p = policy(Strategy::SourcePriority, json!({"sources": []}));
        let c = [
            candidate("crm", json!("old"), -10),
            candidate("web", json!("new"), 0),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!("new"));
    }

    #[test]
    fn most_trusted_source_wins_then_latest_breaks_ties() {
        let p = policy(
            Strategy::MostTrustedSource,
            json!({"trust": {"crm": 0.9, "billing": 0.9, "web": 0.2}}),
        );
        let c = [
            candidate("web", json!("web"), 50),
            candidate("crm", json!("crm"), 0),
            candidate("billing", json!("billing"), 10),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!("billing"));
    }

    #[test]
    fn field_level_routes_each_field_to_its_own_rule() {
        let p = policy(
            Strategy::FieldLevel,
            json!({
                "default": {"strategy": "LATEST_TIMESTAMP"},
                "fields": {
                    "core/contact@1.0.email": {"strategy": "SOURCE_PRIORITY", "sources": ["crm"]},
                    "commerce/order@1.0.*": {"strategy": "SOURCE_PRIORITY", "sources": ["shop"]}
                }
            }),
        );
        // CRM owns the email even when the web form is newer...
        let email = [
            candidate("crm", json!("a@crm"), 0),
            candidate("web", json!("a@web"), 60),
        ];
        assert_eq!(winner(&p, EMAIL, &email), json!("a@crm"));
        // ...the shop owns order fields via the mixin wildcard...
        let order = [
            candidate("crm", json!(5), 60),
            candidate("shop", json!(7), 0),
        ];
        assert_eq!(winner(&p, "commerce/order@1.0.total", &order), json!(7));
        // ...and everything else is latest-wins.
        let phone = [
            candidate("crm", json!("1"), 0),
            candidate("web", json!("2"), 60),
        ];
        assert_eq!(winner(&p, "core/contact@1.0.phone", &phone), json!("2"));
        assert_eq!(
            strategy_for_field(&p, EMAIL).unwrap(),
            Strategy::SourcePriority
        );
    }

    #[test]
    fn empty_value_never_erases_a_real_one() {
        let p = policy(Strategy::SourcePriority, json!({"sources": ["crm", "web"]}));
        for empty in [json!(null), json!(""), json!("  "), json!([]), json!({})] {
            let c = [
                candidate("crm", empty, 60),
                candidate("web", json!("kept"), 0),
            ];
            assert_eq!(winner(&p, EMAIL, &c), json!("kept"));
        }
        // Opt-in: a tenant whose CRM clears fields on purpose.
        let p = policy(
            Strategy::SourcePriority,
            json!({"sources": ["crm", "web"], "empty_values_overwrite": true}),
        );
        let c = [
            candidate("crm", json!(null), 60),
            candidate("web", json!("kept"), 0),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!(null));
    }

    #[test]
    fn only_empty_candidates_still_resolve() {
        let p = policy(Strategy::LatestTimestamp, json!({}));
        let c = [candidate("crm", json!(null), 0)];
        assert_eq!(winner(&p, EMAIL, &c), json!(null));
    }

    #[test]
    fn result_does_not_depend_on_arrival_order() {
        let p = policy(Strategy::SourcePriority, json!({"sources": ["crm"]}));
        // Same rank and same timestamp: still one answer either way round.
        let a = candidate("billing", json!("b"), 0);
        let b = candidate("web", json!("w"), 0);
        assert_eq!(
            winner(&p, EMAIL, &[a.clone(), b.clone()]),
            winner(&p, EMAIL, &[b, a])
        );
    }

    #[test]
    fn invalid_configs_are_rejected_up_front() {
        let bad = [
            policy(Strategy::ConfidenceWeighted, json!({})),
            policy(Strategy::Custom, json!({})),
            policy(Strategy::MostTrustedSource, json!({})),
            policy(Strategy::MostTrustedSource, json!({"trust": {"crm": 3}})),
            policy(Strategy::SourcePriority, json!({"sources": "crm"})),
            policy(
                Strategy::FieldLevel,
                json!({"fields": {"x.y": {"strategy": "NOPE"}}}),
            ),
            policy(
                Strategy::FieldLevel,
                json!({"fields": {"x.y": {"strategy": "FIELD_LEVEL"}}}),
            ),
            policy(
                Strategy::LatestTimestamp,
                json!({"empty_values_overwrite": "yes"}),
            ),
        ];
        for p in bad {
            assert!(
                validate_policy(&p).is_err(),
                "{:?} {}",
                p.strategy,
                p.config
            );
        }
        assert_eq!(
            validate_policy(&policy(Strategy::ConfidenceWeighted, json!({}))),
            Err(MergePolicyError::NotImplemented(
                Strategy::ConfidenceWeighted
            ))
        );
    }

    #[test]
    fn default_policy_keeps_crm_over_device_streams() {
        let p = MergePolicy::default_for_tenant(Uuid::new_v4());
        validate_policy(&p).unwrap();
        // The app sends a newer value every session; the CRM still wins.
        let c = [
            candidate("crm", json!("crm@x.com"), 0),
            candidate("web", json!("web@x.com"), 3600),
            candidate("ios", json!("ios@x.com"), 7200),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!("crm@x.com"));
        // Back-office imports outrank the streams too.
        let c = [
            candidate("ios", json!("ios"), 60),
            candidate("billing", json!("billing"), 0),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!("billing"));
        // Between two streams, the latest change wins.
        let c = [
            candidate("web", json!("web"), 0),
            candidate("ios", json!("ios"), 60),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!("ios"));
        // A field the CRM left empty is filled from the app.
        let c = [
            candidate("crm", json!(""), 60),
            candidate("ios", json!("ios"), 0),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!("ios"));
    }

    #[test]
    fn rules_can_name_sources_by_name_type_or_group() {
        let c = candidate("ios", json!(1), 0);
        assert!(c.matches("ios") && c.matches("@streaming") && !c.matches("@crm"));
        let crm = FieldCandidate {
            source: "squid-webhook".into(),
            source_type: "squid-crm".into(),
            value: json!(1),
            observed_at: at(0),
        };
        assert!(crm.matches("squid-webhook") && crm.matches("squid-crm") && crm.matches("@crm"));
        // Provenance from before types were recorded matches by name only.
        let legacy = FieldCandidate {
            source_type: String::new(),
            ..crm
        };
        assert!(legacy.matches("squid-webhook") && !legacy.matches("@crm"));
        // Trust: a source's own entry beats its group's.
        let p = policy(
            Strategy::MostTrustedSource,
            json!({"trust": {"@streaming": 0.2, "ios": 0.95, "@crm": 0.9}}),
        );
        let c = [
            candidate("crm", json!("crm"), 60),
            candidate("ios", json!("ios"), 0),
        ];
        assert_eq!(winner(&p, EMAIL, &c), json!("ios"));
    }

    #[test]
    fn strategy_names_parse_in_either_spelling() {
        for name in ["\"LATEST_TIMESTAMP\"", "\"LatestTimestamp\""] {
            let s: Strategy = serde_json::from_str(name).unwrap();
            assert_eq!(s, Strategy::LatestTimestamp);
        }
        assert_eq!(
            serde_json::to_string(&Strategy::FieldLevel).unwrap(),
            "\"FIELD_LEVEL\""
        );
    }

    #[test]
    fn rectification_holds_against_older_values_only() {
        let p = MergePolicy::default_for_tenant(Uuid::new_v4());
        let fixed = candidate(RECTIFICATION_SOURCE, json!("fixed"), 0);
        // A CRM record from before the correction does not undo it.
        let c = [fixed.clone(), candidate("crm", json!("stale"), -60)];
        assert_eq!(winner(&p, EMAIL, &c), json!("fixed"));
        // A change made after it is applied normally.
        let c = [fixed, candidate("crm", json!("newer"), 60)];
        assert_eq!(winner(&p, EMAIL, &c), json!("newer"));
    }

    #[test]
    fn no_candidates_returns_none() {
        let p = policy(Strategy::LatestTimestamp, json!({}));
        assert_eq!(apply_policy(&p, EMAIL, &[]).unwrap(), None);
    }
}
