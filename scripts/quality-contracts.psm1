# Shared test evidence parsing; importing this module runs no gates.

function Add-BoundedLogRecord {
    param(
        [Parameter(Mandatory = $true)][System.IO.FileStream]$Stream,
        [AllowNull()][string]$Text,
        [Parameter(Mandatory = $true)][int]$MaxBytes,
        [Parameter(Mandatory = $true)][ref]$BytesWritten,
        [Parameter(Mandatory = $true)][ref]$Truncated
    )

    if ($Truncated.Value) { return }
    $encoding = [System.Text.UTF8Encoding]::new($false)
    $markerText = "[truncated] step log exceeded $MaxBytes bytes$([Environment]::NewLine)"
    $markerBytes = $encoding.GetBytes($markerText)
    $recordBytes = $encoding.GetBytes(([string]$Text) + [Environment]::NewLine)
    $available = [int64]$MaxBytes - [int64]$BytesWritten.Value
    $payloadBudget = $available - $markerBytes.Length

    if ($recordBytes.Length -le $payloadBudget) {
        $Stream.Write($recordBytes, 0, $recordBytes.Length)
        $BytesWritten.Value = [int64]$BytesWritten.Value + $recordBytes.Length
        $Stream.Flush()
        return
    }

    if ($payloadBudget -gt 0) {
        $prefixLength = [Math]::Min([int]$payloadBudget, $recordBytes.Length)
        $Stream.Write($recordBytes, 0, $prefixLength)
        $BytesWritten.Value = [int64]$BytesWritten.Value + $prefixLength
    }
    $remaining = [int64]$MaxBytes - [int64]$BytesWritten.Value
    if ($remaining -ge $markerBytes.Length) {
        $Stream.Write($markerBytes, 0, $markerBytes.Length)
        $BytesWritten.Value = [int64]$BytesWritten.Value + $markerBytes.Length
    }
    $Truncated.Value = $true
    $Stream.Flush()
}

# Explicit opt-in observation; raw Cargo events stay in the original bounded log.
# This summary never proves a complete Cargo cache closure or authorizes deletion.
function New-CargoArtifactObservation {
    param([Parameter(Mandatory = $true)][string[]]$Command)
    if ($env:CLAW_VERIFY_OBSERVE_CARGO -cne '1') { return $null }
    $cargo = -1
    $program = [IO.Path]::GetFileNameWithoutExtension($Command[0])
    if ($program -eq 'cargo') { $cargo = 0 }
    elseif ($program -eq 'rustup' -and $Command.Count -ge 5 -and
        $Command[1] -eq 'run' -and $Command[3] -eq 'cargo') { $cargo = 3 }
    if ($cargo -lt 0 -or $Command.Count -le ($cargo + 1) -or
        $Command[$cargo + 1] -notin @('check','test','build','clippy')) { return $null }
    $actual = [Collections.Generic.List[string]]::new()
    $actual.AddRange([string[]]$Command)
    $separator = $actual.IndexOf('--')
    if ($separator -lt 0) { $separator = $actual.Count }
    $reasons = [Collections.Generic.List[string]]::new()
    $observing = $true
    for ($index = $cargo + 2; $index -lt $separator; $index++) {
        if ($actual[$index] -eq '--message-format' -or $actual[$index].StartsWith('--message-format=')) {
            $observing = $false
            $reasons.Add('existing-message-format-not-rewritten')
            break
        }
    }
    if ($observing) { $actual.Insert($separator, '--message-format=json-render-diagnostics') }
    [pscustomobject]@{
        OriginalCommand = [string[]]$Command
        ActualCommand = $actual.ToArray()
        Observing = $observing
        Reasons = $reasons
        Counts = @{ 'compiler-artifact'=0; 'build-script-executed'=0; 'compiler-message'=0; 'build-finished'=0 }
        FreshArtifacts = 0
        BuildSucceeded = $false
        LineCount = 0
    }
}

function Update-CargoArtifactObservation {
    param([AllowNull()]$Observation, [AllowEmptyString()][string]$Line)
    if ($null -eq $Observation -or -not $Observation.Observing) { return }
    $Observation.LineCount++
    if (-not $Line.TrimStart().StartsWith('{')) { return }
    try {
        $event = ConvertFrom-Json -InputObject $Line -ErrorAction Stop
        if ($null -eq $event -or $null -eq $event.PSObject.Properties['reason']) { return }
        $reason = [string]$event.reason
        if (-not $Observation.Counts.ContainsKey($reason)) { throw 'unknown-event' }
        if ($Observation.Counts['build-finished'] -gt 0) { throw 'event-after-build-finished' }
        if ($reason -eq 'compiler-artifact') {
            if ($null -eq $event.PSObject.Properties['fresh'] -or $event.fresh -isnot [bool] -or
                $null -eq $event.PSObject.Properties['filenames'] -or
                $null -eq $event.PSObject.Properties['package_id'] -or
                $null -eq $event.PSObject.Properties['target']) { throw 'invalid-artifact' }
            if ($event.fresh) { $Observation.FreshArtifacts++ }
        }
        elseif ($reason -eq 'build-script-executed') {
            if ($null -eq $event.PSObject.Properties['out_dir'] -or
                $null -eq $event.PSObject.Properties['package_id']) { throw 'invalid-build-script' }
        }
        elseif ($reason -eq 'build-finished') {
            if ($null -eq $event.PSObject.Properties['success'] -or $event.success -isnot [bool]) { throw 'invalid-build-finished' }
            $Observation.BuildSucceeded = $event.success
        }
        $Observation.Counts[$reason]++
    }
    catch {
        # Observing untrusted merged output must not alter child execution or gate status.
        if ($Observation.Reasons.Count -lt 8) { $Observation.Reasons.Add('unrecognized-or-malformed-event') }
    }
}

function Complete-CargoArtifactObservation {
    param([AllowNull()]$Observation, [AllowNull()]$ChildExitCode, [bool]$LogTruncated)
    if ($null -eq $Observation) { return $null }
    $reasons = [Collections.Generic.List[string]]::new()
    $reasons.AddRange([string[]]$Observation.Reasons.ToArray())
    if ($LogTruncated) { $reasons.Add('raw-log-truncated') }
    if ($null -eq $ChildExitCode -or $ChildExitCode -ne 0) { $reasons.Add('child-not-successful') }
    if ($Observation.Counts['build-finished'] -ne 1 -or -not $Observation.BuildSucceeded) { $reasons.Add('missing-successful-build-finished') }
    if ($Observation.Counts['compiler-artifact'] -eq 0) { $reasons.Add('no-artifact-observed') }
    [pscustomobject]@{
        Status = if ($reasons.Count) { 'Incomplete' } else { 'Observed' }
        Scope = 'single-command-merged-output'
        ClosureComplete = $false
        CanAuthorizeGc = $false
        OriginalCommand = $Observation.OriginalCommand
        ActualCommand = $Observation.ActualCommand
        ChildExitCode = $ChildExitCode
        Reasons = $reasons.ToArray()
        EventCounts = $Observation.Counts
        FreshArtifacts = $Observation.FreshArtifacts
        LineCount = $Observation.LineCount
        Payload = 'parent LogPath and LogSha256; no duplicate event log'
    }
}

function Update-TestExecutionEvidence {
    param(
        [AllowEmptyString()][string]$Line,
        [ValidateSet("Cargo", "Unittest", "Vitest")][string]$Format = "Cargo",
        [Parameter(Mandatory = $true)][ref]$RunningTests,
        [Parameter(Mandatory = $true)][ref]$ExecutedTests
    )

    $normalized = [regex]::Replace($Line, '\x1B\[[0-?]*[ -/]*[@-~]', '').Trim()
    if ($Format -eq "Unittest") {
        if ($normalized -match '^Ran\s+([0-9]+)\s+tests?\s+in\s+[0-9.]+s$') {
            $RunningTests.Value += [int64]$Matches[1]
        } elseif ($normalized -match '^(?:OK|FAILED)(?:\s+\(([^)]*)\))?$') {
            $skipped = [int64]0
            if ($Matches[1] -match '(?:^|,\s*)skipped=([0-9]+)(?:,|$)') { $skipped = [int64]$Matches[1] }
            $ExecutedTests.Value += [Math]::Max([int64]0, $RunningTests.Value - $skipped)
        }
        return
    }
    if ($Format -eq "Vitest") {
        if ($normalized -match '^Tests\s+((?:[0-9]+\s+(?:passed|failed|skipped|todo)\s+\|\s+)*[0-9]+\s+(?:passed|failed|skipped|todo))\s+\(([0-9]+)\)$') {
            $total = [int64]$Matches[2]
            $reported = [int64]0
            $executed = [int64]0
            foreach ($count in [regex]::Matches($Matches[1], '([0-9]+)\s+(passed|failed|skipped|todo)')) {
                $reported += [int64]$count.Groups[1].Value
                if ($count.Groups[2].Value -in @("passed", "failed")) { $executed += [int64]$count.Groups[1].Value }
            }
            if ($reported -eq $total) {
                $RunningTests.Value += $total
                $ExecutedTests.Value += $executed
            }
        }
        return
    }
    # Same-run Cargo attribution must ignore summaries printed by other frameworks.
    if ($normalized -match '^running\s+([0-9]+)\s+tests?$') {
        $RunningTests.Value += [int64]$Matches[1]
        return
    }
    if ($normalized -match '^test result:\s+(?:ok|FAILED)\.\s+([0-9]+)\s+passed;\s+([0-9]+)\s+failed;') {
        $ExecutedTests.Value += [int64]$Matches[1] + [int64]$Matches[2]
    }
}

function Get-TestSectionEvidence {
    # Re-derives, from a gate's captured log, whether a specific cargo test
    # section (one "Running <kind> (<bin>)" block) actually executed tests -
    # and, when a filter stem is given, whether result lines for the filtered
    # tests executed. Direct Cargo gates and same-run attribution share this
    # proof. Test subprocesses must capture their output so interleaved child
    # lines cannot be mistaken for named parent results.
    param(
        [Parameter(Mandatory = $true)][string]$LogPath,
        [Parameter(Mandatory = $true)][string]$SectionKind,
        [Parameter(Mandatory = $true)][string]$SectionBin,
        [AllowNull()][string]$Filter,
        [string[]]$RequiredTests = @()
    )

    if (-not (Test-Path -LiteralPath $LogPath -PathType Leaf)) {
        return $null
    }
    $wantedKind = $SectionKind.Replace('\', '/')
    $wantedBin = $SectionBin.Replace('-', '_')
    $sectionLines = $null
    $sectionHeader = $null
    $afterNextSectionHeader = $false
    $reader = [IO.File]::OpenText($LogPath)
    try {
    while ($null -ne ($rawLine = $reader.ReadLine())) {
        $line = [regex]::Replace($rawLine, '\x1B\[[0-?]*[ -/]*[@-~]', '')
        if ($line -match '^\s*Doc-tests\s+' -and $null -ne $sectionLines) { break }
        if ($line -match '^\s*Running\s+(?<kind>\S.*?)\s+\((?<bin>[^)]+)\)\s*$') {
            $currentKind = $Matches["kind"].Replace('\', '/')
            $artifact = ($Matches["bin"].Replace('\', '/') -split '/')[-1]
            $artifactName = [regex]::Match($artifact, '^(?<name>.+)-[^-]+$')
            if ($null -eq $sectionLines -and
                $currentKind -eq $wantedKind -and
                $artifactName.Success -and
                $artifactName.Groups['name'].Value.Replace('-', '_') -ceq $wantedBin) {
                $sectionLines = New-Object System.Collections.Generic.List[string]
                $sectionHeader = $line.Trim()
            }
            else {
                # PowerShell can merge the next target's stderr header before
                # the prior target's stdout summary. Accept only the text up
                # to the next harness start; a repeated artifact header follows
                # the same rule and cannot lend its own test result backwards.
                if ($null -ne $sectionLines) { $afterNextSectionHeader = $true }
            }
            continue
        }
        if ($null -ne $sectionLines) {
            if ($afterNextSectionHeader -and $line -match '^\s*running\s+[0-9]+\s+tests?$') { break }
            $sectionLines.Add($line)
        }
    }
    }
    finally { $reader.Dispose() }
    if ($null -eq $sectionLines) {
        return $null
    }

    $runningTests = [int64]0
    $executedTests = [int64]0
    $announced = $false
    $pendingRuns = [System.Collections.Generic.Stack[int64]]::new()
    $parentResults = [System.Collections.Generic.List[string]]::new()
    $pendingParent = $null
    $splitResultAmbiguous = $false
    $complete = $true
    foreach ($line in $sectionLines) {
        $normalized = $line.Trim()
        # A child result or ignored case cannot prove that the selected parent test executed.
        if ($pendingRuns.Count -eq 1 -and $normalized -match '^test\s+\S+\s+\.\.\.\s+(?:ok|FAILED)\s*$') {
            $parentResults.Add($normalized)
            $pendingParent = $null
        } elseif ($pendingRuns.Count -eq 1) {
            # --nocapture can split one parent result around diagnostic output.
            $prefix = [regex]::Match($normalized, '^test\s+(\S+)\s+\.\.\.(?:\s+(.*))?$')
            if ($prefix.Success) {
                if ($pendingParent) { $splitResultAmbiguous = $true }
                $pendingParent = $null
                if (-not $splitResultAmbiguous -and $prefix.Groups[2].Value -notmatch '^(?:ignored(?:\s|,|$)|bench:)') {
                    $pendingParent = $prefix.Groups[1].Value
                }
            } elseif ($pendingParent -and $normalized -match '^(?:ok|FAILED)$') {
                $parentResults.Add("test $pendingParent ... $normalized")
                $pendingParent = $null
            }
        }
        if ($normalized -match '^running\s+([0-9]+)\s+tests?$') {
            $pendingParent = $null
            if (-not $announced) {
                $runningTests = [int64]$Matches[1]
                $announced = $true
            } elseif ($pendingRuns.Count -eq 0) { $complete = $false; break }
            $pendingRuns.Push([int64]$Matches[1])
        }
        # A child tally cannot close an enclosing run, even when their counts match.
        if ($announced -and $normalized -match '^test result:\s+(?:ok|FAILED)\.\s+([0-9]+)\s+passed;\s+([0-9]+)\s+failed;\s+([0-9]+)\s+ignored;\s+(?:([0-9]+)\s+measured;)?') {
            $pendingParent = $null
            $total = [int64]$Matches[1] + [int64]$Matches[2] + [int64]$Matches[3] + [int64]$Matches[4]
            if ($pendingRuns.Count -gt 0 -and $total -eq $runningTests -and $pendingRuns.Peek() -ne $total) {
                # An intentionally killed child has no tally; a distinct parent tally still closes the section.
                $pendingRuns.Clear()
            } elseif ($pendingRuns.Count -eq 0 -or $total -ne $pendingRuns.Pop()) { $complete = $false; break }
            if ($pendingRuns.Count -eq 0) {
                $executedTests = [int64]$Matches[1] + [int64]$Matches[2]
            }
        }
    }
    if (-not $complete -or $pendingRuns.Count -gt 0) { $executedTests = 0 }
    $filterMatches = $null
    if (-not [string]::IsNullOrWhiteSpace($Filter)) {
        $filterPattern = '^test\s+\S*' + [regex]::Escape($Filter) + '\S*\s'
        $filterMatches = @($parentResults | Where-Object { $_ -match $filterPattern }).Count
    }
    return [pscustomobject]@{
        SectionHeader = $sectionHeader
        RunningTests = $runningTests
        ExecutedTests = $executedTests
        FilterMatches = $filterMatches
        MissingTests = @($RequiredTests | Where-Object {
            $pattern = '^test\s+' + [regex]::Escape($_) + '\s+\.\.\.\s+ok\s*$'
            -not @($parentResults | Where-Object { $_ -match $pattern }).Count
        })
    }
}

function Get-RuntimeContractDefinitions {
    param([ValidateSet('execution','skills','media','storage','all')][string]$Group = 'all')
    $definitions = @(
        @('budget-work-settlement-contract','execution','claw-api','claw_api','recovery',@('budget::tests::work_settlement_waits_for_all_owners_and_wakes_every_waiter','budget::tests::work_settlement_survives_an_abandoned_wait_and_a_new_work_generation','budget::tests::work_settlement_handles_release_before_subscription_without_new_admission','budget::tests::context_budget_roundtrip_keeps_original_counters_and_deadline','budget::tests::context_budget_rejects_invalid_and_overflowing_metadata'),'lib'),
        @('provider-error-api-contract','execution','claw-api','claw_api','recovery',@(
            'runtime::tests::provider_retryability_preserves_type_without_parsing_the_message',
            'runtime::tests::provider_error_projection_keeps_the_legacy_json_shape'
        ),'lib'),
        @('device-controller-contract','execution','claw-device-bridge','robot_controller','hardware',@()),
        @('device-transport-fault-contract','execution','claw-device-bridge','tcp_device','hardware',@()),
        @('robot-brain-contract','execution','claw-runtime','robot_brain','hardware',@()),
        @('robot-tool-contract','execution','claw-tools','robot_tool','hardware',@()),
        @('execution-recovery-contract','execution','claw-runtime','execution_recovery_contract','recovery',@()),
        @('skill-sequence-contract','execution','claw-runtime','facade_skill_sequence','hardware',@()),
        @('direct-tool-request-contract','execution','claw-runtime','facade_tool_request','hardware',@('explicit_tool_uses_zero_provider_calls_and_original_owner','explicit_tool_replay_and_ack_do_not_repeat_io','explicit_tool_changed_payload_conflicts_after_ack','explicit_tool_media_digest_rejects_changed_arguments','explicit_tool_confirmation_resumes_original_child_once','explicit_tool_rejection_performs_no_leaf_io','explicit_tool_missing_context_never_falls_back_to_provider','explicit_tool_shutdown_retains_real_work_until_settlement','external_safety_declaration_cannot_enter_stop_admission','stop_admission_exhaustion_does_not_release_live_worker','embedded_single_slot_rejects_burst_before_claim_and_releases_after_ack','pending_ack_does_not_hold_single_execution_slot_or_repeat_tool','explicit_tool_cancel_registers_without_inventing_recovery_or_retiring_live_work','missing_graph_confirmation_is_durable_recovery_without_dispatch','legacy_graph_cancel_cannot_cancel_a_facade_owned_live_task')),
        @('concurrent-workflow-contract','execution','claw-runtime','concurrent_workflow_matrix','hardware',@('cancel_of_one_run_does_not_leak_into_concurrent_run','serial_workflow_mid_step_failure_stops_later_steps','cancel_one_branch_other_branches_settle_per_contract','contended_executor_permit_never_double_occupied')),
        @('embodied-concurrency-contract','execution','claw-runtime','embodied_concurrency_contract','hardware',@('stale_selection_version_is_refused_before_provider_and_executor','model_discard_gates_block_dispatch_at_executor_entry','cancel_during_model_inference_leaves_expired_decision_unexecuted','perception_and_motion_parallel_without_overriding_control','successor_takeover_leaves_no_second_controller','full_chain_observation_selects_motion_then_stop_confirms','bounded_recovery_checks_preconditions_and_caps_attempts','takeover_after_failed_skill_keeps_old_task_isolated','untrusted_stop_cannot_preempt_motion_or_revive_the_cancelled_action')),
        @('physical-permit-contract','execution','claw-runtime','claw_runtime','hardware',@('execution::tests::physical_observe_and_stop_preserve_the_unresolved_move','execution::tests::physical_pending_stop_blocks_writes_until_exact_reconciliation','execution::tests::physical_stop_after_write_admission_blocks_write_start'),'lib'),
        @('resource-settlement-contract','execution','claw-runtime','resource_settlement','recovery',@('injected_unterminable_task_is_isolated_without_side_effect_growth')),
        @('estop-load-contract','execution','claw-runtime','facade_estop_under_load','hardware',@()),
        @('failure-revoke-contract','execution','claw-runtime','failure_terminal_revoke','recovery',@()),
        @('failure-race-unit-contract','execution','claw-runtime','claw_runtime','recovery',@('facade::configured_model_tests::failed_write_pause_keeps_single_persisted_terminal','facade::configured_model_tests::failed_commit_then_old_worker_resume_commits_nothing','facade::configured_model_tests::terminal_projection_keeps_original_admission_when_diagnostics_are_busy','facade::configured_model_tests::failed_compensation_keeps_quiescing_until_storage_recovers','facade::configured_model_tests::task_version_advances_only_for_a_created_request','checkpoint::tests::failed_graph_collection_preserves_unsettled_actions','agent::tests::truncated_chat_has_no_completed_checkpoint','agent::tests::truncated_stream_has_no_completed_checkpoint','agent::tests::truncated_tool_response_cannot_dispatch','facade::configured_model_tests::truncated_response_failure_survives_restart_without_replay','agent::tests::provider_empty_results_fail_without_completion_or_replay','agent::tests::model_budget_preflight_shares_real_request_costs_and_rejects_empty_capacity','controller::tests::model_budget_snapshot_keeps_effective_values_and_original_lease','facade::configured_model_tests::admission_projection_keeps_the_three_real_gates_separate','agent::tests::legacy_scheduler_rejects_side_effects_without_request_identity','agent::tests::legacy_scheduler_cannot_create_a_trace_from_a_host_budget','storage_budget::tests::reservation_record_capacity_preserves_live_owners_and_recovers_after_release','storage_budget::tests::terminal_tail_waits_for_last_ordinary_writer_and_preserves_ack','storage_budget::tests::accounting_lock_waits_for_a_short_writer','storage_budget::tests::accounting_lock_reports_busy_after_its_deadline','storage_budget::tests::local_accounting_waiter_survives_a_long_running_writer','storage_budget::tests::unchanged_checkpoint_accounting_does_not_republish_ledger','storage_budget::tests::checkpoint_accounting_persists_main_growth_and_wal_reduction','storage_budget::tests::unchanged_checkpoint_accounting_still_rejects_capacity_overflow','storage_budget::tests::fused_wal_independent_handoff_is_durable_and_single_use','storage_budget::tests::fused_wal_initial_and_request_writes_keep_owner_and_future_tail','storage_budget::tests::fused_wal_replenishment_does_not_recreate_retired_requests','storage_budget::tests::fused_wal_rejects_invalid_demands_owner_and_capacity_before_publication','storage_budget::tests::fused_wal_publication_survives_waiter_cancellation','storage_budget::tests::fused_wal_grant_rejects_wrong_database_and_owner_without_releasing_evidence','storage_budget::tests::fused_wal_settles_real_sqlite_transaction_and_keeps_unknown_io_reserved','storage_budget::tests::fused_wal_process_kill_keeps_issued_recovery_boundary','agent::tests::reflection_cannot_erase_a_durable_text_response','agent::tests::provider_tool_calls_allow_empty_text','agent::reflection::tests::test_empty_critique_returns_provider_error','facade::configured_model_tests::shutdown_does_not_hide_recovery_after_its_snapshot','facade::configured_model_tests::shutdown_waits_for_claimed_terminal_event_to_be_persisted','agent::tools::interruption_tests::legacy_graph_input_requires_original_context_recovery','agent::tests::missing_graph_control_context_preserves_identity_and_blocks_dispatch','graph::tests::missing_confirmation_cannot_be_replaced_by_an_approval_boolean','session::tests::managed_control_rejects_a_non_cancelled_budget','graph::tests::owned_graph_control_requires_the_complete_original_owner','graph::tests::graph_resume_rejects_changed_original_resource_limits','graph::tests::frozen_child_control_rejects_payload_identity_mismatch','agent::tests::build_request_reserves_output_tools_and_protocol_headroom','agent::tests::request_tool_catalog_uses_projected_costs_without_mutating_the_lease','agent::tests::request_tool_catalog_cannot_restore_disabled_or_missing_tools','agent::tests::agent_tool_profile_filters_prompt_and_fails_closed_at_dispatch','agent::tests::test_auxiliary_requests_share_the_hard_context_budget','agent::tests::streaming_text_preserves_token_order_and_persists_final_message','session::tests::persisted_request_budget_cannot_clear_read_only','agent::process::managed_budget_tests::managed_request_budget_persists_usage_without_resetting_original_context','agent::process::managed_budget_tests::managed_budget_write_rejects_wrong_trace_and_cannot_clear_restrictions','agent::process::managed_budget_tests::managed_dependency_cancel_during_budget_write_retains_original_work','agent::process::managed_budget_tests::managed_dependency_cancel_retains_provider_work_and_blocks_replay','facade::configured_model_tests::failure_terminal_removal_revokes_executor_commit_authority','facade::configured_model_tests::idle_event_stream_failure_revokes_before_original_work_settles','facade::configured_model_tests::shutdown_preserves_control_until_original_budget_work_settles','services::tests::startup_marks_only_the_matching_interrupted_request','services::tests::startup_read_probes_close_before_lifecycle_upgrade','graph::tests::graph_write_diagnostics_preserve_owner_generation_and_work_lifetime','graph::tests::graph_write_diagnostics_bound_the_page_and_report_missing_state','facade::configured_model_tests::immediate_graph_diagnostics_report_live_control_availability','checkpoint::tests::managed_graph_runner_uses_original_trace_for_actions_and_cancel','checkpoint::tests::managed_prepared_action_and_budget_share_one_actual_wal_receipt','checkpoint::tests::managed_prepared_commit_failure_keeps_original_graph_and_allocation','checkpoint::tests::managed_prepared_receipt_contention_never_repeats_the_transaction','checkpoint::tests::managed_checkpoint_request_uses_original_trace_and_keeps_work_until_cancelled'),'lib'),
        @('skill-scope-contract','skills','claw-runtime','skill_scope','hardware',@('invalid_last_invocation_prevents_every_leaf_dispatch','skill_inherits_original_snapshot_and_budget','skill_cannot_refill_the_parent_tool_budget','skill_confirmation_resumes_the_original_child_once','effectful_skill_confirmation_resumes_the_original_child_once','rejected_effectful_skill_confirmation_performs_no_leaf_io','skill_executes_with_one_global_tool_slot','rejected_skill_confirmation_performs_no_leaf_io','cancelling_a_waiting_skill_performs_no_leaf_io','explicit_skill_uses_zero_provider_calls_and_preserves_request_identity','explicit_effectful_skill_confirmation_never_calls_the_provider','explicit_skill_rejection_never_calls_the_provider_or_leaf','guidance_modes_execute_identical_explicit_skills_without_provider_calls')),
        @('microduck-health-contract','skills','claw-runtime','microduck_health','hardware',@('microduck_health_runs_through_facade_and_reports_daemon_verdict','microduck_health_socket_changes_snapshot_and_default_is_disabled','explicit_health_ignores_model_context_budget_and_uses_zero_provider_calls','explicit_unhealthy_health_preserves_facts_and_fails_goal_without_provider_calls','explicit_motion_skill_uses_no_model_and_keeps_physical_target_unknown','explicit_motion_then_stop_preserves_feedback_and_uses_zero_provider_calls')),
        @('microduck-motion-owner-contract','execution','claw-tools','claw_tools','hardware',@('robot::microduck_motion::tests::stop_uses_original_connection_and_next_sequence','robot::microduck_motion::tests::stop_other_owner_or_snapshot_cannot_borrow_the_connection','robot::microduck_motion::tests::cancelled_original_budget_blocks_stop_before_socket_io','robot::microduck_motion::tests::lost_stop_ack_retires_original_connection_without_resending','robot::microduck_motion::tests::cancelling_original_future_interrupts_waiting_stop_and_closes_socket','robot::microduck_motion::tests::cancelling_stop_future_closes_original_rpc_without_replay','robot::microduck_motion::tests::stale_motion_cleanup_cannot_remove_a_new_holder','robot::microduck_motion::tests::stop_cannot_extend_the_original_intent_deadline','robot::microduck_motion::tests::changed_daemon_session_revokes_the_original_connection_before_stop'),'lib'),
        @('microduck-lease-renewal-contract','execution','claw-device-bridge','claw_device_bridge','hardware',@('microduck_agent::tests::renewal_preserves_lease_identity_sequence_and_stop_revocation','microduck_agent::tests::renewal_invalid_input_sends_nothing_and_refusal_preserves_original_lease','microduck_agent::tests::invalid_renewal_response_revokes_control_without_retry','microduck_agent::tests::lost_and_cancelled_renewal_discard_authority_without_resending','microduck_agent::tests::cancelled_action_closes_connection_and_cannot_be_replayed'),'lib'),
        @('microduck-action-recovery-contract','skills','claw-runtime','microduck_action_recovery','hardware',@('lost_ack_is_durable_and_reopening_never_replays_move','killed_after_prepared_reopens_uncertain_without_resending','accepted_move_requires_matching_write_and_fresh_observed_condition','motion_owner_contract::facade_stop_on_authenticated_owner_uses_original_lease_and_durable_action','motion_owner_contract::facade_same_thread_without_host_binding_does_not_grant_cross_run_ownership','motion_owner_contract::facade_bound_operator_cannot_stop_another_thread','motion_owner_contract::facade_lost_stop_ack_keeps_separate_recovery_record_and_zero_replay_io','motion_owner_contract::facade_lost_stop_ack_original_replay_schedule_keeps_zero_replay_io')),
        @('explicit-skill-cli-contract','skills','claw','cli_integration','hardware',(@('explicit_skill_cli_runs_without_a_model_and_replays_the_original_request','interrupted_explicit_skill_resumes_the_original_plan_after_template_update') + $(if (-not $IsWindows) { @('runtime_reply_reports_effective_diagnostic_limits','runtime_reply_reports_bound_model_budget_without_blocking_offline_startup') } else { @() }))),
        @('media-source-api-contract','media','claw-api','claw_api','recovery',@('media::tests::images_reject_bad_padding_trailing_bits_mime_and_both_byte_limits','mcp::tests::native_mcp_schema_and_ordered_multimedia_preserve_errors','mcp::tests::malformed_or_oversized_mcp_blocks_never_become_partial_success','types::tests::image_reference_estimate_matches_the_encoded_payload','types::context_projection_tests::retrieved_memory_cannot_receive_current_user_attachments','types::context_projection_tests::provider_projection_refuses_attachments_without_an_original_user'),'lib'),
        @('mcp-media-adapter-contract','media','claw-tools','claw_tools','recovery',@('mcp::tests::mcp_adapter_retains_native_images_structured_content_and_errors','mcp::tests::mcp_client_rejects_oversized_results_even_from_a_custom_transport'),'lib'),
        @('durable-media-contract','media','claw-runtime','claw_runtime','recovery',@('media::tests::graph_media_survives_reopen_and_replay_without_recapture_and_rejects_damage_or_wrong_owner','media::tests::collection_protects_history_and_pending_graphs_and_finishes_interrupted_deletion','media::tests::collection_reclaims_unreferenced_publication_files_and_keeps_recovery_evidence','media::tests::user_image_is_saved_once_and_checkpoint_and_history_reuse_owned_references','backup::tests::paired_backup_restores_both_databases_and_requires_reconciliation','checkpoint::tests::committed_media_references_require_original_metadata_in_the_action_transaction','agent::tests::durable_user_media_is_not_reserved_twice','context::closure_contract_tests::provider_budget_refuses_to_remove_the_latest_user_before_tool_output','context::closure_contract_tests::token_eviction_keeps_the_latest_user_and_reports_insufficient_budget','context::closure_contract_tests::message_eviction_removes_optional_history_before_the_latest_user','context::closure_contract_tests::compression_cannot_replace_the_latest_user_with_a_summary','context::closure_contract_tests::compression_without_token_savings_keeps_original_messages_and_arcs','context::closure_contract_tests::compression_cannot_insert_a_summary_inside_the_latest_tool_group','context::closure_contract_tests::history_import_keeps_the_latest_user_before_an_oversized_atomic_group','facade::configured_model_tests::manual_compression_reports_original_context_without_provider_calls','facade::configured_model_tests::manual_compression_refuses_oversized_protected_context_without_saving','facade::configured_model_tests::manual_compression_preserves_the_history_of_an_active_request','agent::tests::test_maybe_compress_accepts_token_savings_without_fewer_messages','agent::tests::test_maybe_compress_keeps_a_short_conversation_without_actual_savings','session::tests::conditional_session_projection_preserves_new_messages_and_metadata','session::tests::independent_session_writers_cannot_both_replace_the_same_snapshot','session::tests::conditional_session_projection_protects_pending_requests_and_ack','session::tests::conditional_session_projection_retains_unfinished_dependency_evidence','session::tests::conditional_session_projection_uses_managed_wal_and_reports_receipt_failure','session::tests::conditional_session_projection_accepts_legacy_json_without_optional_fields'),'lib'),
        @('context-compression-unit-contract','media','claw-memory','claw_memory','recovery',@('compression::closure_contract_tests::compression_statistics_count_metadata_even_without_assistant_text','compression::closure_contract_tests::compression_statistics_include_persistent_user_image_parts','compression::closure_contract_tests::metadata_budget_pressure_triggers_pruning_of_an_old_tool_group','compression::closure_contract_tests::compaction_keeps_the_latest_user_before_a_long_atomic_tool_group','compression::closure_contract_tests::compaction_without_actual_token_savings_keeps_the_original_conversation'),'lib'),
        @('provider-completion-contract','execution','claw-providers','claw_providers','recovery',@('ollama::tests::truncated_chat_preserves_done_reason','ollama::tests::truncated_stream_preserves_done_reason','ollama::tests::sampling_fields_are_forwarded_under_native_options','ollama::tests::nonterminal_chat_does_not_return_success'),'lib'),
        @('provider-tool-media-contract','media','claw-providers','claw_providers','recovery',@('openai::tests::native_tool_images_keep_call_source_and_do_not_replace_user_attachments','openai::tests::multiple_tool_images_follow_all_tool_outputs_in_the_atomic_group','anthropic::tests::native_tool_results_preserve_media_order_and_error_flag','ollama::tests::tool_images_are_rejected_before_provider_io'),'lib'),
        @('storage-growth-contract','storage','claw-runtime','storage_growth','recovery',@()),
        @('storage-acceptance-contract','storage','claw-runtime','storage_acceptance','recovery',@()),
        @('storage-accumulation-contract','storage','claw-runtime','storage_reservation_accumulation','recovery',@('acknowledged_requests_must_not_accumulate_storage_reservations','eight_concurrent_requests_preserve_owners_and_retire_reservations_after_ack','context_refusal_is_durable_and_replay_does_not_retry_the_provider','camera_input_budget_persistence_and_fault_recovery_use_the_original_request','unacknowledged_results_release_execution_slots_and_recover_after_ack','truncated_wal_does_not_keep_main_database_capacity_reserved')),
        @('storage-recovery-window-contract','storage','claw-runtime','claw_runtime','recovery',@('migration::tests::failed_candidate_retains_pending_marker_preimage_and_original_database','migration::tests::offline_candidate_preserves_original_files_and_quarantines_unknown_context','backup::tests::cancellation_retains_worker_locks_and_preserves_a_published_pair','backup::tests::restore_activation_failure_puts_all_sidecars_and_database_back','backup::tests::paired_restore_rejects_a_manifest_from_another_generation','backup::tests::existing_pair_can_prevent_next_reservation_and_remains_restorable','facade::configured_model_tests::acknowledgement_retention_pressure_keeps_result_and_allows_explicit_retry','facade::configured_model_tests::acknowledgement_waits_for_original_terminal_worker_before_cleanup','sqlite_backup::tests::source_limit_and_cancellation_preserve_the_previous_pair','sqlite_backup::tests::private_vfs_counts_real_sqlite_io_without_changing_default','sqlite_backup::tests::sqlite_finish_without_done_is_not_success','sqlite_backup::tests::wal_pair_verification_keeps_snapshots_self_contained'),'lib'),
        @('measured-checkpoint-unit-contract','storage','claw-runtime','claw_runtime','recovery',@('services::checkpoint_space_tests::concurrent_memory_reads_release_snapshots_before_checkpoint','services::checkpoint_space_tests::measured_checkpoint_defers_for_a_reader_then_preserves_committed_memory','services::checkpoint_space_tests::measured_checkpoint_backfills_committed_frames_while_a_writer_is_active','services::checkpoint_space_tests::measured_checkpoint_counts_existing_reservations_before_the_wal_soft_limit','services::checkpoint_space_tests::measured_checkpoint_finishes_after_a_contended_writer_releases','services::checkpoint_space_tests::checkpoint_main_growth_commitment_persists_after_receipt_settlement','services::checkpoint_space_tests::checkpoint_headroom_rejects_log_reservation_before_uncheckpointed_growth'),'lib')
    )
    if (-not $IsWindows) {
        $definitions += ,@('http-payload-contract','execution','claw-gateway','claw-gateway','hardware',@('unix::tests::http_oversized_body_and_envelope_return_413_before_host_io'),'bin')
        $definitions += ,@('model-socket-admission-contract','execution','claw','claw','hardware',@('host::provider::tests::model_socket_ordinary_queue_is_bounded_and_fifo','host::provider::tests::model_socket_cancelled_and_expired_waiters_never_claim_or_send','host::provider::tests::model_socket_disconnect_is_durable_and_blocks_unconfirmed_reuse','host::provider::tests::local_inspection_catalog_requires_original_user_and_matching_call','host::provider::tests::local_inspection_result_of_an_ordinary_goal_reaches_model_socket','host::provider::tests::multimodal_history_uses_selected_gateway_and_local_inspection_stays_text_only','host::provider::tests::local_inspection_obeys_the_context_limits_and_deadline'),'bin')
        $definitions += ,@('headless-inspection-contract','execution','claw','headless_host','hardware',@('private_host_projects_runs_and_replays_after_restart'))
    }
    foreach ($definition in $definitions) {
        if ($Group -ne 'all' -and $definition[1] -ne $Group) { continue }
        if ($definition[0] -eq 'failure-race-unit-contract') {
            $definition[5] += @('checkpoint::tests::managed_graph_real_ledger_lock_preserves_budget_and_cancellation')
            $definition[5] += @('storage_budget::tests::ledger_publication_process_kill_preserves_canonical_owner_and_unknown_receipt')
            $definition[5] += @('storage_budget::tests::ledger_io_failure_preserves_original_receipt_and_explicit_retry','storage_budget::tests::ledger_io_failure_never_delivers_an_unpublished_wal_grant','storage_budget::tests::ledger_settlement_retry_preserves_frozen_outcome_and_current_canonical','storage_budget::tests::ledger_settlement_retry_rejects_missing_or_conflicting_canonical','storage_budget::tests::ledger_settlement_retry_survives_cancelled_waiter')
            $definition[5] += @('storage_budget::tests::recovered_tail_settlement_retains_owner_and_explicit_retry','storage_budget::tests::recovered_tail_settlement_retry_survives_cancelled_waiter')
            $definition[5] += @('checkpoint::tests::managed_graph_reservation_deadline_does_not_dispatch_and_keeps_original_budget','checkpoint::tests::managed_graph_receipt_waiter_cancel_retains_committed_graph_and_work')
            $definition[5] += @('facade::configured_model_tests::admission_timeout_preserves_the_durable_claim')
            $definition[5] += @('facade::configured_model_tests::dropped_start_waiter_keeps_claim_registration_and_original_permit','facade::configured_model_tests::dropped_start_waiter_quiesces_when_claim_settlement_fails','facade::configured_model_tests::resource_pause_before_registration_cancels_the_late_claim')
            $definition[5] += @('session::review::tests::managed_governance_review_preserves_state_and_settles_real_ledger','session::review::tests::managed_profile_apply_process_kill_keeps_pair_atomic')
            $definition[5] += @('agent::tests::agent_tool_profile_projects_skill_dependencies_from_the_original_catalog','skill_run::tests::skill_guidance_projects_only_actual_original_lease_dependencies')
        }
        if ($definition[0] -eq 'skill-scope-contract') {
            $definition[5] += @('model_selected_skill_cannot_execute_a_leaf_disabled_in_the_original_profile')
        }
        if ($definition[0] -eq 'durable-media-contract') {
            $definition[5] += @(
                'session::retention::tests::managed_retention_releases_media_payload_references_before_graph_purge',
                'media::tests::independent_review_media_quota_rejects_then_recovers_after_gc',
                'media::tests::independent_review_orphan_cursor_rechecks_new_protection_and_missing_files',
                'media::tests::independent_review_orphan_cursor_survives_recreated_directory',
                'media::tests::independent_review_raw_media_page_advances_through_sparse_and_invalid_prefix',
                'facade::configured_model_tests::independent_review_periodic_media_collection_crosses_pressure_band_without_manual_gc',
                'session::retention::tests::independent_review_retention_preserves_unacknowledged_media_request',
                'session::retention::tests::independent_review_retention_compaction_rolls_back_before_graph_purge'
            )
            $definition[5] += @(
                'agent::tests::request_projection_compresses_against_net_input_allowance',
                'agent::tests::request_projection_preview_compression_and_send_share_one_assembly',
                'context::closure_contract_tests::request_soft_budget_preserves_protected_boundary_and_rounding',
                'facade::configured_model_tests::manual_compression_no_savings_keeps_session_timestamp_and_budget'
            )
        }
        if ($definition[0] -eq 'provider-completion-contract') {
            $definition[5] += @(
                'tests::http_status_classification_reaches_runtime_without_body_text_escalation',
                'tests::malformed_request_stays_permanent_despite_http_error_prefix',
                'tests::interrupted_http_body_remains_transient_before_json_decoding',
                'tests::provider_http_classification_survives_adapters_and_runtime_projection',
                'tests::complete_invalid_json_is_permanent_across_provider_adapters',
                'retry::tests::context_calls_forward_original_limits_and_release_stream_resources',
                'retry::tests::cancelled_context_calls_drop_inner_pending_work',
                'retry::tests::cancelled_context_backoff_does_not_start_another_attempt',
                'retry::tests::zero_retry_context_request_keeps_one_physical_attempt',
                'retry::tests::expired_context_does_not_start_chat_or_stream_attempts',
                'retry::tests::original_context_deadline_prevents_followup_attempts'
            )
        }
        if ($definition[0] -eq 'direct-tool-request-contract') {
            $definition[5] += @('tool_image_keeps_call_identity_through_provider_ack_and_restart_without_recapture')
            $definition[5] += @('chat_admission_rejections_do_not_create_durable_requests')
            $definition[5] += @('accepted_failed_chat_input_survives_restarts_without_reexecution','failed_chat_input_readback_checks_media_owner_integrity_and_encoded_limit')
            $definition[5] += @('profile_apply_rolls_back_failure_and_replays_after_restart','profile_apply_dropped_waiter_finishes_original_projection','profile_apply_rechecks_durable_state_before_updating_the_projection','model_apply_process_kill_reconciles_original_receipt','model_apply_rejects_unreviewed_legacy_and_changed_candidates')
            if ($IsWindows) {
                $definition[5] = @($definition[5] | Where-Object { $_ -ne 'stop_admission_exhaustion_does_not_release_live_worker' })
            }
        }
        $command = @('cargo','test','--locked','--no-fail-fast','--color','never','-p',$definition[2])
        if ($definition[2] -in @('claw-runtime','claw-tools')) { $command += @('--features','robot') }
        if ($definition[1] -eq 'media' -and $definition[2] -eq 'claw-tools') { $command += @('--features','network') }
        if ($definition[2] -eq 'claw') { $command += @('--no-default-features','--features','linux-embedded') }
        $isLibrary = $definition.Count -gt 6 -and $definition[6] -eq 'lib'
        $isBinary = $definition.Count -gt 6 -and $definition[6] -eq 'bin'
        $command += if ($isLibrary) { @('--lib') } elseif ($isBinary) { @('--bin',$definition[3]) } else { @('--test',$definition[3]) }
        [pscustomobject]@{
            Name = $definition[0]
            Group = $definition[1]
            Package = $definition[2]
            Command = $command
            Stage = $definition[4]
            Category = if ($definition[4] -eq 'recovery') { 'Recovery' } else { 'HardwareContract' }
            SectionKind = if ($isLibrary) { 'unittests src/lib.rs' } elseif ($isBinary) { 'unittests src/main.rs' } else { 'tests/' + $definition[3] + '.rs' }
            SectionBin = $definition[3]
            RequiredTests = [string[]]$definition[5]
        }
    }
}

function Get-RuntimeContractBatches {
    param([Parameter(Mandatory = $true)][object[]]$Contracts)
    foreach ($batch in @($Contracts | Group-Object {
        $selectorLength = if ($_.SectionKind -eq 'unittests src/lib.rs') { 1 } else { 2 }
        @($_.Command[0..($_.Command.Count-$selectorLength-1)]) | ConvertTo-Json -Compress
    })) {
        $first = $batch.Group[0]
        $selectorLength = if ($first.SectionKind -eq 'unittests src/lib.rs') { 1 } else { 2 }
        $command = @($first.Command[0..($first.Command.Count-$selectorLength-1)])
        foreach ($contract in $batch.Group) {
            if ($contract.SectionKind -eq 'unittests src/lib.rs') {
                if ($command -notcontains '--lib') { $command += '--lib' }
            } elseif ($contract.SectionKind -eq 'unittests src/main.rs') {
                $command += @('--bin',$contract.SectionBin)
            } else { $command += @('--test',$contract.SectionBin) }
        }
        if (-not @($batch.Group | Where-Object { $_.SectionKind -ne 'unittests src/lib.rs' -or -not $_.RequiredTests.Count }).Count) {
            $command += @('--','--exact') + @($batch.Group.RequiredTests | Sort-Object -Unique)
        }
        [pscustomobject]@{ Package=$first.Package; Command=$command; Sections=@($batch.Group) }
    }
}

function Invoke-ContractTest {
    param(
        [Parameter(Mandatory = $true)][string[]]$Command,
        [Parameter(Mandatory = $true)][ValidateSet('Cargo','Unittest','Vitest')][string]$Format,
        [string]$SectionKind,
        [string]$SectionBin,
        [string[]]$RequiredTests = @(),
        [object[]]$Sections = @(),
        [Parameter(Mandatory = $true)][string]$LogPath
    )
    if ([string]::IsNullOrEmpty($SectionKind) -ne [string]::IsNullOrEmpty($SectionBin) -or
        ($Format -ne 'Cargo' -and ($SectionKind -or $RequiredTests.Count -or $Sections.Count)) -or
        ($RequiredTests.Count -and -not $SectionKind) -or ($SectionKind -and $Sections.Count)) {
        throw 'Section evidence requires a Cargo section kind and binary'
    }
    $running = [int64]0
    $executed = [int64]0
    $bytes = [int64]0
    $truncated = $false
    $stream = [IO.FileStream]::new($LogPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
    $observation = New-CargoArtifactObservation -Command $Command
    [string[]]$actualCommand = if ($null -eq $observation) { $Command } else { $observation.ActualCommand }
    $exe = $actualCommand[0]
    $commandArgs = @($actualCommand | Select-Object -Skip 1)
    $global:LASTEXITCODE = $null
    $started = [DateTimeOffset]::UtcNow
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        & $exe @commandArgs 2>&1 | ForEach-Object {
            $line = [string]$_
            Update-CargoArtifactObservation -Observation $observation -Line $line
            Update-TestExecutionEvidence -Line $line -Format $Format -RunningTests ([ref]$running) -ExecutedTests ([ref]$executed)
            Add-BoundedLogRecord -Stream $stream -Text $line -MaxBytes 4MB -BytesWritten ([ref]$bytes) -Truncated ([ref]$truncated)
            # Publish section boundaries for live diagnosis without a disk sync per record.
            if ($line -match '^\s*(?:\x1B\[[0-?]*[ -/]*[@-~]\s*)*(?:Running\b|Doc-tests\b|test result:|Ran\b|Tests\b|OK\b|FAILED\b)') {
                $stream.Flush()
            }
            Write-Host $line
        }
        $exitCode = $LASTEXITCODE
    }
    finally {
        $timer.Stop()
        $completed = [DateTimeOffset]::UtcNow
        $stream.Dispose()
    }
    $requiredSections = if ($SectionKind) {
        @([pscustomobject]@{ SectionKind=$SectionKind; SectionBin=$SectionBin; RequiredTests=$RequiredTests })
    } else { @($Sections) }
    $passed = $null -ne $exitCode -and $exitCode -eq 0 -and -not $truncated -and $running -gt 0 -and $executed -gt 0
    $evidence = @()
    foreach ($required in $requiredSections) {
        $section = Get-TestSectionEvidence -LogPath $LogPath -SectionKind $required.SectionKind -SectionBin $required.SectionBin -RequiredTests $required.RequiredTests
        $evidence += $section
        $passed = $passed -and $null -ne $section -and $section.RunningTests -gt 0 -and
            $section.ExecutedTests -gt 0 -and $section.MissingTests.Count -eq 0
    }
    if ($requiredSections.Count) {
        $running = [int64]0
        $executed = [int64]0
        $counted = @{}
        foreach ($section in $evidence) {
            if ($null -ne $section -and -not $counted.ContainsKey($section.SectionHeader)) {
                $counted[$section.SectionHeader] = $true
                $running += $section.RunningTests
                $executed += $section.ExecutedTests
            }
        }
    }
    $failureFixture = $null
    if ($Format -eq 'Cargo' -and $IsLinux -and $null -ne $exitCode -and $exitCode -ne 0) {
        # Capture after the test process settles, while its --rm container still exists.
        try {
            $capture = @(& python3 -B (Join-Path $PSScriptRoot 'capture-test-failure.py') `
                --log $LogPath --output (Split-Path -Parent $LogPath) 2>&1)
            if ($LASTEXITCODE -ne 0) { throw ($capture -join [Environment]::NewLine) }
            $failureFixture = ($capture -join [Environment]::NewLine) | ConvertFrom-Json
        }
        catch {
            $failureFixture = [pscustomobject]@{ state='Failed'; reason=$_.Exception.Message }
            Write-Host "Failed fixture capture: $($failureFixture.reason)"
        }
        $global:LASTEXITCODE = $exitCode
    }
    [pscustomobject]@{
        Passed = $passed
        ExitCode = $exitCode
        DurationMs = $timer.ElapsedMilliseconds
        StartedUtc = $started.ToString('o')
        CompletedUtc = $completed.ToString('o')
        RunningTests = $running
        ExecutedTests = $executed
        Sections = $evidence
        LogPath = $LogPath
        LogSha256 = (Get-FileHash -LiteralPath $LogPath -Algorithm SHA256).Hash.ToLowerInvariant()
        LogTruncated = $truncated
        FailureFixture = $failureFixture
        CargoObservation = Complete-CargoArtifactObservation -Observation $observation -ChildExitCode $exitCode -LogTruncated $truncated
    }
}

function Get-ContractInput {
    param([Parameter(Mandatory = $true)][string]$Root)
    $head = & git -C $Root rev-parse HEAD
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read contract HEAD' }
    $dirty = @(& git -C $Root status --porcelain=v1)
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read contract Git state' }
    $diffs = @()
    foreach ($arguments in @(@('diff','--binary'),@('diff','--cached','--binary'))) {
        $diff = @(& git -C $Root @arguments 2>$null) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw 'Cannot hash contract diff' }
        $diffs += [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($diff))).ToLowerInvariant()
    }
    $untracked = @(& git -C $Root ls-files --others --exclude-standard)
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read untracked contract inputs' }
    [ordered]@{
        head = $head
        dirty = $dirty
        diffHashes = $diffs
        untracked = @($untracked | Sort-Object | ForEach-Object {
            [pscustomobject]@{ Path=$_; Hash=(Get-FileHash -LiteralPath (Join-Path $Root $_) -Algorithm SHA256).Hash }
        })
        locks = @(Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $Root 'Cargo.lock'),(Join-Path $Root 'crates/claw-gui/package-lock.json') | Select-Object Path,Hash)
    }
}

function Resolve-ExternalCargoTarget {
    param(
        [Parameter(Mandatory = $true)][string]$RepositoryRoot,
        [string]$RequestedPath
    )

    $candidate = if ([string]::IsNullOrWhiteSpace($RequestedPath)) {
        Join-Path ([System.IO.Path]::GetTempPath()) "fsq-claw-cargo-target-action-software"
    }
    else {
        $RequestedPath
    }
    try {
        $resolved = [System.IO.Path]::GetFullPath($candidate)
    }
    catch {
        throw "Invalid Cargo target directory '$candidate': $($_.Exception.Message)"
    }
    $pathRoot = [System.IO.Path]::GetPathRoot($resolved)
    if ($resolved.Length -gt $pathRoot.Length) {
        $resolved = $resolved.TrimEnd(
            [System.IO.Path]::DirectorySeparatorChar,
            [System.IO.Path]::AltDirectorySeparatorChar
        )
    }
    $root = $RepositoryRoot.TrimEnd([System.IO.Path]::DirectorySeparatorChar, [System.IO.Path]::AltDirectorySeparatorChar)
    $rootPrefix = $root + [System.IO.Path]::DirectorySeparatorChar
    if ($resolved.Equals($root, [System.StringComparison]::OrdinalIgnoreCase) -or
        $resolved.StartsWith($rootPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Cargo target directory must be outside the repository to prevent workspace build-artifact growth: $resolved"
    }
    $current = [System.IO.DirectoryInfo]::new($resolved)
    while ($null -ne $current) {
        if ($current.Exists -and
            (($current.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)) {
            throw "Cargo target path must not traverse a reparse point: $($current.FullName)"
        }
        $parent = $current.Parent
        if ($null -eq $parent -or $parent.FullName -eq $current.FullName) { break }
        $current = $parent
    }
    if (Test-Path -LiteralPath $resolved) {
        $item = Get-Item -LiteralPath $resolved -ErrorAction Stop
        if (-not $item.PSIsContainer) {
            throw "Cargo target path is not a directory: $resolved"
        }
        if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Cargo target directory must not be a reparse point: $resolved"
        }
    }
    return $resolved
}

function Get-CargoTargetBytes {
    param([Parameter(Mandatory = $true)][string]$TargetPath)

    $root = Get-Item -LiteralPath $TargetPath -Force -ErrorAction Stop
    if (-not $root.PSIsContainer -or
        (($root.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)) {
        throw "Cargo target must be a non-reparse directory: $TargetPath"
    }
    $pending = [System.Collections.Generic.Stack[string]]::new()
    $pending.Push($TargetPath)
    $total = [int64]0
    while ($pending.Count -gt 0) {
        foreach ($item in [IO.DirectoryInfo]::new($pending.Pop()).EnumerateFileSystemInfos()) {
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "Cargo target contains a reparse point: $($item.FullName)"
            }
            if ($item -is [IO.DirectoryInfo]) {
                $pending.Push($item.FullName)
                continue
            }
            $length = [int64]$item.Length
            if ($length -gt ([int64]::MaxValue - $total)) {
                throw "Cargo target size overflow: $TargetPath"
            }
            $total += $length
        }
    }
    return $total
}

function Assert-CargoTargetBudget {
    param([int64]$Bytes, [int64]$BudgetBytes)

    if ($Bytes -gt $BudgetBytes) {
        throw "Cargo target uses $Bytes logical bytes, exceeding the $BudgetBytes-byte budget."
    }
}


function Resolve-VerificationCacheRoot {
    param([Parameter(Mandatory = $true)][string]$RepositoryRoot,
          [string]$RequestedPath = $env:CLAW_VERIFY_CACHE_ROOT)
    $candidate = if ([string]::IsNullOrWhiteSpace($RequestedPath)) {
        [IO.Path]::GetFullPath($RepositoryRoot).TrimEnd([char[]]@('\', '/')) + '-build-cache'
    } else { $RequestedPath }
    if (-not [IO.Path]::IsPathFullyQualified($candidate) -or $candidate -match '[\r\n]') {
        throw "CLAW_VERIFY_CACHE_ROOT must be an absolute, single-line path: $candidate"
    }
    Resolve-ExternalCargoTarget -RepositoryRoot $RepositoryRoot -RequestedPath $candidate
}

function ConvertTo-VerificationOwnerPath {
    param([Parameter(Mandatory = $true)][string]$Path)
    $normalized = [IO.Path]::GetFullPath($Path).TrimEnd([char[]]@('\', '/')).Replace('\', '/')
    if ($IsWindows -or $PSVersionTable.PSEdition -eq 'Desktop') { $normalized = $normalized.ToLowerInvariant() }
    return $normalized
}

function Initialize-VerificationCache {
    param([Parameter(Mandatory = $true)][string]$RepositoryRoot,
          [Parameter(Mandatory = $true)][string]$CacheRoot)
    $resolved = Resolve-VerificationCacheRoot -RepositoryRoot $RepositoryRoot -RequestedPath $CacheRoot
    if (Test-Path -LiteralPath (Join-Path $resolved '.fsq-claw-verification-cache-migrating')) {
        throw 'Verification cache migration is incomplete. Resume the registered migration before building.'
    }
    if ((Test-Path -LiteralPath (Join-Path $resolved '.fsq-claw-verification-cache-migration.jsonl')) -and
        -not (Test-Path -LiteralPath (Join-Path $resolved '.fsq-claw-verification-cache-volume'))) {
        throw 'Native cache registration is missing; do not start an empty bind cache.'
    }
    foreach ($legacy in @('container-cargo', 'container-target')) {
        if (Test-Path -LiteralPath (Join-Path $RepositoryRoot ".tmp/$legacy")) {
            throw "Legacy verification cache still exists: .tmp/$legacy. Move the owned cache before starting a new build."
        }
    }
    if (-not (Test-Path -LiteralPath $resolved)) { [IO.Directory]::CreateDirectory($resolved) | Out-Null }
    $marker = Join-Path $resolved '.fsq-claw-verification-cache-owner'
    # Plain UTF-8 lines keep the ownership contract readable by bash and std-only xtask.
    $expected = "fsq-claw-verification-cache-v1`n$(ConvertTo-VerificationOwnerPath $RepositoryRoot)`n$(ConvertTo-VerificationOwnerPath $resolved)`n"
    if (Test-Path -LiteralPath $marker) {
        $item = Get-Item -LiteralPath $marker -Force -ErrorAction Stop
        if ($item.PSIsContainer -or $item.Attributes -band [IO.FileAttributes]::ReparsePoint -or
            $item.Length -gt 64KB -or [IO.File]::ReadAllText($marker) -cne $expected) {
            throw "Verification cache ownership does not match this repository/path: $resolved"
        }
    } else {
        if (@(Get-ChildItem -LiteralPath $resolved -Force -ErrorAction Stop).Count) {
            throw "Verification cache has contents but no ownership marker: $resolved"
        }
        $stream = [IO.File]::Open($marker, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        try { $bytes = [Text.UTF8Encoding]::new($false).GetBytes($expected); $stream.Write($bytes, 0, $bytes.Length); $stream.Flush($true) }
        finally { $stream.Dispose() }
    }
    if (Get-VerificationCacheVolume -RepositoryRoot $RepositoryRoot -CacheRoot $resolved) { return $resolved }
    foreach ($directory in @('cargo', 'target')) {
        $path = Join-Path $resolved $directory
        $null = Resolve-ExternalCargoTarget -RepositoryRoot $RepositoryRoot -RequestedPath $path
        [IO.Directory]::CreateDirectory($path) | Out-Null
    }
    return $resolved
}

function Assert-VerificationCacheBudget {
    param([Parameter(Mandatory = $true)][string]$CacheRoot)
    $bytes = Get-CargoTargetBytes -TargetPath $CacheRoot
    if ($env:CLAW_VERIFY -eq '1' -and $env:CLAW_VERIFY_CACHE_CONTROL -and $env:CLAW_VERIFY_CACHE_ROOT -and
        [IO.Path]::GetFullPath($CacheRoot) -ceq [IO.Path]::GetFullPath($env:CLAW_VERIFY_CACHE_ROOT)) {
        $control = [IO.Path]::GetFullPath($env:CLAW_VERIFY_CACHE_CONTROL)
        if ($control -ceq [IO.Path]::GetFullPath($CacheRoot)) { throw 'Native cache and control root must be distinct' }
        $controlBytes = Get-CargoTargetBytes -TargetPath $control
        if ($controlBytes -gt ([int64]::MaxValue - $bytes)) { throw 'Joint verification cache size overflow' }
        $bytes += $controlBytes
        $registration = [IO.File]::ReadAllLines((Join-Path $control '.fsq-claw-verification-cache-volume'))
        if ($registration.Count -ne 4 -or $registration[0] -cne 'fsq-claw-verification-volume-v1' -or
            $registration[3] -cnotmatch '^[a-z0-9][a-z0-9_.-]{0,127}$') { throw 'Invalid native cache registration' }
        $owner = "fsq-claw-verification-cache-v1`n$($registration[1])`n$($registration[2])`n"
        foreach ($root in @($control, $CacheRoot)) {
            if ([IO.File]::ReadAllText((Join-Path $root '.fsq-claw-verification-cache-owner')) -cne $owner) {
                throw 'Native cache owner differs from its control root'
            }
        }
        if ((Test-Path -LiteralPath (Join-Path $control '.fsq-claw-verification-cache-migrating')) -or
            (Test-Path -LiteralPath (Join-Path $control 'cargo')) -or
            (Test-Path -LiteralPath (Join-Path $control 'target'))) { throw 'Native cache migration is incomplete' }
    }
    Assert-CargoTargetBudget -Bytes $bytes -BudgetBytes (8GB)
    return $bytes
}

function Get-VerificationCacheVolume {
    param([Parameter(Mandatory = $true)][string]$RepositoryRoot,
          [Parameter(Mandatory = $true)][string]$CacheRoot)
    $marker = Join-Path $CacheRoot '.fsq-claw-verification-cache-volume'
    if (-not (Test-Path -LiteralPath $marker)) { return $null }
    $item = Get-Item -LiteralPath $marker -Force -ErrorAction Stop
    if ($item.PSIsContainer -or $item.Attributes -band [IO.FileAttributes]::ReparsePoint -or $item.Length -gt 64KB) {
        throw 'Invalid native verification cache descriptor'
    }
    $lines = [IO.File]::ReadAllLines($marker)
    if ($lines.Count -ne 4 -or $lines[0] -cne 'fsq-claw-verification-volume-v1' -or
        $lines[1] -cne (ConvertTo-VerificationOwnerPath $RepositoryRoot) -or
        $lines[2] -cne (ConvertTo-VerificationOwnerPath $CacheRoot) -or
        $lines[3] -cnotmatch '^[a-z0-9][a-z0-9_.-]{0,127}$') {
        throw 'Native verification cache descriptor does not match the repository/path/volume'
    }
    foreach ($part in @('cargo', 'target')) {
        if (Test-Path -LiteralPath (Join-Path $CacheRoot $part)) { throw 'Legacy cache data remains after native volume registration' }
    }
    return $lines[3]
}

function Get-VerificationCacheMounts {
    param([Parameter(Mandatory = $true)][string]$RepositoryRoot,
          [Parameter(Mandatory = $true)][string]$CacheRoot,
          [string]$DockerCommand = 'docker')
    $volume = Get-VerificationCacheVolume -RepositoryRoot $RepositoryRoot -CacheRoot $CacheRoot
    $hostRoot = $CacheRoot.Replace('\', '/')
    if (-not $volume) {
        return @('-v', "${hostRoot}:/verify-cache:ro", '-v', "${hostRoot}/cargo:/cargo", '-v', "${hostRoot}/target:/target")
    }
    $format = '{{printf "%s\n%s\n%s\n%s\n" .Driver (index .Labels "io.fsq.claw.verify-cache.schema") (index .Labels "io.fsq.claw.verify-cache.repository") (index .Labels "io.fsq.claw.verify-cache.root")}}'
    $actual = @(& $DockerCommand volume inspect --format $format $volume 2>$null)
    $expected = @('local', '1', (ConvertTo-VerificationOwnerPath $RepositoryRoot), (ConvertTo-VerificationOwnerPath $CacheRoot))
    if ($LASTEXITCODE -ne 0 -or ($actual -join "`n").TrimEnd("`n", "`r") -cne ($expected -join "`n")) {
        throw "Native verification volume is missing or has a different owner: $volume"
    }
    return @('--mount', "type=volume,source=$volume,target=/verify-cache,readonly,volume-nocopy",
             '--mount', "type=volume,source=$volume,target=/cargo,volume-subpath=cargo,volume-nocopy",
             '--mount', "type=volume,source=$volume,target=/target,volume-subpath=target,volume-nocopy",
             '-v', "${hostRoot}:/verify-cache-control:ro", '-e', 'CLAW_VERIFY_CACHE_CONTROL=/verify-cache-control')
}

Export-ModuleMember -Function New-CargoArtifactObservation,Update-CargoArtifactObservation,Complete-CargoArtifactObservation,Add-BoundedLogRecord,Update-TestExecutionEvidence,Get-TestSectionEvidence,Get-RuntimeContractDefinitions,Get-RuntimeContractBatches,Invoke-ContractTest,Get-ContractInput,Resolve-ExternalCargoTarget,Get-CargoTargetBytes,Assert-CargoTargetBudget,Resolve-VerificationCacheRoot,ConvertTo-VerificationOwnerPath,Initialize-VerificationCache,Assert-VerificationCacheBudget,Get-VerificationCacheVolume,Get-VerificationCacheMounts
