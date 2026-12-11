mod identity_mixin;
mod outreach;
mod persist;
mod pipeline;

use std::sync::Arc;
use std::time::Duration;

use sqlx::postgres::PgPoolOptions;

use pch_audiences::PgAudienceRepo;
use pch_events::EventConsumer;
use pch_identity::PgIdentityRepo;
use pch_merge_policy::PgMergePolicyRepo;
use pch_mixins::PgMixinRepo;
use pch_profile::PgProfileRepo;
use pch_schema_registry::PgSchemaRepo;

use pipeline::{Outcome, Pipeline};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let database_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
        "postgres://pycustomerhub:pycustomerhub@localhost:5432/pycustomerhub".into()
    });
    let kafka_brokers = std::env::var("KAFKA_BROKERS").unwrap_or_else(|_| "localhost:9092".into());
    let group_id =
        std::env::var("KAFKA_GROUP_ID").unwrap_or_else(|_| "pycustomerhub-worker".into());

    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(&database_url)
        .await?;

    let consumer = EventConsumer::new(&kafka_brokers, &group_id, pch_events::RAW_EVENTS_TOPIC)?;

    let pipeline = Pipeline {
        pool: pool.clone(),
        schemas: Arc::new(PgSchemaRepo::new(pool.clone())),
        mixins: Arc::new(PgMixinRepo::new(pool.clone())),
        identity: Arc::new(PgIdentityRepo::new(pool.clone())),
        merge_policies: Arc::new(PgMergePolicyRepo::new(pool.clone())),
        profiles: Arc::new(PgProfileRepo::new(pool.clone())),
        audiences: Arc::new(PgAudienceRepo::new(pool.clone())),
    };

    let outreach = outreach::Outreach::from_env()?;
    outreach::set_enabled(&pool, outreach.is_some()).await?;
    if let Some(outreach) = outreach {
        tokio::spawn(outreach.run(pool));
    }

    let mut failures = 0u32;
    tracing::info!("worker consuming '{}'", pch_events::RAW_EVENTS_TOPIC);

    loop {
        let received = match consumer.recv().await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("kafka receive error: {e}");
                continue;
            }
        };

        match pipeline.process(&received.envelope).await {
            Ok(Outcome::Accepted { profile_id }) => {
                tracing::info!(event_id = %received.envelope.event_id, %profile_id, "event accepted");
            }
            Ok(Outcome::Suppressed) => {
                tracing::info!(event_id = %received.envelope.event_id, "event dropped: identity belongs to an erased person");
            }
            Ok(Outcome::Rejected { reason }) => {
                tracing::warn!(event_id = %received.envelope.event_id, %reason, "event rejected to DLQ");
            }
            Err(e) => {
                tracing::error!(event_id = %received.envelope.event_id, error = %e, "processing failed, will retry");
                // Read this event again. Going on to the next one would
                // commit past it, and it would never be processed.
                failures += 1;
                tokio::time::sleep(Duration::from_secs(1 << failures.min(5))).await;
                if let Err(e) = consumer.rewind(&received) {
                    // Nothing was committed, so a restart reads it again.
                    anyhow::bail!("could not go back to a failed event: {e}");
                }
                continue;
            }
        }

        failures = 0;
        if let Err(e) = consumer.commit(&received) {
            tracing::error!("failed to commit offset: {e}");
        }
    }
}
