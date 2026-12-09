use async_trait::async_trait;
use pch_merge_policy::{apply_policy, strategy_for_field, FieldCandidate, MergePolicy};
use sqlx::{PgConnection, PgPool};
use thiserror::Error;
use uuid::Uuid;

use crate::decide::{decide, is_conflict, Decision};
use crate::model::{AbsorbReport, FieldConflict, FieldProvenance, Observation, Profile};

#[derive(Debug, Error)]
pub enum ProfileError {
    #[error("mixin update payload must be a JSON object")]
    NotAnObject,
    #[error(transparent)]
    MergePolicy(#[from] pch_merge_policy::MergePolicyError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

#[async_trait]
pub trait ProfileRepo: Send + Sync {
    async fn get(&self, profile_id: Uuid) -> Result<Option<Profile>, ProfileError>;

    async fn get_provenance(&self, profile_id: Uuid) -> Result<Vec<FieldProvenance>, ProfileError>;

    /// Recorded disagreements between sources for a profile, newest first.
    async fn get_conflicts(
        &self,
        profile_id: Uuid,
        limit: i64,
    ) -> Result<Vec<FieldConflict>, ProfileError>;

    /// Applies one mixin's worth of field values from one event onto a
    /// profile, running each field through the merge policy against
    /// whatever value currently holds provenance. `data` must already be
    /// validated against the mixin's schema by the caller.
    async fn apply_mixin_update(
        &self,
        tenant_id: Uuid,
        profile_id: Uuid,
        mixin_key: &str,
        data: &serde_json::Value,
        observation: &Observation<'_>,
        policy: &MergePolicy,
    ) -> Result<(), ProfileError>;

    /// Folds profile `from` into `into` after identity resolution decided
    /// they are the same person (an anonymous session that logged in, or a
    /// manual merge). Every field `from` holds is run through the merge
    /// policy against `into`'s value, disagreements are recorded, `from`'s
    /// events are re-linked to `into`, and `from`'s profile row is removed.
    async fn absorb_profile(
        &self,
        tenant_id: Uuid,
        from: Uuid,
        into: Uuid,
        policy: &MergePolicy,
    ) -> Result<AbsorbReport, ProfileError>;

    /// Profiles the identity audit trail says were merged into `profile_id`
    /// (directly or through a chain of merges) whose data has not been
    /// folded in yet: a merge from before profile absorption existed, or one
    /// interrupted between the identity commit and the absorb.
    async fn unabsorbed_merges(
        &self,
        tenant_id: Uuid,
        profile_id: Uuid,
    ) -> Result<Vec<Uuid>, ProfileError>;
}

pub struct PgProfileRepo {
    pool: PgPool,
}

impl PgProfileRepo {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

const PROVENANCE_COLUMNS: &str =
    "profile_id, mixin_key, field_path, value, source, source_type, event_id, applied_policy, updated_at";

fn field_key(mixin_key: &str, field_path: &str) -> String {
    format!("{mixin_key}.{field_path}")
}

fn candidate_of(row: &FieldProvenance) -> FieldCandidate {
    FieldCandidate {
        source: row.source.clone(),
        source_type: row.source_type.clone(),
        value: row.value.clone(),
        observed_at: row.updated_at,
    }
}

async fn ensure_profile(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    profile_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO profiles (id, tenant_id, mixins, created_at, updated_at)
        VALUES ($1, $2, '{}'::jsonb, now(), now())
        ON CONFLICT (id) DO NOTHING
        "#,
    )
    .bind(profile_id)
    .bind(tenant_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn provenance_row(
    conn: &mut PgConnection,
    profile_id: Uuid,
    mixin_key: &str,
    field_path: &str,
) -> Result<Option<FieldProvenance>, sqlx::Error> {
    sqlx::query_as::<_, FieldProvenance>(&format!(
        "SELECT {PROVENANCE_COLUMNS} FROM profile_field_provenance
         WHERE profile_id = $1 AND mixin_key = $2 AND field_path = $3
         FOR UPDATE"
    ))
    .bind(profile_id)
    .bind(mixin_key)
    .bind(field_path)
    .fetch_optional(&mut *conn)
    .await
}

/// Writes the winning value to provenance and to the profile's mixins.
#[allow(clippy::too_many_arguments)]
async fn write_winner(
    conn: &mut PgConnection,
    profile_id: Uuid,
    mixin_key: &str,
    field_path: &str,
    winner: &FieldCandidate,
    event_id: Uuid,
    applied_policy: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO profile_field_provenance
            (profile_id, mixin_key, field_path, value, source, source_type, event_id, applied_policy, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        ON CONFLICT (profile_id, mixin_key, field_path) DO UPDATE SET
            value = EXCLUDED.value,
            source = EXCLUDED.source,
            source_type = EXCLUDED.source_type,
            event_id = EXCLUDED.event_id,
            applied_policy = EXCLUDED.applied_policy,
            updated_at = EXCLUDED.updated_at
        "#,
    )
    .bind(profile_id)
    .bind(mixin_key)
    .bind(field_path)
    .bind(&winner.value)
    .bind(&winner.source)
    .bind(&winner.source_type)
    .bind(event_id)
    .bind(applied_policy)
    .bind(winner.observed_at)
    .execute(&mut *conn)
    .await?;

    sqlx::query(
        r#"
        UPDATE profiles
        SET mixins = jsonb_set(
                jsonb_set(mixins, ARRAY[$2], COALESCE(mixins -> $2, '{}'::jsonb), true),
                ARRAY[$2, $3],
                $4,
                true
            ),
            updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(profile_id)
    .bind(mixin_key)
    .bind(field_path)
    .bind(&winner.value)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn record_conflict(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    profile_id: Uuid,
    mixin_key: &str,
    field_path: &str,
    winner: &FieldCandidate,
    loser: &FieldCandidate,
    applied_policy: &str,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO profile_field_conflicts
            (id, tenant_id, profile_id, mixin_key, field_path,
             winning_value, winning_source, winning_observed_at,
             losing_value, losing_source, losing_observed_at,
             applied_policy, reason, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, now())
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(tenant_id)
    .bind(profile_id)
    .bind(mixin_key)
    .bind(field_path)
    .bind(&winner.value)
    .bind(&winner.source)
    .bind(winner.observed_at)
    .bind(&loser.value)
    .bind(&loser.source)
    .bind(loser.observed_at)
    .bind(applied_policy)
    .bind(reason)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Provenance label: the policy's strategy, plus the rule that decided the
/// field when the policy is field-level (`FIELD_LEVEL:SOURCE_PRIORITY`).
fn policy_label(policy: &MergePolicy, field: &str) -> Result<String, ProfileError> {
    let rule = strategy_for_field(policy, field)?;
    Ok(if rule == policy.strategy {
        policy.strategy.as_str().to_string()
    } else {
        format!("{}:{}", policy.strategy.as_str(), rule.as_str())
    })
}

#[async_trait]
impl ProfileRepo for PgProfileRepo {
    async fn get(&self, profile_id: Uuid) -> Result<Option<Profile>, ProfileError> {
        let row = sqlx::query_as::<_, Profile>(
            "SELECT id, tenant_id, mixins, created_at, updated_at FROM profiles WHERE id = $1",
        )
        .bind(profile_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn get_provenance(&self, profile_id: Uuid) -> Result<Vec<FieldProvenance>, ProfileError> {
        let rows = sqlx::query_as::<_, FieldProvenance>(&format!(
            "SELECT {PROVENANCE_COLUMNS} FROM profile_field_provenance
             WHERE profile_id = $1 ORDER BY mixin_key, field_path"
        ))
        .bind(profile_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn get_conflicts(
        &self,
        profile_id: Uuid,
        limit: i64,
    ) -> Result<Vec<FieldConflict>, ProfileError> {
        let rows = sqlx::query_as::<_, FieldConflict>(
            r#"
            SELECT id, profile_id, mixin_key, field_path,
                   winning_value, winning_source, winning_observed_at,
                   losing_value, losing_source, losing_observed_at,
                   applied_policy, reason, created_at
            FROM profile_field_conflicts
            WHERE profile_id = $1
            ORDER BY created_at DESC
            LIMIT $2
            "#,
        )
        .bind(profile_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn apply_mixin_update(
        &self,
        tenant_id: Uuid,
        profile_id: Uuid,
        mixin_key: &str,
        data: &serde_json::Value,
        observation: &Observation<'_>,
        policy: &MergePolicy,
    ) -> Result<(), ProfileError> {
        let fields = data.as_object().ok_or(ProfileError::NotAnObject)?;
        let mut tx = self.pool.begin().await?;
        ensure_profile(&mut tx, tenant_id, profile_id).await?;

        for (field_path, incoming_value) in fields {
            let field = field_key(mixin_key, field_path);
            let label = policy_label(policy, &field)?;
            let existing = provenance_row(&mut tx, profile_id, mixin_key, field_path).await?;
            let incoming = FieldCandidate {
                source: observation.source.to_string(),
                source_type: observation.source_type.to_string(),
                value: incoming_value.clone(),
                observed_at: observation.observed_at,
            };

            match decide(
                policy,
                &field,
                existing.as_ref().map(candidate_of),
                incoming,
            )? {
                Decision::Unchanged { rejected } => {
                    if let (Some(loser), Some(current)) = (rejected, existing.as_ref()) {
                        record_conflict(
                            &mut tx,
                            tenant_id,
                            profile_id,
                            mixin_key,
                            field_path,
                            &candidate_of(current),
                            &loser,
                            &label,
                            "ingest",
                        )
                        .await?;
                    }
                }
                Decision::Updated { winner, displaced } => {
                    write_winner(
                        &mut tx,
                        profile_id,
                        mixin_key,
                        field_path,
                        &winner,
                        observation.event_id,
                        &label,
                    )
                    .await?;
                    if let Some(loser) = displaced {
                        record_conflict(
                            &mut tx, tenant_id, profile_id, mixin_key, field_path, &winner, &loser,
                            &label, "ingest",
                        )
                        .await?;
                    }
                }
            }
        }

        tx.commit().await?;
        Ok(())
    }

    async fn absorb_profile(
        &self,
        tenant_id: Uuid,
        from: Uuid,
        into: Uuid,
        policy: &MergePolicy,
    ) -> Result<AbsorbReport, ProfileError> {
        let mut report = AbsorbReport::default();
        if from == into {
            return Ok(report);
        }
        let mut tx = self.pool.begin().await?;
        // Both profiles must belong to the tenant; a profile id from another
        // tenant is never read or deleted.
        let foreign: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM profiles WHERE id = ANY($1) AND tenant_id <> $2)",
        )
        .bind(vec![from, into])
        .bind(tenant_id)
        .fetch_one(&mut *tx)
        .await?;
        if foreign {
            return Ok(report);
        }
        ensure_profile(&mut tx, tenant_id, into).await?;

        let from_rows = sqlx::query_as::<_, FieldProvenance>(&format!(
            "SELECT {PROVENANCE_COLUMNS} FROM profile_field_provenance
             WHERE profile_id = $1 ORDER BY mixin_key, field_path FOR UPDATE"
        ))
        .bind(from)
        .fetch_all(&mut *tx)
        .await?;

        for row in &from_rows {
            let field = field_key(&row.mixin_key, &row.field_path);
            let label = policy_label(policy, &field)?;
            let theirs = candidate_of(row);
            let ours = provenance_row(&mut tx, into, &row.mixin_key, &row.field_path).await?;

            let Some(ours_row) = ours else {
                write_winner(
                    &mut tx,
                    into,
                    &row.mixin_key,
                    &row.field_path,
                    &theirs,
                    row.event_id,
                    &label,
                )
                .await?;
                report.fields_taken += 1;
                continue;
            };

            let mine = candidate_of(&ours_row);
            let candidates = [mine.clone(), theirs.clone()];
            let winner = apply_policy(policy, &field, &candidates)?.expect("two candidates");
            let take_theirs = *winner == theirs && theirs != mine;
            let (won, lost) = if take_theirs {
                (&theirs, &mine)
            } else {
                (&mine, &theirs)
            };
            if take_theirs {
                write_winner(
                    &mut tx,
                    into,
                    &row.mixin_key,
                    &row.field_path,
                    &theirs,
                    row.event_id,
                    &label,
                )
                .await?;
                report.fields_taken += 1;
            }
            if is_conflict(won, lost) {
                record_conflict(
                    &mut tx,
                    tenant_id,
                    into,
                    &row.mixin_key,
                    &row.field_path,
                    won,
                    lost,
                    &label,
                    "profile_merge",
                )
                .await?;
                report.conflicts += 1;
            }
        }

        // Earlier conflicts on the merged profile belong to the person now.
        sqlx::query("UPDATE profile_field_conflicts SET profile_id = $1 WHERE tenant_id = $2 AND profile_id = $3")
            .bind(into)
            .bind(tenant_id)
            .bind(from)
            .execute(&mut *tx)
            .await?;
        // The event bodies are untouched; only the derived link to a profile
        // moves, so the browsing history of an anonymous session counts
        // toward event-based audiences of the identified person.
        report.events_moved = sqlx::query(
            "UPDATE events SET profile_id = $1 WHERE tenant_id = $2 AND profile_id = $3",
        )
        .bind(into)
        .bind(tenant_id)
        .bind(from)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        sqlx::query("DELETE FROM profile_field_provenance WHERE profile_id = $1")
            .bind(from)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM profiles WHERE id = $1 AND tenant_id = $2")
            .bind(from)
            .bind(tenant_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(report)
    }

    async fn unabsorbed_merges(
        &self,
        tenant_id: Uuid,
        profile_id: Uuid,
    ) -> Result<Vec<Uuid>, ProfileError> {
        let ids = sqlx::query_scalar::<_, Uuid>(
            r#"
            WITH RECURSIVE merged(id) AS (
                SELECT previous_profile_id FROM identity_audit
                WHERE tenant_id = $1 AND profile_id = $2 AND kind = 'merged'
                  AND previous_profile_id IS NOT NULL
                UNION
                SELECT a.previous_profile_id FROM identity_audit a
                JOIN merged m ON a.profile_id = m.id
                WHERE a.tenant_id = $1 AND a.kind = 'merged'
                  AND a.previous_profile_id IS NOT NULL
            )
            SELECT p.id FROM profiles p
            JOIN merged m ON p.id = m.id
            WHERE p.tenant_id = $1 AND p.id <> $2
              -- Never absorb a profile that still owns identities.
              AND NOT EXISTS (
                  SELECT 1 FROM identity_nodes n WHERE n.tenant_id = $1 AND n.profile_id = p.id
              )
            "#,
        )
        .bind(tenant_id)
        .bind(profile_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids)
    }
}
