//! Merge policy against a real Postgres. Skipped unless
//! `PCH_TEST_DATABASE_URL` points at a database with `migrations/` applied.

use chrono::{DateTime, Duration, Utc};
use pch_merge_policy::{MergePolicy, Strategy};
use pch_profile::{Observation, PgProfileRepo, ProfileRepo};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

async fn pool() -> Option<PgPool> {
    let url = std::env::var("PCH_TEST_DATABASE_URL").ok()?;
    Some(
        PgPool::connect(&url)
            .await
            .expect("connect to PCH_TEST_DATABASE_URL"),
    )
}

fn at(minutes: i64) -> DateTime<Utc> {
    Utc::now() - Duration::hours(1) + Duration::minutes(minutes)
}

fn obs<'a>(source: &'a str, source_type: &'a str, minutes: i64) -> Observation<'a> {
    Observation {
        source,
        source_type,
        event_id: Uuid::new_v4(),
        observed_at: at(minutes),
    }
}

const CONTACT: &str = "core/contact@1.0";

async fn field(repo: &PgProfileRepo, profile: Uuid, name: &str) -> serde_json::Value {
    let p = repo.get(profile).await.unwrap().expect("profile exists");
    p.mixins[CONTACT][name].clone()
}

#[tokio::test]
async fn crm_holds_against_newer_streams_and_conflicts_are_recorded() {
    let Some(pool) = pool().await else { return };
    let repo = PgProfileRepo::new(pool);
    let (tenant, profile) = (Uuid::new_v4(), Uuid::new_v4());
    let policy = MergePolicy::default_for_tenant(tenant);
    let crm = obs("squid-webhook", "squid-crm", 0);

    repo.apply_mixin_update(
        tenant,
        profile,
        CONTACT,
        &json!({"email": "jane@crm.com"}),
        &crm,
        &policy,
    )
    .await
    .unwrap();
    // The app reports a different email an hour later, and a blank phone.
    repo.apply_mixin_update(
        tenant,
        profile,
        CONTACT,
        &json!({"email": "jane@app.com", "phone": "555"}),
        &obs("ios-sdk", "ios", 50),
        &policy,
    )
    .await
    .unwrap();
    assert_eq!(field(&repo, profile, "email").await, json!("jane@crm.com"));
    assert_eq!(field(&repo, profile, "phone").await, json!("555"));

    // The CRM sends an empty phone: it does not erase the app's value.
    repo.apply_mixin_update(
        tenant,
        profile,
        CONTACT,
        &json!({"phone": ""}),
        &obs("squid-webhook", "squid-crm", 55),
        &policy,
    )
    .await
    .unwrap();
    assert_eq!(field(&repo, profile, "phone").await, json!("555"));

    let conflicts = repo.get_conflicts(profile, 10).await.unwrap();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(conflicts[0].winning_source, "squid-webhook");
    assert_eq!(conflicts[0].losing_value, json!("jane@app.com"));
    assert_eq!(conflicts[0].reason, "ingest");

    let provenance = repo.get_provenance(profile).await.unwrap();
    let email = provenance.iter().find(|p| p.field_path == "email").unwrap();
    assert_eq!(
        (email.source_type.as_str(), email.applied_policy.as_str()),
        ("squid-crm", "SOURCE_PRIORITY")
    );
}

#[tokio::test]
async fn late_sync_does_not_pass_for_newer_data() {
    let Some(pool) = pool().await else { return };
    let repo = PgProfileRepo::new(pool);
    let (tenant, profile) = (Uuid::new_v4(), Uuid::new_v4());
    let mut policy = MergePolicy::default_for_tenant(tenant);
    policy.strategy = Strategy::LatestTimestamp;
    policy.config = json!({});

    repo.apply_mixin_update(
        tenant,
        profile,
        CONTACT,
        &json!({"email": "new@x.com"}),
        &obs("web-sdk", "web", 40),
        &policy,
    )
    .await
    .unwrap();
    // Processed later, but its event says it happened earlier.
    repo.apply_mixin_update(
        tenant,
        profile,
        CONTACT,
        &json!({"email": "old@x.com"}),
        &obs("billing", "billing", 10),
        &policy,
    )
    .await
    .unwrap();
    assert_eq!(field(&repo, profile, "email").await, json!("new@x.com"));
}

#[tokio::test]
async fn identified_session_absorbs_the_anonymous_profile() {
    let Some(pool) = pool().await else { return };
    let repo = PgProfileRepo::new(pool.clone());
    let tenant = Uuid::new_v4();
    let (anonymous, known) = (Uuid::new_v4(), Uuid::new_v4());
    let policy = MergePolicy::default_for_tenant(tenant);

    // Anonymous browsing on the web.
    repo.apply_mixin_update(
        tenant,
        anonymous,
        CONTACT,
        &json!({"email": "jane@web.com", "city": "Pune"}),
        &obs("web-sdk", "web", 30),
        &policy,
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO events (id, tenant_id, event_type, schema_name, schema_version, identity, context, data, profile_id, occurred_at)
         VALUES ($1, $2, 'page', 'web.page', '1.0', '[]', '{}', '{}', $3, now())",
    )
    .bind(Uuid::new_v4())
    .bind(tenant)
    .bind(anonymous)
    .execute(&pool)
    .await
    .unwrap();
    // The known customer, from the CRM.
    repo.apply_mixin_update(
        tenant,
        known,
        CONTACT,
        &json!({"email": "jane@crm.com"}),
        &obs("squid-webhook", "squid-crm", 0),
        &policy,
    )
    .await
    .unwrap();

    // Identity resolution merged them (as it does on login) without
    // absorbing yet: the catch-up query must find the anonymous profile.
    sqlx::query(
        "INSERT INTO identity_audit (id, tenant_id, kind, profile_id, previous_profile_id, source)
         VALUES ($1, $2, 'merged', $3, $4, 'web-sdk')",
    )
    .bind(Uuid::new_v4())
    .bind(tenant)
    .bind(known)
    .bind(anonymous)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        repo.unabsorbed_merges(tenant, known).await.unwrap(),
        vec![anonymous]
    );

    let report = repo
        .absorb_profile(tenant, anonymous, known, &policy)
        .await
        .unwrap();
    assert_eq!(
        (report.fields_taken, report.conflicts, report.events_moved),
        (1, 1, 1)
    );

    // CRM email kept, the web's city carried over, the old profile gone.
    assert_eq!(field(&repo, known, "email").await, json!("jane@crm.com"));
    assert_eq!(field(&repo, known, "city").await, json!("Pune"));
    assert!(repo.get(anonymous).await.unwrap().is_none());
    assert!(repo.get_provenance(anonymous).await.unwrap().is_empty());
    assert!(repo
        .unabsorbed_merges(tenant, known)
        .await
        .unwrap()
        .is_empty());
    let conflicts = repo.get_conflicts(known, 10).await.unwrap();
    assert_eq!(conflicts[0].reason, "profile_merge");
    assert_eq!(conflicts[0].losing_value, json!("jane@web.com"));
    let moved: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE profile_id = $1")
        .bind(known)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(moved, 1);
}

#[tokio::test]
async fn absorb_ignores_another_tenants_profile() {
    let Some(pool) = pool().await else { return };
    let repo = PgProfileRepo::new(pool);
    let (tenant, other_tenant) = (Uuid::new_v4(), Uuid::new_v4());
    let (theirs, ours) = (Uuid::new_v4(), Uuid::new_v4());
    let policy = MergePolicy::default_for_tenant(other_tenant);
    repo.apply_mixin_update(
        other_tenant,
        theirs,
        CONTACT,
        &json!({"email": "x@y.z"}),
        &obs("web-sdk", "web", 0),
        &policy,
    )
    .await
    .unwrap();
    let report = repo
        .absorb_profile(
            tenant,
            theirs,
            ours,
            &MergePolicy::default_for_tenant(tenant),
        )
        .await
        .unwrap();
    assert_eq!(report.fields_taken, 0);
    assert!(repo.get(theirs).await.unwrap().is_some());
}
