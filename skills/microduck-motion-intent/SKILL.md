---
name: microduck-motion-intent
description: Queue one bounded Microduck velocity intent and hold it until the daemon deadline
allowed_tools: [microduck_motion]
required_capabilities: [device-write]
require_confirmation: true
execution:
  predicate: microduck_motion_observed
  steps:
    - action: microduck_motion
      args:
        action: { from: literal, value: move }
        vx: { from: input, name: vx }
        vy: { from: input, name: vy }
        vyaw: { from: input, name: vyaw }
input_schema:
  type: object
  properties:
    vx:
      type: number
      minimum: -0.25
      maximum: 0.25
    vy:
      type: number
      minimum: -0.25
      maximum: 0.25
    vyaw:
      type: number
      minimum: -0.25
      maximum: 0.25
  required: [vx, vy, vyaw]
  additionalProperties: false
contract:
  preconditions:
    required_tools: [microduck_motion]
    required_capabilities: [device-write]
    motion_available: true
  postconditions:
    establishes: execution_finished
    does_not_claim:
      - "queue acceptance does not prove physical motion"
  failure_modes: [invalid_precondition, invalid_input, device_unavailable, daemon_refused, uncertain_outcome]
  cancellation:
    local_work: future_owns_work
    connection_is_lease: true
    no_synthetic_ack: true
    no_auto_retry: true
---
Call `microduck_motion` with action "move" and all three velocities vx, vy and
vyaw in the daemon's twist units (vx forward m/s, vy left m/s, vyaw yaw rate
rad/s, positive vy and vyaw turn left). Keep every velocity magnitude within
the daemon cap of 0.25; a larger or non-finite value is refused locally before
any socket is opened, so never inflate a value to force motion.

One call queues one bounded velocity intent that expires at the daemon
deadline (at most 250 ms after the observation). The intent is not idempotent:
if the tool reports an uncertain result, do not retry it automatically; an
operator decides any replay. Report the tool output verbatim, especially
the matched `write_record`, `post_observation`, `application_status` and stopping statement.
Only a matching fake control-cycle write and fresh state can establish execution;
missing, stale or mismatched evidence remains unconfirmed.
The acknowledgment proves queue acceptance only; it never proves that the
robot physically moved, and this skill must not claim physical motion.
