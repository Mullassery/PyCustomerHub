use rdkafka::client::ClientContext;
use rdkafka::config::ClientConfig;
use rdkafka::producer::{FutureProducer, FutureRecord};
use rdkafka::statistics::Statistics;
use rdkafka::util::Timeout;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pch_core::EventEnvelope;

use crate::error::EventsError;

// 0 = unknown (no statistics yet), the AtomicU8 default.
const BROKERS_UP: u8 = 1;
const BROKERS_DOWN: u8 = 2;

/// Tracks whether librdkafka currently has a connection to any broker,
/// from the statistics it emits every second.
///
/// Without this, a publish with no reachable broker waits out the full
/// delivery timeout and surfaces as a generic 500, so HTTP senders with a
/// shorter timeout (PyTagShield, Squid-CRM webhooks) see a hang and retry into
/// it. With it, `publish` fails immediately with
/// [`EventsError::BrokerUnavailable`] while no broker is up.
#[derive(Clone, Default)]
pub struct BrokerHealth(Arc<AtomicU8>);

impl BrokerHealth {
    /// `false` only once statistics have reported that no broker is up.
    /// Before the first report the state is unknown and publishes proceed.
    pub fn is_available(&self) -> bool {
        self.0.load(Ordering::Relaxed) != BROKERS_DOWN
    }

    fn record(&self, statistics: &Statistics) {
        self.record_states(statistics.brokers.values().map(|b| b.state.as_str()));
    }

    fn record_states<'a>(&self, mut states: impl Iterator<Item = &'a str>) {
        let up = states.any(|state| state == "UP");
        self.0.store(
            if up { BROKERS_UP } else { BROKERS_DOWN },
            Ordering::Relaxed,
        );
    }
}

#[derive(Clone, Default)]
struct HealthContext {
    health: BrokerHealth,
}

impl ClientContext for HealthContext {
    fn stats(&self, statistics: Statistics) {
        self.health.record(&statistics);
    }
}

pub struct EventProducer {
    producer: FutureProducer<HealthContext>,
    health: BrokerHealth,
}

impl EventProducer {
    pub fn new(brokers: &str) -> Result<Self, EventsError> {
        let context = HealthContext::default();
        let health = context.health.clone();
        let producer = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("message.timeout.ms", "5000")
            .set("statistics.interval.ms", "1000")
            .create_with_context(context)?;
        Ok(Self { producer, health })
    }

    /// Whether a broker is reachable, as last reported by librdkafka.
    pub fn broker_health(&self) -> BrokerHealth {
        self.health.clone()
    }

    pub async fn publish(&self, topic: &str, envelope: &EventEnvelope) -> Result<(), EventsError> {
        if !self.health.is_available() {
            return Err(EventsError::BrokerUnavailable);
        }
        let payload = serde_json::to_vec(envelope)?;
        let key = partition_key(envelope);

        self.producer
            .send(
                FutureRecord::to(topic).key(&key).payload(&payload),
                Timeout::After(Duration::from_secs(5)),
            )
            .await
            .map_err(|(err, _)| EventsError::Kafka(err))?;

        Ok(())
    }
}

/// Keeps one customer's events on one partition (and therefore in order)
/// by keying on tenant + their primary identity claim, falling back to the
/// first claim if none is marked primary.
fn partition_key(envelope: &EventEnvelope) -> String {
    let identity = envelope
        .identity
        .iter()
        .find(|i| i.primary)
        .or_else(|| envelope.identity.first());

    match identity {
        Some(id) => format!("{}:{}:{}", envelope.tenant_id, id.namespace, id.value),
        None => envelope.tenant_id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use pch_core::{EventSource, IdentityRef, SchemaRef, TenantId};
    use uuid::Uuid;

    fn envelope(identities: Vec<IdentityRef>) -> EventEnvelope {
        EventEnvelope {
            event_id: Uuid::new_v4(),
            event_type: "commerce.product_view".into(),
            timestamp: Utc::now(),
            source: EventSource {
                kind: "web".into(),
                name: "website".into(),
            },
            identity: identities,
            context: serde_json::json!({}),
            data: serde_json::json!({}),
            schema: SchemaRef {
                name: "commerce.product_view".into(),
                version: "1.0".into(),
            },
            consent: None,
            governance: None,
            correlation_id: None,
            trace_id: None,
            tenant_id: TenantId::new(),
        }
    }

    #[test]
    fn keys_by_primary_identity_when_present() {
        let e = envelope(vec![
            IdentityRef {
                namespace: "anonymous_id".into(),
                value: "a1".into(),
                primary: false,
                source: "web".into(),
                confidence: 1.0,
            },
            IdentityRef {
                namespace: "email".into(),
                value: "j@example.com".into(),
                primary: true,
                source: "web".into(),
                confidence: 1.0,
            },
        ]);
        assert_eq!(
            partition_key(&e),
            format!("{}:email:j@example.com", e.tenant_id)
        );
    }

    #[test]
    fn falls_back_to_first_identity() {
        let e = envelope(vec![IdentityRef {
            namespace: "anonymous_id".into(),
            value: "a1".into(),
            primary: false,
            source: "web".into(),
            confidence: 1.0,
        }]);
        assert_eq!(
            partition_key(&e),
            format!("{}:anonymous_id:a1", e.tenant_id)
        );
    }

    #[test]
    fn broker_health_is_unknown_then_tracks_statistics() {
        let health = BrokerHealth::default();
        assert!(
            health.is_available(),
            "unknown state must not block publishes"
        );
        health.record_states(["DOWN", "CONNECT"].into_iter());
        assert!(!health.is_available());
        health.record_states(["DOWN", "UP"].into_iter());
        assert!(health.is_available());
        health.record_states(std::iter::empty());
        assert!(!health.is_available());
    }
}
