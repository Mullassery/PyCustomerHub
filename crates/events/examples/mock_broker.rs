//! An in-memory Kafka broker for tests, from librdkafka. It prints its address
//! and runs until its standard input closes.
//!
//!     cargo run -p pch-events --example mock_broker

use std::io::Read;

use rdkafka::mocking::MockCluster;

fn main() {
    let cluster = MockCluster::new(1).expect("the mock broker starts");
    cluster
        .create_topic(pch_events::RAW_EVENTS_TOPIC, 3, 1)
        .expect("the topic is created");
    println!("{}", cluster.bootstrap_servers());
    let _ = std::io::stdin().read(&mut [0; 1]);
}
