use claw_api::{RunLifecycleState, RuntimeEvent};

#[test]
fn replay_fixture_deserializes_as_runtime_events() {
    let fixture = include_str!("../../../tests/fixtures/embodied/events.ndjson");
    let events = fixture
        .lines()
        .map(serde_json::from_str::<RuntimeEvent>)
        .collect::<Result<Vec<_>, _>>()
        .expect("replay fixtures must match the Rust event contract");

    assert!(
        events
            .last()
            .is_some_and(|event| { event.state == RunLifecycleState::CompletedPendingAck })
    );
}
