---
name: microduck-stop
description: Submit the official Microduck stop and report the captured guard frame
allowed_tools: [microduck_motion]
required_capabilities: [device-write]
require_confirmation: false
input_schema:
  type: object
  properties:
    action:
      type: string
  required: [action]
  additionalProperties: false
contract:
  preconditions:
    required_tools: [microduck_motion]
    required_capabilities: [device-write]
    motion_available: true
  postconditions:
    establishes: execution_finished
    does_not_claim:
      - "safe_state: unconfirmed"
      - "仅清速度意图，不证明物理停止"
  failure_modes: [invalid_precondition, invalid_input, device_unavailable, daemon_refused, uncertain_outcome]
  cancellation:
    local_work: future_owns_work
    connection_is_lease: true
    no_synthetic_ack: true
    no_auto_retry: true
---
Call `microduck_motion` with action "stop" and no other arguments. The
synchronous acknowledgment proves only that the velocity intent was cleared;
the output reports `safe_state: unconfirmed`.

Then complete the confirmation half-step in the same reply: call
`microduck_motion` a second time with action "observe" and report the guard
frame it captured (`captured_ms` and the reported state) alongside the stop
result. If the stop reports an uncertain result, do not retry it
automatically; report the error and let an operator decide.

Neither the acknowledgment nor the guard frame proves that the robot is
physically stopped: the stop clears the velocity intent only, and the daemon
owns stopping. Report both outputs verbatim and never claim a confirmed
physical safe state.
