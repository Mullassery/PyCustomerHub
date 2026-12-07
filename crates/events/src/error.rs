use thiserror::Error;

#[derive(Debug, Error)]
pub enum EventsError {
    #[error("failed to serialize event envelope: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("kafka error: {0}")]
    Kafka(#[from] rdkafka::error::KafkaError),
    #[error("no Kafka broker is reachable; the event was not accepted")]
    BrokerUnavailable,
    #[error("received a Kafka message with no payload")]
    EmptyPayload,
}

impl EventsError {
    /// Whether the sender should retry: no broker, or Kafka timed out or lost
    /// its transport. Such events were not accepted.
    pub fn is_unavailable(&self) -> bool {
        use rdkafka::error::{KafkaError, RDKafkaErrorCode as Code};
        match self {
            EventsError::BrokerUnavailable => true,
            EventsError::Kafka(KafkaError::MessageProduction(code)) => matches!(
                code,
                Code::MessageTimedOut
                    | Code::BrokerTransportFailure
                    | Code::AllBrokersDown
                    | Code::RequestTimedOut
                    | Code::QueueFull
            ),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rdkafka::error::{KafkaError, RDKafkaErrorCode};

    #[test]
    fn broker_and_timeout_errors_are_unavailable() {
        assert!(EventsError::BrokerUnavailable.is_unavailable());
        assert!(EventsError::Kafka(KafkaError::MessageProduction(
            RDKafkaErrorCode::MessageTimedOut
        ))
        .is_unavailable());
        assert!(!EventsError::EmptyPayload.is_unavailable());
    }
}
