---
name: microduck-health
description: Read and report the Microduck daemon health verdict
allowed_tools: [microduck_health]
required_capabilities: [device-read]
require_confirmation: false
---
Call `microduck_health` with an empty object. Report the daemon's healthy and
degraded verdict, its reason when provided, and the temperature only when it is
available. An unhealthy verdict is an observation, not a failed tool call.
If the tool fails, report the error and do not invent a result. A health verdict
does not establish that the device is physically safe or stationary.
