use std::sync::Arc;

use chrono::Utc;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

use pch_audiences::{AudienceError, AudienceRepo, MembershipKind};
use pch_core::{EventEnvelope, MixinRef};
use pch_identity::{IdentityError, IdentityRepo};
use pch_journeys::{JourneyError, JourneyRepo};
use pch_merge_policy::{MergePolicyRepo, MergePolicyRepoError};
use pch_mixins::{validate_mixin_fields, MixinError, MixinRepo};
use pch_profile::{Observation, ProfileError, ProfileRepo};
use pch_schema_registry::{validate_payload, SchemaError, SchemaRepo};

use crate::identity_mixin::derive_identity_mixin_fields;
use crate::persist::{persist_dead_letter, persist_event};

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error(transparent)]
    Schema(#[from] SchemaError),
    #[error(transparent)]
    Mixin(#[from] MixinError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error(transparent)]
    MergePolicy(#[from] MergePolicyRepoError),
    #[error(transparent)]
    Profile(#[from] ProfileError),
    #[error(transparent)]
    Audience(#[from] AudienceError),
    #[error(transparent)]
    Journey(#[from] JourneyError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Accepted {
        profile_id: Uuid,
    },
    Rejected {
        reason: String,
    },
    /// The event carries an identity of an erased person. It is dropped:
    /// not stored, not dead-lettered, not resolved.
    Suppressed,
}

pub struct Pipeline {
    pub pool: PgPool,
    pub schemas: Arc<dyn SchemaRepo>,
    pub mixins: Arc<dyn MixinRepo>,
    pub identity: Arc<dyn IdentityRepo>,
    pub merge_policies: Arc<dyn MergePolicyRepo>,
    pub profiles: Arc<dyn ProfileRepo>,
    pub audiences: Arc<dyn AudienceRepo>,
    pub journeys: Arc<dyn JourneyRepo>,
}

impl Pipeline {
    /// Runs one event through EVENT -> SCHEMA -> MIXIN -> IDENTITY -> MERGE
    /// POLICY -> PROFILE. Returns `Ok(Rejected)` (not `Err`) for bad data —
    /// that's a successful DLQ write, and the caller should still commit
    /// the Kafka offset so a permanently-invalid event isn't retried
    /// forever. `Err` means an infrastructure failure; the caller should
    /// leave the offset uncommitted so the event is redelivered.
    pub async fn process(&self, envelope: &EventEnvelope) -> Result<Outcome, WorkerError> {
        if self.carries_erased_identity(envelope).await? {
            return Ok(Outcome::Suppressed);
        }

        let schema = match self
            .schemas
            .get(&envelope.schema.name, &envelope.schema.version)
            .await
        {
            Ok(schema) => schema,
            Err(SchemaError::NotFound { .. }) => {
                return self
                    .reject(envelope, "no matching schema is registered".into())
                    .await;
            }
            Err(e) => return Err(WorkerError::Schema(e)),
        };

        let violations = validate_payload(&schema, &envelope.data);
        if !violations.is_empty() {
            let reason = format!(
                "schema validation failed: {}",
                violations
                    .iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            );
            return self.reject(envelope, reason).await;
        }

        let resolved = self
            .identity
            .resolve_or_create(
                envelope.tenant_id.0,
                &envelope.identity,
                &envelope.source.name,
            )
            .await?;
        let profile_id = resolved.profile_id;

        let policy = self.merge_policies.get_active(envelope.tenant_id.0).await?;

        // Identity resolution may have found that this event joins profiles
        // that were separate, typically an anonymous session that has just
        // been identified. Fold each one into the survivor through the
        // merge policy, so the unified profile carries both sides'
        // attributes and history, and retire the old profile from its
        // audiences so it is never exported alongside the survivor.
        let mut to_absorb = resolved.merged_profile_ids.clone();
        for pending in self
            .profiles
            .unabsorbed_merges(envelope.tenant_id.0, profile_id)
            .await?
        {
            if !to_absorb.contains(&pending) {
                to_absorb.push(pending);
            }
        }
        for merged in &to_absorb {
            self.profiles
                .absorb_profile(envelope.tenant_id.0, *merged, profile_id, &policy)
                .await?;
            self.audiences
                .retire_profile(envelope.tenant_id.0, *merged)
                .await?;
        }

        // Ordered by when the source says it happened, not when it reached
        // us, so a CRM sync that arrives late cannot pass for newer data. A
        // timestamp from the future (device clock skew) counts as now.
        let observation = Observation {
            source: &envelope.source.name,
            source_type: &envelope.source.kind,
            event_id: envelope.event_id,
            observed_at: envelope.timestamp.min(Utc::now()),
        };

        let identity_fields = derive_identity_mixin_fields(&envelope.identity);
        if identity_fields.as_object().is_some_and(|o| !o.is_empty()) {
            self.profiles
                .apply_mixin_update(
                    envelope.tenant_id.0,
                    profile_id,
                    "core/identity@1.0",
                    &identity_fields,
                    &observation,
                    &policy,
                )
                .await?;
        }

        if let Some(updates) = envelope
            .context
            .get("profile_updates")
            .and_then(|v| v.as_object())
        {
            for (mixin_key, data) in updates {
                let Ok(mixin_ref) = MixinRef::parse(mixin_key) else {
                    return self
                        .reject(envelope, format!("invalid mixin reference '{mixin_key}'"))
                        .await;
                };

                let mixin_def = match self
                    .mixins
                    .get(&mixin_ref.namespace, &mixin_ref.name, &mixin_ref.version)
                    .await
                {
                    Ok(def) => def,
                    Err(MixinError::NotFound { .. }) => {
                        return self
                            .reject(envelope, format!("mixin '{mixin_key}' is not registered"))
                            .await;
                    }
                    Err(e) => return Err(WorkerError::Mixin(e)),
                };

                let violations = validate_mixin_fields(&mixin_def, data);
                if !violations.is_empty() {
                    let reason = format!(
                        "mixin '{mixin_key}' validation failed: {}",
                        violations
                            .iter()
                            .map(|v| v.to_string())
                            .collect::<Vec<_>>()
                            .join("; ")
                    );
                    return self.reject(envelope, reason).await;
                }

                self.profiles
                    .apply_mixin_update(
                        envelope.tenant_id.0,
                        profile_id,
                        mixin_key,
                        data,
                        &observation,
                        &policy,
                    )
                    .await?;
            }
        }

        // Must happen before audience evaluation: an `Event` condition
        // queries the `events` table, and this event should be visible to
        // its own audience check (e.g. "entered on the Nth qualifying
        // event," not "entered starting from the N+1th").
        persist_event(&self.pool, envelope, profile_id).await?;

        // `apply_mixin_update` (and therefore the `profiles` row) is only
        // reached if the event carried an identity-mixin-mappable claim or
        // a `profile_updates` block — an event with e.g. only a
        // non-primary `email` claim and no `profile_updates` can validly
        // reach here without a profile row existing yet, so this checks
        // rather than assumes.
        if let Some(profile) = self.profiles.get(profile_id).await? {
            let changes = self
                .audiences
                .evaluate_and_sync_membership(envelope.tenant_id.0, profile_id, &profile.mixins)
                .await?;

            // Trigger wiring: a journey whose Trigger::AudienceEntered
            // matches an audience this profile just entered gets a new
            // run started for it. Reuses the MembershipChange list the
            // audience engine already computed above.
            for change in changes {
                if change.kind != MembershipKind::Entered {
                    continue;
                }
                let journeys = self
                    .journeys
                    .find_by_audience_trigger(envelope.tenant_id.0, change.audience_id)
                    .await?;
                for journey in journeys {
                    self.journeys.start_run(journey.id, profile_id).await?;
                }
            }

            // Event-triggered journeys: start a run when the ingested event
            // type matches an active journey's Trigger::Event.
            let event_journeys = self
                .journeys
                .find_by_event_trigger(envelope.tenant_id.0, &envelope.event_type)
                .await?;
            for journey in event_journeys {
                self.journeys.start_run(journey.id, profile_id).await?;
            }
        }

        Ok(Outcome::Accepted { profile_id })
    }

    /// Whether any identity claim matches an erased person (PyDSR erasure).
    async fn carries_erased_identity(&self, envelope: &EventEnvelope) -> Result<bool, WorkerError> {
        if envelope.identity.is_empty() {
            return Ok(false);
        }
        let namespaces: Vec<String> = envelope
            .identity
            .iter()
            .map(|c| c.namespace.clone())
            .collect();
        let hashes: Vec<String> = envelope
            .identity
            .iter()
            .map(|c| pch_identity::hash_value(&c.namespace, &c.value))
            .collect();
        let erased: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1 FROM erased_identities
                WHERE tenant_id = $1
                  AND (namespace, value_hash) IN (SELECT * FROM UNNEST($2::text[], $3::text[]))
            )
            "#,
        )
        .bind(envelope.tenant_id.0)
        .bind(&namespaces)
        .bind(&hashes)
        .fetch_one(&self.pool)
        .await?;
        Ok(erased)
    }

    async fn reject(
        &self,
        envelope: &EventEnvelope,
        reason: String,
    ) -> Result<Outcome, WorkerError> {
        persist_dead_letter(&self.pool, envelope, &reason).await?;
        Ok(Outcome::Rejected { reason })
    }
}
