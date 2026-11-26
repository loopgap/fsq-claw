---
name: microduck-health
description: Read and report the Microduck daemon health verdict
allowed_tools: [microduck_health]
required_capabilities: [device-read]
require_confirmation: false
execution:
  predicate: microduck_health
  steps:
    - action: microduck_health
      args: {}
contract:
  preconditions:
    required_tools: [microduck_health]
    required_capabilities: [device-read]
    motion_available: false
  postconditions:
    establishes: execution_finished
    does_not_claim:
      - "健康结论不证明物理安全或静止"
  failure_modes: [device_unavailable, invalid_input]
  cancellation:
    local_work: future_owns_work
    connection_is_lease: false
    no_synthetic_ack: true
    no_auto_retry: true
---
Call `microduck_health` with an empty object. Report the daemon's healthy and
degraded verdict, its reason when provided, and the temperature only when it is
available. An unhealthy verdict is an observation, not a failed tool call.
If the tool fails, report the error and do not invent a result. A health verdict
does not establish that the device is physically safe or stationary.
