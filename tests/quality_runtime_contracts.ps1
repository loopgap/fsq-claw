$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$repoRoot = Split-Path -Parent $PSScriptRoot
$temporaryRoot = [IO.Path]::GetFullPath((Join-Path $repoRoot '.tmp'))
$fixtureRoot = Join-Path $temporaryRoot ('runtime-contracts-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $fixtureRoot -Force | Out-Null
try {
    $wrapper = Join-Path $repoRoot 'scripts/check-test-execution.ps1'
    Import-Module (Join-Path $repoRoot 'scripts/quality-contracts.psm1') -Force
    $contracts = @(Get-RuntimeContractDefinitions)
    $manifest = Get-Content -LiteralPath (Join-Path $repoRoot 'scripts/runtime-contracts.json') -Raw | ConvertFrom-Json -AsHashtable
    $windowsContracts = @(Get-RuntimeContractDefinitions -Platform windows)
    $nonWindowsContracts = @(Get-RuntimeContractDefinitions -Platform nonWindows)
    $manifestPlatform = if ($IsWindows) { 'windows' } else { 'nonWindows' }
    $manifestCurrentContracts = @($manifest.contracts | Where-Object {
        -not $_.ContainsKey('platforms') -or $_.platforms -contains $manifestPlatform
    })
    if ($manifest.schemaVersion -ne 1 -or $contracts.Count -ne $manifestCurrentContracts.Count -or
        @($contracts.Name | Sort-Object -Unique).Count -ne $contracts.Count -or
        @($windowsContracts | Where-Object { $_.Name -in @('http-payload-contract','model-socket-admission-contract','headless-inspection-contract') }).Count -or
        @($nonWindowsContracts | Where-Object { $_.Name -in @('http-payload-contract','model-socket-admission-contract','headless-inspection-contract') }).Count -ne 3) {
        throw 'The shared runtime contract manifest must be valid and preserve platform-specific entries'
    }
    $windowsTool = @($windowsContracts | Where-Object Name -eq 'direct-tool-request-contract')[0]
    $nonWindowsTool = @($nonWindowsContracts | Where-Object Name -eq 'direct-tool-request-contract')[0]
    $windowsCli = @($windowsContracts | Where-Object Name -eq 'explicit-skill-cli-contract')[0]
    $nonWindowsCli = @($nonWindowsContracts | Where-Object Name -eq 'explicit-skill-cli-contract')[0]
    if ($windowsTool.RequiredTests -contains 'stop_admission_exhaustion_does_not_release_live_worker' -or
        $nonWindowsTool.RequiredTests -notcontains 'stop_admission_exhaustion_does_not_release_live_worker' -or
        @($nonWindowsCli.RequiredTests | Where-Object { $windowsCli.RequiredTests -notcontains $_ }).Count -ne 2) {
        throw 'Unix-only runtime tests must remain scoped to their supported platform'
    }
    $nonWindowsModelSocket = @($nonWindowsContracts | Where-Object Name -eq 'model-socket-admission-contract')[0]
    $nonWindowsCliBatch = @(Get-RuntimeContractBatches -Contracts @($nonWindowsModelSocket, $nonWindowsCli))
    if ($nonWindowsCliBatch.Count -ne 1 -or $nonWindowsCliBatch[0].Sections.Count -ne 2 -or
        @($nonWindowsCliBatch[0].Command | Where-Object { $_ -eq '--bin' }).Count -ne 1 -or
        @($nonWindowsCliBatch[0].Command | Where-Object { $_ -eq '--test' }).Count -ne 1 -or
        $nonWindowsCliBatch[0].Command -contains '--exact') {
        throw 'Non-Windows model socket and CLI contracts must share one batch with separate evidence sections'
    }
    $fixtureModule = Join-Path $fixtureRoot 'quality-contract-fixture.psm1'
    Copy-Item -LiteralPath (Join-Path $repoRoot 'scripts/quality-contracts.psm1') -Destination $fixtureModule
    Copy-Item -LiteralPath (Join-Path $repoRoot 'scripts/runtime-contracts.json') -Destination (Join-Path $fixtureRoot 'runtime-contracts.json')
    $invalidManifest = Get-Content -LiteralPath (Join-Path $fixtureRoot 'runtime-contracts.json') -Raw | ConvertFrom-Json -AsHashtable
    $invalidManifest.schemaVersion = 99
    $invalidManifest | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $fixtureRoot 'runtime-contracts.json') -Encoding utf8
    Import-Module $fixtureModule -Force
    $invalidManifestRejected = $false
    try { $null = Get-RuntimeContractDefinitions } catch { $invalidManifestRejected = $true }
    Remove-Module quality-contract-fixture -ErrorAction SilentlyContinue
    Import-Module (Join-Path $repoRoot 'scripts/quality-contracts.psm1') -Force
    if (-not $invalidManifestRejected) { throw 'Unsupported runtime contract manifests must fail closed' }
    $settlement = @($contracts | Where-Object Name -eq 'budget-work-settlement-contract')
    $settlementCases = @('budget::tests::work_settlement_waits_for_all_owners_and_wakes_every_waiter','budget::tests::work_settlement_survives_an_abandoned_wait_and_a_new_work_generation','budget::tests::work_settlement_handles_release_before_subscription_without_new_admission','budget::tests::context_budget_roundtrip_keeps_original_counters_and_deadline','budget::tests::context_budget_rejects_invalid_and_overflowing_metadata')
    if ($settlement.Count -ne 1 -or $settlement[0].Package -ne 'claw-api' -or $settlement[0].Command -notcontains '--lib' -or
        (($settlement[0].RequiredTests | Sort-Object) -join ',') -cne (($settlementCases | Sort-Object) -join ',')) {
        throw 'Real work settlement must retain its native multiwaiter, cancellation and readmission regressions'
    }
    $providerErrorApi = @($contracts | Where-Object Name -eq 'provider-error-api-contract')
    $providerErrorApiCases = @(
        'runtime::tests::provider_retryability_preserves_type_without_parsing_the_message',
        'runtime::tests::provider_error_projection_keeps_the_legacy_json_shape'
    )
    if ($providerErrorApi.Count -ne 1 -or $providerErrorApi[0].Group -ne 'execution' -or
        $providerErrorApi[0].Stage -ne 'recovery' -or $providerErrorApi[0].Package -ne 'claw-api' -or
        $providerErrorApi[0].SectionKind -ne 'unittests src/lib.rs' -or $providerErrorApi[0].SectionBin -ne 'claw_api' -or
        $providerErrorApi[0].Command -notcontains '--lib' -or
        (($providerErrorApi[0].RequiredTests | Sort-Object) -join ',') -cne (($providerErrorApiCases | Sort-Object) -join ',')) {
        throw 'Provider error projection must preserve typed retryability and its existing JSON shape'
    }
    $contextCases = @('agent::tests::build_request_reserves_output_tools_and_protocol_headroom','agent::tests::request_tool_catalog_uses_projected_costs_without_mutating_the_lease','agent::tests::request_tool_catalog_cannot_restore_disabled_or_missing_tools','agent::tests::agent_tool_profile_filters_prompt_and_fails_closed_at_dispatch','agent::tests::test_auxiliary_requests_share_the_hard_context_budget','agent::tests::streaming_text_preserves_token_order_and_persists_final_message','session::tests::persisted_request_budget_cannot_clear_read_only','services::tests::startup_read_probes_close_before_lifecycle_upgrade')
    $failureCases = @(($contracts | Where-Object Name -eq 'failure-race-unit-contract').RequiredTests)
    $contextCases += @('agent::tests::agent_tool_profile_projects_skill_dependencies_from_the_original_catalog','skill_run::tests::skill_guidance_projects_only_actual_original_lease_dependencies')
    if (@($contextCases | Where-Object { $failureCases -notcontains $_ }).Count) {
        throw 'Primary context, auxiliary isolation, text-stream catalog and durable decoding regressions must remain required'
    }
    $claimCases = @('facade::configured_model_tests::dropped_start_waiter_keeps_claim_registration_and_original_permit','facade::configured_model_tests::dropped_start_waiter_quiesces_when_claim_settlement_fails','facade::configured_model_tests::resource_pause_before_registration_cancels_the_late_claim')
    $claimCases += @('facade::configured_model_tests::admission_timeout_preserves_the_durable_claim')
    if (@($claimCases | Where-Object { $failureCases -notcontains $_ }).Count) {
        throw 'Admission handoff must retain original durable claim, failed settlement and resource-pause regressions'
    }
    $payload = @($contracts | Where-Object Name -eq 'http-payload-contract')
    if (($IsWindows -and $payload.Count -ne 0) -or (-not $IsWindows -and (
        $payload.Count -ne 1 -or $payload[0].Package -ne 'claw-gateway' -or
        $payload[0].SectionKind -ne 'unittests src/main.rs' -or $payload[0].SectionBin -ne 'claw-gateway' -or
        $payload[0].RequiredTests.Count -ne 1 -or
        $payload[0].RequiredTests -notcontains 'unix::tests::http_oversized_body_and_envelope_return_413_before_host_io'
    ))) {
        throw 'Linux HTTP payload limits require the real pre-I/O boundary regression'
    }
    $scope = @($contracts | Where-Object Name -eq 'skill-scope-contract')
    $scopeCases = @($scope[0].RequiredTests)
    $addedScopeCases = @('guidance_modes_execute_identical_explicit_skills_without_provider_calls','model_selected_skill_cannot_execute_a_leaf_disabled_in_the_original_profile')
    $requiredScopeCases = @('invalid_last_invocation_prevents_every_leaf_dispatch','skill_inherits_original_snapshot_and_budget','skill_cannot_refill_the_parent_tool_budget','skill_confirmation_resumes_the_original_child_once','effectful_skill_confirmation_resumes_the_original_child_once','rejected_effectful_skill_confirmation_performs_no_leaf_io','skill_executes_with_one_global_tool_slot','rejected_skill_confirmation_performs_no_leaf_io','cancelling_a_waiting_skill_performs_no_leaf_io') + $addedScopeCases
    if (($contracts.Name | Sort-Object -Unique).Count -ne $contracts.Count -or
        @(@('skill-scope-contract','microduck-health-contract','microduck-action-recovery-contract','explicit-skill-cli-contract') | Where-Object { $contracts.Name -notcontains $_ }).Count -or
        @($requiredScopeCases | Where-Object { $scopeCases -notcontains $_ }).Count) {
        throw 'Runtime contract registry lost a target or required regression'
    }
    $motion = @($contracts | Where-Object Name -eq 'microduck-motion-owner-contract')
    $requiredMotion = @('robot::microduck_motion::tests::stop_uses_original_connection_and_next_sequence','robot::microduck_motion::tests::stop_other_owner_or_snapshot_cannot_borrow_the_connection','robot::microduck_motion::tests::cancelled_original_budget_blocks_stop_before_socket_io','robot::microduck_motion::tests::lost_stop_ack_retires_original_connection_without_resending','robot::microduck_motion::tests::cancelling_original_future_interrupts_waiting_stop_and_closes_socket','robot::microduck_motion::tests::cancelling_stop_future_closes_original_rpc_without_replay','robot::microduck_motion::tests::stale_motion_cleanup_cannot_remove_a_new_holder','robot::microduck_motion::tests::stop_cannot_extend_the_original_intent_deadline','robot::microduck_motion::tests::changed_daemon_session_revokes_the_original_connection_before_stop')
    $renewal = @($contracts | Where-Object Name -eq 'microduck-lease-renewal-contract')
    $requiredRenewal = @('microduck_agent::tests::renewal_preserves_lease_identity_sequence_and_stop_revocation','microduck_agent::tests::renewal_invalid_input_sends_nothing_and_refusal_preserves_original_lease','microduck_agent::tests::invalid_renewal_response_revokes_control_without_retry','microduck_agent::tests::lost_and_cancelled_renewal_discard_authority_without_resending','microduck_agent::tests::cancelled_action_closes_connection_and_cannot_be_replayed')
    $recovery = @($contracts | Where-Object Name -eq 'microduck-action-recovery-contract')
    $addedRecoveryCases = @('motion_owner_contract::facade_lost_stop_ack_original_replay_schedule_keeps_zero_replay_io')
    $requiredRecovery = @('motion_owner_contract::facade_stop_on_authenticated_owner_uses_original_lease_and_durable_action','motion_owner_contract::facade_same_thread_without_host_binding_does_not_grant_cross_run_ownership','motion_owner_contract::facade_bound_operator_cannot_stop_another_thread','motion_owner_contract::facade_lost_stop_ack_keeps_separate_recovery_record_and_zero_replay_io') + $addedRecoveryCases
    if ($motion.Count -ne 1 -or $motion[0].Package -ne 'claw-tools' -or $motion[0].Stage -ne 'hardware' -or
        $motion[0].SectionKind -ne 'unittests src/lib.rs' -or $motion[0].SectionBin -ne 'claw_tools' -or
        $motion[0].Command -notcontains 'robot' -or $motion[0].Command -notcontains '--lib' -or
        (($motion[0].RequiredTests | Sort-Object) -join ',') -cne (($requiredMotion | Sort-Object) -join ',') -or
        $renewal.Count -ne 1 -or $renewal[0].Package -ne 'claw-device-bridge' -or $renewal[0].Stage -ne 'hardware' -or
        $renewal[0].SectionKind -ne 'unittests src/lib.rs' -or $renewal[0].SectionBin -ne 'claw_device_bridge' -or
        $renewal[0].Command -notcontains '--lib' -or
        (($renewal[0].RequiredTests | Sort-Object) -join ',') -cne (($requiredRenewal | Sort-Object) -join ',') -or
        $recovery.Count -ne 1 -or @($requiredRecovery | Where-Object { $recovery[0].RequiredTests -notcontains $_ }).Count) {
        throw 'Original connection, owner isolation, renewal and cancellation must retain their native executable regressions'
    }
    $modelSocket = @($contracts | Where-Object Name -eq 'model-socket-admission-contract')
    $requiredModelSocket = @('host::provider::tests::model_socket_ordinary_queue_is_bounded_and_fifo','host::provider::tests::model_socket_cancelled_and_expired_waiters_never_claim_or_send','host::provider::tests::model_socket_disconnect_is_durable_and_blocks_unconfirmed_reuse','host::provider::tests::local_inspection_catalog_requires_original_user_and_matching_call','host::provider::tests::local_inspection_result_of_an_ordinary_goal_reaches_model_socket','host::provider::tests::multimodal_history_uses_selected_gateway_and_local_inspection_stays_text_only','host::provider::tests::local_inspection_obeys_the_context_limits_and_deadline')
    if ($IsWindows) {
        if ($modelSocket.Count) { throw 'Unix model socket evidence cannot be inferred on Windows' }
    } elseif ($modelSocket.Count -ne 1 -or $modelSocket[0].Group -ne 'execution' -or
        $modelSocket[0].SectionKind -ne 'unittests src/main.rs' -or $modelSocket[0].SectionBin -ne 'claw' -or
        $modelSocket[0].Command -notcontains '--bin' -or $modelSocket[0].Command -notcontains 'linux-embedded' -or
        (($modelSocket[0].RequiredTests | Sort-Object) -join ',') -cne (($requiredModelSocket | Sort-Object) -join ',')) {
        throw 'Ordinary admission requires all native model socket and durable replay regressions'
    }
    $headless = @($contracts | Where-Object Name -eq 'headless-inspection-contract')
    if (($IsWindows -and $headless.Count) -or (-not $IsWindows -and (
        $headless.Count -ne 1 -or $headless[0].Package -ne 'claw' -or
        $headless[0].Command -notcontains 'linux-embedded' -or
        $headless[0].RequiredTests.Count -ne 1 -or
        $headless[0].RequiredTests -notcontains 'private_host_projects_runs_and_replays_after_restart'
    ))) { throw 'Default offline health must retain real request, ACK, replay and restart evidence on Linux' }
    if (-not $IsWindows) {
        $hostBatch = @(Get-RuntimeContractBatches -Contracts @($modelSocket[0], ($contracts | Where-Object Name -eq 'explicit-skill-cli-contract')))
        if ($hostBatch.Count -ne 1 -or $hostBatch[0].Sections.Count -ne 2 -or
            @($hostBatch[0].Command | Where-Object { $_ -eq '--bin' }).Count -ne 1 -or
            @($hostBatch[0].Command | Where-Object { $_ -eq '--test' }).Count -ne 1 -or
            $hostBatch[0].Command -notcontains 'claw' -or $hostBatch[0].Command -notcontains 'cli_integration' -or
            $hostBatch[0].Command -contains '--exact') {
            throw 'Compatible binary and CLI contracts must run once with separate evidence attribution'
        }
    }
    $skills = @(Get-RuntimeContractDefinitions -Group skills | Where-Object Package -eq 'claw-runtime')
    $directTool = @($contracts | Where-Object Name -eq 'direct-tool-request-contract')
    $governanceToolCases = @('profile_apply_rolls_back_failure_and_replays_after_restart','profile_apply_dropped_waiter_finishes_original_projection','profile_apply_rechecks_durable_state_before_updating_the_projection','model_apply_process_kill_reconciles_original_receipt','model_apply_rejects_unreviewed_legacy_and_changed_candidates')
    $toolMediaCases = @('tool_image_keeps_call_identity_through_provider_ack_and_restart_without_recapture')
    $profileUnitCases = @('session::review::tests::managed_governance_review_preserves_state_and_settles_real_ledger','session::review::tests::managed_profile_apply_process_kill_keeps_pair_atomic')
    if (@($profileUnitCases | Where-Object { $failureCases -notcontains $_ }).Count) {
        throw 'Tool profile application requires original governance receipts and real commit-boundary process kills'
    }
    $requiredToolCases = @('explicit_tool_uses_zero_provider_calls_and_original_owner','explicit_tool_replay_and_ack_do_not_repeat_io','explicit_tool_changed_payload_conflicts_after_ack','explicit_tool_media_digest_rejects_changed_arguments','explicit_tool_confirmation_resumes_original_child_once','explicit_tool_rejection_performs_no_leaf_io','explicit_tool_missing_context_never_falls_back_to_provider','explicit_tool_shutdown_retains_real_work_until_settlement','external_safety_declaration_cannot_enter_stop_admission','stop_admission_exhaustion_does_not_release_live_worker','embedded_single_slot_rejects_burst_before_claim_and_releases_after_ack','pending_ack_does_not_hold_single_execution_slot_or_repeat_tool','explicit_tool_cancel_registers_without_inventing_recovery_or_retiring_live_work','missing_graph_confirmation_is_durable_recovery_without_dispatch','legacy_graph_cancel_cannot_cancel_a_facade_owned_live_task')
    $requiredToolCases += $governanceToolCases
    $requiredToolCases += $toolMediaCases
    $requiredToolCases += @('chat_admission_rejections_do_not_create_durable_requests')
    $requiredToolCases += @('accepted_failed_chat_input_survives_restarts_without_reexecution','failed_chat_input_readback_checks_media_owner_integrity_and_encoded_limit')
    if ($IsWindows) { $requiredToolCases = @($requiredToolCases | Where-Object { $_ -ne 'stop_admission_exhaustion_does_not_release_live_worker' }) }
    if (($IsWindows -and $directTool[0].RequiredTests -contains 'stop_admission_exhaustion_does_not_release_live_worker') -or
        (-not $IsWindows -and $directTool[0].RequiredTests -notcontains 'stop_admission_exhaustion_does_not_release_live_worker')) {
        throw 'The Unix stop-socket regression must remain required only where its actual cfg compiles'
    }
    if ($directTool.Count -ne 1 -or $directTool[0].Group -ne 'execution' -or $directTool[0].Stage -ne 'hardware' -or
        $directTool[0].SectionKind -ne 'tests/facade_tool_request.rs' -or $directTool[0].SectionBin -ne 'facade_tool_request' -or
        $directTool[0].Command -notcontains 'robot' -or
        (($directTool[0].RequiredTests | Sort-Object) -join ',') -cne (($requiredToolCases | Sort-Object) -join ',')) {
        throw 'Owned direct tools and the live stop slot must retain every frozen executable regression'
    }
    $batches = @(Get-RuntimeContractBatches -Contracts $skills)
    $storage = @($contracts | Where-Object Name -eq 'storage-accumulation-contract')
    $addedStorageCases = @('unacknowledged_results_release_execution_slots_and_recover_after_ack','truncated_wal_does_not_keep_main_database_capacity_reserved')
    $requiredStorageCases = @('acknowledged_requests_must_not_accumulate_storage_reservations','eight_concurrent_requests_preserve_owners_and_retire_reservations_after_ack','context_refusal_is_durable_and_replay_does_not_retry_the_provider','camera_input_budget_persistence_and_fault_recovery_use_the_original_request') + $addedStorageCases
    if ($storage.Count -ne 1 -or $storage[0].SectionKind -ne 'tests/storage_reservation_accumulation.rs' -or
        (($storage[0].RequiredTests | Sort-Object) -join ',') -cne (($requiredStorageCases | Sort-Object) -join ',')) {
        throw 'Sequential, concurrent, context-refusal and persistent-picture regressions must remain required in one target'
    }
    $recoveryWindows = @($contracts | Where-Object Name -eq 'storage-recovery-window-contract')
    $requiredRecoveryCases = @('migration::tests::failed_candidate_retains_pending_marker_preimage_and_original_database','migration::tests::offline_candidate_preserves_original_files_and_quarantines_unknown_context','backup::tests::cancellation_retains_worker_locks_and_preserves_a_published_pair','backup::tests::restore_activation_failure_puts_all_sidecars_and_database_back','backup::tests::paired_restore_rejects_a_manifest_from_another_generation','backup::tests::existing_pair_can_prevent_next_reservation_and_remains_restorable','facade::configured_model_tests::acknowledgement_retention_pressure_keeps_result_and_allows_explicit_retry','facade::configured_model_tests::acknowledgement_waits_for_original_terminal_worker_before_cleanup','sqlite_backup::tests::source_limit_and_cancellation_preserve_the_previous_pair','sqlite_backup::tests::private_vfs_counts_real_sqlite_io_without_changing_default','sqlite_backup::tests::sqlite_finish_without_done_is_not_success','sqlite_backup::tests::wal_pair_verification_keeps_snapshots_self_contained')
    if ($recoveryWindows.Count -ne 1 -or $recoveryWindows[0].Group -ne 'storage' -or
        $recoveryWindows[0].Stage -ne 'recovery' -or $recoveryWindows[0].SectionKind -ne 'unittests src/lib.rs' -or
        (($recoveryWindows[0].RequiredTests | Sort-Object) -join ',') -cne (($requiredRecoveryCases | Sort-Object) -join ',')) {
        throw 'Storage recovery windows must retain every executable migration, cancellation and restore regression'
    }
    if ($batches.Count -ne 1 -or @($batches[0].Command | Where-Object { $_ -eq '--test' }).Count -ne 3) {
        throw 'Compatible targets must share one Cargo invocation'
    }
    if (@(Get-RuntimeContractBatches -Contracts @(Get-RuntimeContractDefinitions -Group skills)).Count -ne 2) { throw 'Headless CLI and runtime features must not share one Cargo batch' }
    $media = @(Get-RuntimeContractDefinitions -Group media)
    foreach ($stagePlan in @(@{Stage='all';Groups=@('all')},@{Stage='hardware';Groups=@('execution','skills')},@{Stage='recovery';Groups=@('media','storage')})) {
        $plan = @(& pwsh -NoProfile -File (Join-Path $repoRoot 'scripts/quality-check.ps1') -Stage $stagePlan.Stage -PlanOnly 2>&1)
        if ($LASTEXITCODE -ne 0) { throw 'Quality plan failed' }
        $batchEntries = @($plan | Where-Object { $_ -match 'scripts/check-test-execution\.ps1 -Group \w+$' })
        if ($batchEntries.Count -ne $stagePlan.Groups.Count) { throw "Quality '$($stagePlan.Stage)' must not duplicate compatible batches" }
        foreach ($group in $stagePlan.Groups) {
            if (@($batchEntries | Where-Object { $_ -match ('-Group ' + $group + '$') }).Count -ne 1) {
                throw "Local quality gates lost the '$group' batch and its same-run attribution"
            }
        }
        foreach ($contract in @($contracts | Where-Object { $stagePlan.Stage -eq 'all' -or $_.Stage -eq $stagePlan.Stage })) {
            $sourceGroup = if ($stagePlan.Stage -eq 'all') { 'all' } else { $contract.Group }
            if (@($plan | Where-Object { $_ -match ('-Name ' + [regex]::Escape($contract.Name) + ' \[same-run attribution to runtime-' + $sourceGroup + '-contracts\]$') }).Count -ne 1) {
                throw "Quality lost the same-run evidence source for '$($contract.Name)'"
            }
        }
    }
    $allBatches = @(Get-RuntimeContractBatches -Contracts $contracts)
    if (@($allBatches | Where-Object { $_.Command -notcontains '--no-fail-fast' }).Count -or
        (($allBatches.Sections.Name | Sort-Object) -join ',') -cne (($contracts.Name | Sort-Object) -join ',')) {
        throw 'Combined contracts must execute every target even after another target fails'
    }
    $workflow = [IO.File]::ReadAllText((Join-Path $repoRoot '.github/workflows/quality.yml'))
    if ([regex]::Matches($workflow, '(?m)^\s+run: ./scripts/check-test-execution\.ps1 -Group all\s*$').Count -ne 1) {
        throw 'CI must include every runtime group and use the shared evidence parser'
    }
    $qualityTokens = $null
    $qualityErrors = $null
    $qualityAst = [Management.Automation.Language.Parser]::ParseFile((Join-Path $repoRoot 'scripts/quality-check.ps1'), [ref]$qualityTokens, [ref]$qualityErrors)
    if ($qualityErrors.Count) { throw 'Quality script does not parse' }
    $attributionDefinition = $qualityAst.Find({ param($node)
        $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'New-AttributionGateResult'
    }, $true)
    if ($null -eq $attributionDefinition) { throw 'Missing same-run evidence adapter' }
    . ([scriptblock]::Create($attributionDefinition.Extent.Text))
    function Format-Command { param([string[]]$Command) $Command -join ' ' }
    function Get-AttributionPostRepository { [pscustomobject]@{ Root=$repoRoot; Commit='fixture'; Dirty=$true } }
    $uv = Get-Command uv -CommandType Application -ErrorAction Stop | Select-Object -First 1
    $pythonVersion = if ($env:CI -eq 'true') { '3.15.2' } else { '3.15.0b1' }
    $planContext = @{
        platform = if ($IsWindows) { 'windows' } elseif ($IsLinux) { 'linux' } else { 'macos' }
        npm = 'npm'
        embodiedPython = $pythonVersion
        windowsGnu = $false
        advisoryFormat = $false
        strictGitState = $false
        inventoryUntrackedFileLimit = 25
        inVerificationContainer = $false
    } | ConvertTo-Json -Compress
    $planJson = & $uv.Source run --no-project --offline --no-python-downloads --python $pythonVersion `
        python -B (Join-Path $repoRoot 'scripts/quality-plan.py') --stage all --json --context-json $planContext
    if ($LASTEXITCODE -ne 0) { throw 'Shared quality plan failed' }
    $registeredPlan = $planJson | ConvertFrom-Json -AsHashtable

    $qualityPlanFunction = $qualityAst.Find({ param($node)
        $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Get-QualityPlan'
    }, $true)
    $qualityPlanSource = if ($null -eq $qualityPlanFunction) { '' } else { $qualityPlanFunction.Extent.Text }
    if ($qualityPlanSource -match 'Get-Command\s+\$pythonName' -or
        $qualityPlanSource -notmatch '\$uv\.Source\s+run\s+--no-project\s+--offline\s+--no-python-downloads') {
        throw 'Quality planning must use the offline uv-managed Python entry'
    }

    # Prove that the exact uv invocation works with PATH containing no Python.
    $oldPath = $env:PATH
    $oldUvCache = $env:UV_CACHE_DIR
    try {
        $env:PATH = if ($IsWindows) { [Environment]::GetFolderPath([Environment+SpecialFolder]::System) } else { Join-Path $fixtureRoot 'empty-path' }
        if (-not $IsWindows) { New-Item -ItemType Directory -Path $env:PATH | Out-Null }
        if (Get-Command python,python3 -ErrorAction SilentlyContinue) { throw 'Python is unexpectedly visible on the isolated PATH' }
        $env:UV_CACHE_DIR = Join-Path $fixtureRoot 'uv-cache'
        $isolatedPlan = & $uv.Source run --no-project --offline --no-python-downloads --python $pythonVersion `
            python -B (Join-Path $repoRoot 'scripts/quality-plan.py') --stage quick --json --context-json $planContext
        if ($LASTEXITCODE -ne 0) { throw 'uv-managed plan failed with Python absent from PATH' }
        $isolatedPlanData = $isolatedPlan | ConvertFrom-Json -AsHashtable
        if (@($isolatedPlanData.selectedSteps | Where-Object Stage -eq 'quick').Count -ne 2) {
            throw 'The isolated uv plan did not preserve the quick-stage gates'
        }
    }
    finally {
        $env:PATH = $oldPath
        if ($null -eq $oldUvCache) { Remove-Item Env:UV_CACHE_DIR -ErrorAction SilentlyContinue }
        else { $env:UV_CACHE_DIR = $oldUvCache }
    }
    $ciChecks = @([regex]::Matches($workflow, '(?m)^\s+run: (./scripts/check-test-execution\.ps1 -Format Cargo .+)$'))
    $expectedChecks = @('graph-recovery-contract','state-backup-contract','runtime-services-recovery-contract','config-preimage-contract','file-preimage-contract','security-boundary-contract','sandbox-boundary-contract','audit-chain-contract')
    if ($ciChecks.Count -ne $expectedChecks.Count) { throw 'CI lost a recovery or security test entry' }
    for ($checkIndex = 0; $checkIndex -lt $expectedChecks.Count; $checkIndex++) {
        $entry = $expectedChecks[$checkIndex]
        $localEntries = @($registeredPlan.steps | Where-Object { $_.Name -ceq $entry })
        if ($localEntries.Count -ne 1 -or -not $localEntries[0].Required -or
            -not $localEntries[0].RequireTestExecution -or $localEntries[0].TestFramework -cne 'Cargo') {
            throw "Expected one required Cargo test gate '$entry'"
        }
        $localEntry = $localEntries[0]
        $ciAst = [Management.Automation.Language.Parser]::ParseInput($ciChecks[$checkIndex].Groups[1].Value, [ref]$qualityTokens, [ref]$qualityErrors)
        if ($qualityErrors.Count) { throw "CI command does not parse for '$entry'" }
        $ciCommand = $ciAst.Find({ param($node) $node -is [Management.Automation.Language.CommandAst] }, $true)
        $commandParameter = @($ciCommand.CommandElements | Where-Object { $_ -is [Management.Automation.Language.CommandParameterAst] -and $_.ParameterName -eq 'Command' })
        $commandIndex = [Array]::IndexOf([object[]]$ciCommand.CommandElements, $commandParameter[0])
        $ciArgs = @($ciCommand.CommandElements[$commandIndex + 1].SafeGetValue())
        $localArgs = @($localEntry.Command)
        $testSelector = [Array]::IndexOf($localArgs, '--test')
        $packageSelector = [Array]::IndexOf($localArgs, '-p')
        $expectedKind = if ($testSelector -ge 0) { 'tests/' + $localArgs[$testSelector + 1] + '.rs' } else { 'unittests src/lib.rs' }
        $expectedBin = if ($testSelector -ge 0) { $localArgs[$testSelector + 1] } else { $localArgs[$packageSelector + 1].Replace('-', '_') }
        foreach ($sectionParameter in @(@{Name='SectionKind';Value=$expectedKind},@{Name='SectionBin';Value=$expectedBin})) {
            $parameter = @($ciCommand.CommandElements | Where-Object { $_ -is [Management.Automation.Language.CommandParameterAst] -and $_.ParameterName -eq $sectionParameter.Name })
            if ($parameter.Count -ne 1) { throw "CI lost '$($sectionParameter.Name)' for '$entry'" }
            $parameterIndex = [Array]::IndexOf([object[]]$ciCommand.CommandElements, $parameter[0])
            if ($ciCommand.CommandElements[$parameterIndex + 1].SafeGetValue() -cne $sectionParameter.Value) {
                throw "CI selected the wrong Cargo section for '$entry'"
            }
        }
        if (($ciArgs | ConvertTo-Json -Compress) -cne ($localArgs | ConvertTo-Json -Compress)) {
            throw "CI and local Cargo command or section proof differs for '$entry'"
        }
        $filterIndex = if ($testSelector -ge 0) { $testSelector + 2 } else { [Array]::IndexOf($localArgs, '--lib') + 1 }
        $expectedFilter = if ($filterIndex -lt $localArgs.Count) { $localArgs[$filterIndex] } else { $null }
        $workspaceSpec = $registeredPlan.attributions[$entry]
        if ($null -eq $workspaceSpec -or $workspaceSpec.SourceGate -cne 'test-workspace' -or
            $workspaceSpec.SectionKind -cne $expectedKind -or $workspaceSpec.SectionBin -cne $expectedBin -or
            $workspaceSpec.Filter -cne $expectedFilter -or $workspaceSpec.RequiredTests.Count -ne 0) {
            throw "Workspace attribution drifted from the registered Cargo target for '$entry'"
        }
        $testName = if ($expectedFilter) { $expectedFilter + '::workspace_case' } else { 'workspace_case' }
        $workspaceLog = Join-Path $fixtureRoot 'workspace-attribution.log'
        [IO.File]::WriteAllLines($workspaceLog, @(
            "    Running $expectedKind (target/debug/deps/$expectedBin-0123)", 'running 1 test',
            "test $testName ... ok", 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
        ))
        $workspaceSource = [pscustomobject]@{
            Name='test-workspace'; Status='Pass'; ExitCode=0; LogPath=$workspaceLog;
            LogSha256=(Get-FileHash -LiteralPath $workspaceLog).Hash; LogBytes=(Get-Item -LiteralPath $workspaceLog).Length;
            LogTruncated=$false; DurationMs=1; StartedUtc='fixture'; CompletedUtc='fixture'
        }
        $workspaceRows = [System.Collections.Generic.List[object]]::new()
        $workspaceRows.Add($workspaceSource)
        $workspaceResult = New-AttributionGateResult -Step $localEntry -Spec $workspaceSpec -Results $workspaceRows -RunId fixture
        if ($null -eq $workspaceResult -or $workspaceResult.Status -ne 'Pass' -or $workspaceResult.LogSha256 -cne $workspaceSource.LogSha256) {
            throw "Workspace attribution cannot reuse the exact Cargo target for '$entry'"
        }
    }
    $embodied = @($contracts | Where-Object Name -eq 'embodied-concurrency-contract')
    $requiredDiscardCases = @('stale_selection_version_is_refused_before_provider_and_executor','model_discard_gates_block_dispatch_at_executor_entry','cancel_during_model_inference_leaves_expired_decision_unexecuted','perception_and_motion_parallel_without_overriding_control','successor_takeover_leaves_no_second_controller','full_chain_observation_selects_motion_then_stop_confirms','bounded_recovery_checks_preconditions_and_caps_attempts','takeover_after_failed_skill_keeps_old_task_isolated','untrusted_stop_cannot_preempt_motion_or_revive_the_cancelled_action')
    if ($embodied.Count -ne 1 -or @($requiredDiscardCases | Where-Object { $embodied[0].RequiredTests -notcontains $_ }).Count) {
        throw 'Embodied observation, cancellation, takeover and recovery regressions must remain required'
    }
    $physical = @($contracts | Where-Object Name -eq 'physical-permit-contract')
    $workflow = @($contracts | Where-Object Name -eq 'concurrent-workflow-contract')
    $requiredWorkflowCases = @('serial_workflow_mid_step_failure_stops_later_steps','cancel_one_branch_other_branches_settle_per_contract','contended_executor_permit_never_double_occupied')
    if ($workflow.Count -ne 1 -or @($requiredWorkflowCases | Where-Object { $workflow[0].RequiredTests -notcontains $_ }).Count) {
        throw 'Serial failure, branch cancellation and executor contention must remain required'
    }
    $requiredPhysicalCases = @('execution::tests::physical_observe_and_stop_preserve_the_unresolved_move','execution::tests::physical_pending_stop_blocks_writes_until_exact_reconciliation','execution::tests::physical_stop_after_write_admission_blocks_write_start')
    if ($physical.Count -ne 1 -or @($requiredPhysicalCases | Where-Object { $physical[0].RequiredTests -notcontains $_ }).Count -or
        $physical[0].Command -notcontains '--lib') {
        throw 'Builtin physical read, write and stop admission must remain a required library regression'
    }
    $health = @($contracts | Where-Object Name -eq 'microduck-health-contract')
    $requiredHealthCases = @('microduck_health_runs_through_facade_and_reports_daemon_verdict','microduck_health_socket_changes_snapshot_and_default_is_disabled','explicit_health_ignores_model_context_budget_and_uses_zero_provider_calls','explicit_unhealthy_health_preserves_facts_and_fails_goal_without_provider_calls','explicit_motion_skill_uses_no_model_and_keeps_physical_target_unknown','explicit_motion_then_stop_preserves_feedback_and_uses_zero_provider_calls')
    if ($health.Count -ne 1 -or (($health[0].RequiredTests | Sort-Object) -join ',') -cne (($requiredHealthCases | Sort-Object) -join ',')) {
        throw 'Health facts, explicit goal verdicts, motion and stop must retain all six facade regressions'
    }
    $durableMedia = @($media | Where-Object Name -eq 'durable-media-contract')
    $mediaSource = @($media | Where-Object Name -eq 'media-source-api-contract')
    if ($mediaSource.Count -ne 1 -or $mediaSource[0].RequiredTests -notcontains 'types::tests::image_reference_estimate_matches_the_encoded_payload') {
        throw 'Stored image references must retain the encoded-payload budget regression'
    }
    $requiredMediaCases = @('media::tests::user_image_is_saved_once_and_checkpoint_and_history_reuse_owned_references','media::tests::collection_reclaims_unreferenced_publication_files_and_keeps_recovery_evidence','agent::tests::durable_user_media_is_not_reserved_twice')
    $mediaLifecycleCases = @(
        'session::retention::tests::managed_retention_releases_media_payload_references_before_graph_purge',
        'media::tests::independent_review_media_quota_rejects_then_recovers_after_gc',
        'media::tests::independent_review_orphan_cursor_rechecks_new_protection_and_missing_files',
        'media::tests::independent_review_orphan_cursor_survives_recreated_directory',
        'media::tests::independent_review_raw_media_page_advances_through_sparse_and_invalid_prefix',
        'facade::configured_model_tests::independent_review_periodic_media_collection_crosses_pressure_band_without_manual_gc',
        'session::retention::tests::independent_review_retention_preserves_unacknowledged_media_request',
        'session::retention::tests::independent_review_retention_compaction_rolls_back_before_graph_purge'
    )
    $requiredMediaCases += $mediaLifecycleCases
    if ($durableMedia.Count -ne 1 -or @($requiredMediaCases | Where-Object { $durableMedia[0].RequiredTests -notcontains $_ }).Count) {
        throw 'Durable user images must remain a required executable regression'
    }
    $requiredContextCases = @(
        'context::closure_contract_tests::provider_budget_refuses_to_remove_the_latest_user_before_tool_output',
        'context::closure_contract_tests::token_eviction_keeps_the_latest_user_and_reports_insufficient_budget',
        'context::closure_contract_tests::message_eviction_removes_optional_history_before_the_latest_user',
        'context::closure_contract_tests::compression_cannot_replace_the_latest_user_with_a_summary',
        'context::closure_contract_tests::compression_without_token_savings_keeps_original_messages_and_arcs',
        'context::closure_contract_tests::compression_cannot_insert_a_summary_inside_the_latest_tool_group',
        'context::closure_contract_tests::history_import_keeps_the_latest_user_before_an_oversized_atomic_group',
        'facade::configured_model_tests::manual_compression_reports_original_context_without_provider_calls',
        'facade::configured_model_tests::manual_compression_refuses_oversized_protected_context_without_saving',
        'facade::configured_model_tests::manual_compression_preserves_the_history_of_an_active_request',
        'agent::tests::test_maybe_compress_accepts_token_savings_without_fewer_messages',
        'agent::tests::test_maybe_compress_keeps_a_short_conversation_without_actual_savings',
        'session::tests::conditional_session_projection_preserves_new_messages_and_metadata',
        'session::tests::independent_session_writers_cannot_both_replace_the_same_snapshot',
        'session::tests::conditional_session_projection_protects_pending_requests_and_ack',
        'session::tests::conditional_session_projection_retains_unfinished_dependency_evidence',
        'session::tests::conditional_session_projection_uses_managed_wal_and_reports_receipt_failure',
        'session::tests::conditional_session_projection_accepts_legacy_json_without_optional_fields'
    )
    $requestBudgetCases = @(
        'agent::tests::request_projection_compresses_against_net_input_allowance',
        'agent::tests::request_projection_preview_compression_and_send_share_one_assembly',
        'context::closure_contract_tests::request_soft_budget_preserves_protected_boundary_and_rounding',
        'facade::configured_model_tests::manual_compression_no_savings_keeps_session_timestamp_and_budget'
    )
    $requiredContextCases += $requestBudgetCases
    if (@($requiredContextCases | Where-Object { $durableMedia[0].RequiredTests -notcontains $_ }).Count) {
        throw 'Context protection, real token savings and concurrent persistence must remain required'
    }
    $compression = @($media | Where-Object Name -eq 'context-compression-unit-contract')
    $requiredCompressionCases = @(
        'compression::closure_contract_tests::compression_statistics_count_metadata_even_without_assistant_text',
        'compression::closure_contract_tests::compression_statistics_include_persistent_user_image_parts',
        'compression::closure_contract_tests::metadata_budget_pressure_triggers_pruning_of_an_old_tool_group',
        'compression::closure_contract_tests::compaction_keeps_the_latest_user_before_a_long_atomic_tool_group',
        'compression::closure_contract_tests::compaction_without_actual_token_savings_keeps_the_original_conversation'
    )
    if ($compression.Count -ne 1 -or $compression[0].Package -ne 'claw-memory' -or
        (($compression[0].RequiredTests | Sort-Object) -join ',') -cne (($requiredCompressionCases | Sort-Object) -join ',')) {
        throw 'The shared memory compressor needs its own exact nonzero execution proof'
    }
    $requiredProjectionCases = @(
        'types::context_projection_tests::retrieved_memory_cannot_receive_current_user_attachments',
        'types::context_projection_tests::provider_projection_refuses_attachments_without_an_original_user'
    )
    if (@($requiredProjectionCases | Where-Object { $mediaSource[0].RequiredTests -notcontains $_ }).Count) {
        throw 'Attachments must retain the original user identity and fail when it is absent'
    }
    $mcp = @($media | Where-Object Name -eq 'mcp-media-adapter-contract')
    if ($mcp.Count -ne 1 -or $mcp[0].Command -notcontains 'network' -or $mcp[0].RequiredTests.Count -lt 2 -or
        @(Get-RuntimeContractBatches -Contracts $media).Count -ne 5 -or
        @(@('durable-media-contract','provider-tool-media-contract') | Where-Object { $media.Name -notcontains $_ }).Count) {
        throw 'MCP media proof must enable its network module and verify its actual adapter cases'
    }
    foreach ($batch in @(Get-RuntimeContractBatches -Contracts $media)) {
        $separator = [Array]::IndexOf($batch.Command, '--')
        if ($separator -lt 0 -or $batch.Command[$separator + 1] -ne '--exact' -or
            (($batch.Command[($separator + 2)..($batch.Command.Count - 1)] | Sort-Object) -join ',') -cne
            (($batch.Sections.RequiredTests | Sort-Object -Unique) -join ',')) {
            throw 'Focused library commands must execute every declared regression exactly'
        }
    }
    $failureUnit = @($contracts | Where-Object Name -eq 'failure-race-unit-contract')
    $checkpointUnit = @($contracts | Where-Object Name -eq 'measured-checkpoint-unit-contract')
    if ($failureUnit.Count -ne 1 -or $checkpointUnit.Count -ne 1) { throw 'Private-hook regressions lost their default gate' }
    $requiredCheckpointCases = @('services::checkpoint_space_tests::measured_checkpoint_backfills_committed_frames_while_a_writer_is_active','services::checkpoint_space_tests::measured_checkpoint_counts_existing_reservations_before_the_wal_soft_limit','services::checkpoint_space_tests::measured_checkpoint_finishes_after_a_contended_writer_releases','services::checkpoint_space_tests::concurrent_memory_reads_release_snapshots_before_checkpoint')
    if (@($requiredCheckpointCases | Where-Object { $checkpointUnit[0].RequiredTests -notcontains $_ }).Count) {
        throw 'Checkpoint writer and reservation pressure regressions must remain required'
    }
    $requiredTerminalCases = @('facade::configured_model_tests::terminal_projection_keeps_original_admission_when_diagnostics_are_busy','facade::configured_model_tests::failed_compensation_keeps_quiescing_until_storage_recovers','facade::configured_model_tests::task_version_advances_only_for_a_created_request','agent::tests::model_budget_preflight_shares_real_request_costs_and_rejects_empty_capacity','controller::tests::model_budget_snapshot_keeps_effective_values_and_original_lease','facade::configured_model_tests::admission_projection_keeps_the_three_real_gates_separate','agent::tests::truncated_chat_has_no_completed_checkpoint','agent::tests::truncated_stream_has_no_completed_checkpoint','agent::tests::truncated_tool_response_cannot_dispatch','facade::configured_model_tests::truncated_response_failure_survives_restart_without_replay','agent::tests::provider_empty_results_fail_without_completion_or_replay','storage_budget::tests::reservation_record_capacity_preserves_live_owners_and_recovers_after_release','storage_budget::tests::terminal_tail_waits_for_last_ordinary_writer_and_preserves_ack','storage_budget::tests::fused_wal_independent_handoff_is_durable_and_single_use','storage_budget::tests::fused_wal_initial_and_request_writes_keep_owner_and_future_tail','storage_budget::tests::fused_wal_replenishment_does_not_recreate_retired_requests','storage_budget::tests::fused_wal_rejects_invalid_demands_owner_and_capacity_before_publication','storage_budget::tests::fused_wal_publication_survives_waiter_cancellation','storage_budget::tests::fused_wal_grant_rejects_wrong_database_and_owner_without_releasing_evidence','storage_budget::tests::fused_wal_settles_real_sqlite_transaction_and_keeps_unknown_io_reserved','storage_budget::tests::fused_wal_process_kill_keeps_issued_recovery_boundary','agent::tests::reflection_cannot_erase_a_durable_text_response','agent::tests::provider_tool_calls_allow_empty_text','agent::reflection::tests::test_empty_critique_returns_provider_error','facade::configured_model_tests::shutdown_does_not_hide_recovery_after_its_snapshot','facade::configured_model_tests::shutdown_waits_for_claimed_terminal_event_to_be_persisted','agent::tools::interruption_tests::legacy_graph_input_requires_original_context_recovery','agent::tests::missing_graph_control_context_preserves_identity_and_blocks_dispatch','graph::tests::missing_confirmation_cannot_be_replaced_by_an_approval_boolean','session::tests::managed_control_rejects_a_non_cancelled_budget','graph::tests::owned_graph_control_requires_the_complete_original_owner','graph::tests::graph_resume_rejects_changed_original_resource_limits','graph::tests::frozen_child_control_rejects_payload_identity_mismatch','agent::process::managed_budget_tests::managed_request_budget_persists_usage_without_resetting_original_context','agent::process::managed_budget_tests::managed_budget_write_rejects_wrong_trace_and_cannot_clear_restrictions','agent::process::managed_budget_tests::managed_dependency_cancel_during_budget_write_retains_original_work','agent::process::managed_budget_tests::managed_dependency_cancel_retains_provider_work_and_blocks_replay','facade::configured_model_tests::failure_terminal_removal_revokes_executor_commit_authority','facade::configured_model_tests::idle_event_stream_failure_revokes_before_original_work_settles','facade::configured_model_tests::shutdown_preserves_control_until_original_budget_work_settles','services::tests::startup_marks_only_the_matching_interrupted_request')
    if (@($requiredTerminalCases | Where-Object { $failureUnit[0].RequiredTests -notcontains $_ }).Count) {
        throw 'Terminal admission, failed compensation and created-request versions must remain required nonzero regressions'
    }
    $completionProvider = @($contracts | Where-Object Name -eq 'provider-completion-contract')
    $completionRuntimeCases = @('agent::tests::truncated_chat_has_no_completed_checkpoint','agent::tests::truncated_stream_has_no_completed_checkpoint','agent::tests::truncated_tool_response_cannot_dispatch','facade::configured_model_tests::truncated_response_failure_survives_restart_without_replay')
    $completionProviderCases = @('ollama::tests::truncated_chat_preserves_done_reason','ollama::tests::truncated_stream_preserves_done_reason','ollama::tests::sampling_fields_are_forwarded_under_native_options','ollama::tests::nonterminal_chat_does_not_return_success')
    $completionProviderCases += @(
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
    if ($completionProvider.Count -ne 1 -or $completionProvider[0].Group -ne 'execution' -or
        $completionProvider[0].Stage -ne 'recovery' -or $completionProvider[0].Command -notcontains '--lib' -or
        (($completionProvider[0].RequiredTests | Sort-Object) -join ',') -cne (($completionProviderCases | Sort-Object) -join ',') -or
        @($completionRuntimeCases | Where-Object { $failureUnit[0].RequiredTests -notcontains $_ }).Count) {
        throw 'Provider completion must require actual adapter and durable runtime cases'
    }
    foreach ($definition in (@($failureUnit[0], $completionProvider[0], $providerErrorApi[0], $durableMedia[0], $storage[0], $directTool[0], $scope[0], $recovery[0]) + $modelSocket)) {
        $expected = @($definition.RequiredTests)
        $added = switch ($definition.Name) {
            'provider-completion-contract' { $completionProviderCases }
            'provider-error-api-contract' { $providerErrorApiCases }
            'durable-media-contract' { $requestBudgetCases + $mediaLifecycleCases }
            'storage-accumulation-contract' { $addedStorageCases }
            'model-socket-admission-contract' { $requiredModelSocket }
            'direct-tool-request-contract' { $governanceToolCases + $toolMediaCases }
            'skill-scope-contract' { $addedScopeCases }
            'microduck-action-recovery-contract' { $addedRecoveryCases }
            default { $completionRuntimeCases + $profileUnitCases + $contextCases }
        }
        $completionLog = Join-Path $fixtureRoot ($definition.Name + '-required.log')
        foreach ($missingCase in @($null) + $added) {
            $present = @($expected | Where-Object { $_ -cne $missingCase })
            $lines = @("    Running $($definition.SectionKind) (target/debug/deps/$($definition.SectionBin)-fixture)", "running $($present.Count) tests")
            $lines += @($present | ForEach-Object { "test $_ ... ok" })
            $lines += "test result: ok. $($present.Count) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
            [IO.File]::WriteAllLines($completionLog, $lines)
            $evidence = Get-TestSectionEvidence -LogPath $completionLog -SectionKind $definition.SectionKind -SectionBin $definition.SectionBin -RequiredTests $expected
            if ($null -eq $missingCase) {
                if ($evidence.MissingTests.Count) { throw 'Complete required-case evidence was rejected' }
            } elseif ($evidence.MissingTests.Count -ne 1 -or $evidence.MissingTests[0] -cne $missingCase) {
                throw "Missing required case was accepted: $missingCase"
            }
        }
    }
    $apiBatch = @(Get-RuntimeContractBatches -Contracts @($settlement[0], $providerErrorApi[0]))
    if ($apiBatch.Count -ne 1 -or $apiBatch[0].Sections.Count -ne 2 -or
        @($apiBatch[0].Command | Where-Object { $_ -eq '--lib' }).Count -ne 1 -or
        (($apiBatch[0].Command[([Array]::IndexOf($apiBatch[0].Command,'--') + 2)..($apiBatch[0].Command.Count - 1)] | Sort-Object) -join ',') -cne
        ((@($settlement[0].RequiredTests) + @($providerErrorApi[0].RequiredTests) | Sort-Object -Unique) -join ',')) {
        throw 'Compatible API settlement and error contracts must share one exact library execution'
    }
    $providerMedia = @($contracts | Where-Object Name -eq 'provider-tool-media-contract')
    $providerBatch = @(Get-RuntimeContractBatches -Contracts @($providerMedia[0], $completionProvider[0]))
    if ($providerBatch.Count -ne 1 -or $providerBatch[0].Sections.Count -ne 2 -or
        @($providerBatch[0].Command | Where-Object { $_ -eq '--lib' }).Count -ne 1 -or
        (($providerBatch[0].Command[([Array]::IndexOf($providerBatch[0].Command,'--') + 2)..($providerBatch[0].Command.Count - 1)] | Sort-Object) -join ',') -cne
        ((@($providerMedia[0].RequiredTests) + @($completionProvider[0].RequiredTests) | Sort-Object -Unique) -join ',')) {
        throw 'Compatible provider completion and media cases must share one execution'
    }
    $missingCaseCount = $completionRuntimeCases.Count + $completionProviderCases.Count + $providerErrorApiCases.Count + $requestBudgetCases.Count + $mediaLifecycleCases.Count + $addedStorageCases.Count + $modelSocket.Count * $requiredModelSocket.Count + $governanceToolCases.Count + $toolMediaCases.Count + $profileUnitCases.Count + $contextCases.Count + $addedScopeCases.Count + $addedRecoveryCases.Count
    Write-Output "Completion and storage parser self-checks passed; $missingCaseCount missing-case negatives; product tests=0."

    $walWriteCases = @(
        'storage_budget::tests::accounting_lock_waits_for_a_short_writer',
        'storage_budget::tests::accounting_lock_reports_busy_after_its_deadline',
        'storage_budget::tests::local_accounting_waiter_survives_a_long_running_writer',
        'storage_budget::tests::unchanged_checkpoint_accounting_does_not_republish_ledger',
        'storage_budget::tests::checkpoint_accounting_persists_main_growth_and_wal_reduction',
        'storage_budget::tests::unchanged_checkpoint_accounting_still_rejects_capacity_overflow',
        'storage_budget::tests::fused_wal_independent_handoff_is_durable_and_single_use',
        'storage_budget::tests::fused_wal_initial_and_request_writes_keep_owner_and_future_tail',
        'storage_budget::tests::fused_wal_replenishment_does_not_recreate_retired_requests',
        'storage_budget::tests::fused_wal_rejects_invalid_demands_owner_and_capacity_before_publication',
        'storage_budget::tests::fused_wal_publication_survives_waiter_cancellation',
        'storage_budget::tests::fused_wal_grant_rejects_wrong_database_and_owner_without_releasing_evidence',
        'storage_budget::tests::fused_wal_settles_real_sqlite_transaction_and_keeps_unknown_io_reserved',
        'storage_budget::tests::fused_wal_process_kill_keeps_issued_recovery_boundary',
        'graph::tests::graph_write_diagnostics_preserve_owner_generation_and_work_lifetime',
        'graph::tests::graph_write_diagnostics_bound_the_page_and_report_missing_state',
        'facade::configured_model_tests::immediate_graph_diagnostics_report_live_control_availability',
        'checkpoint::tests::managed_graph_runner_uses_original_trace_for_actions_and_cancel',
        'checkpoint::tests::managed_prepared_action_and_budget_share_one_actual_wal_receipt',
        'checkpoint::tests::managed_prepared_commit_failure_keeps_original_graph_and_allocation',
        'checkpoint::tests::managed_prepared_receipt_contention_never_repeats_the_transaction',
        'checkpoint::tests::managed_graph_reservation_deadline_does_not_dispatch_and_keeps_original_budget',
        'checkpoint::tests::managed_graph_real_ledger_lock_preserves_budget_and_cancellation',
        'storage_budget::tests::ledger_publication_process_kill_preserves_canonical_owner_and_unknown_receipt',
        'storage_budget::tests::ledger_io_failure_preserves_original_receipt_and_explicit_retry',
        'storage_budget::tests::ledger_io_failure_never_delivers_an_unpublished_wal_grant',
        'storage_budget::tests::ledger_settlement_retry_preserves_frozen_outcome_and_current_canonical',
        'storage_budget::tests::ledger_settlement_retry_rejects_missing_or_conflicting_canonical',
        'storage_budget::tests::ledger_settlement_retry_survives_cancelled_waiter',
        'storage_budget::tests::recovered_tail_settlement_retains_owner_and_explicit_retry',
        'storage_budget::tests::recovered_tail_settlement_retry_survives_cancelled_waiter',
        'checkpoint::tests::managed_graph_receipt_waiter_cancel_retains_committed_graph_and_work',
        'checkpoint::tests::managed_checkpoint_request_uses_original_trace_and_keeps_work_until_cancelled'
    )
    $walExpected = @($failureUnit[0].RequiredTests)
    $walLog = Join-Path $fixtureRoot 'wal-required-cases.log'
    foreach ($missingCase in @($null) + $walWriteCases) {
        $present = @($walExpected | Where-Object { $_ -cne $missingCase })
        $lines = @('    Running unittests src/lib.rs (target/debug/deps/claw_runtime-fixture)', "running $($present.Count) tests")
        $lines += @($present | ForEach-Object { "test $_ ... ok" })
        $lines += "test result: ok. $($present.Count) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
        [IO.File]::WriteAllLines($walLog, $lines)
        $evidence = Get-TestSectionEvidence -LogPath $walLog -SectionKind 'unittests src/lib.rs' -SectionBin 'claw_runtime' -RequiredTests $walExpected
        if ($null -eq $missingCase) {
            if ($evidence.MissingTests.Count -ne 0) { throw 'Complete WAL regression evidence was rejected' }
        } elseif ($evidence.MissingTests.Count -ne 1 -or $evidence.MissingTests[0] -cne $missingCase) {
            throw "Missing WAL regression was accepted: $missingCase"
        }
    }
    Write-Output "WAL and graph writer parser self-checks passed: one complete case and $($walWriteCases.Count) missing-case negatives; product tests=0."
    $splitLog = Join-Path $fixtureRoot 'split-parent-result.log'
    $splitHeader = @('    Running tests/parent.rs (target/debug/deps/parent-fixture)', 'running 1 test')
    $splitSummary = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
    $splitCases = @(
        @{ Name='diagnostic-output'; Lines=@('test parent_case ... diagnostic=value', 'diagnostic=next', 'ok'); Summary=$splitSummary; Accept=$true },
        @{ Name='empty-prefix'; Lines=@('test parent_case ...', 'diagnostic=value', 'ok'); Summary=$splitSummary; Accept=$true },
        @{ Name='missing-status'; Lines=@('test parent_case ... diagnostic=value'); Summary=$splitSummary; Accept=$false },
        @{ Name='failed-status'; Lines=@('test parent_case ... diagnostic=value', 'FAILED'); Summary='test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out'; Accept=$false },
        @{ Name='ignored-status'; Lines=@('test parent_case ... ignored, unavailable', 'ok'); Summary=$splitSummary; Accept=$false },
        @{ Name='wrong-parent'; Lines=@('test other_case ... diagnostic=value', 'ok'); Summary=$splitSummary; Accept=$false },
        @{ Name='standalone-status'; Lines=@('diagnostic=value', 'ok'); Summary=$splitSummary; Accept=$false },
        @{ Name='child-output'; Lines=@('test parent_case ... diagnostic=value', 'running 1 test', 'test child_case ... ok', $splitSummary, 'ok'); Summary=$splitSummary; Accept=$false },
        @{ Name='overlapping-parents'; Lines=@('test parent_case ... diagnostic=value', 'test other_case ... diagnostic=other', 'ok', 'ok'); Summary=$splitSummary; Accept=$false },
        @{ Name='incomplete-summary'; Lines=@('test parent_case ... diagnostic=value', 'ok'); Summary=$null; Accept=$false }
    )
    foreach ($case in $splitCases) {
        $lines = $splitHeader + $case.Lines
        if ($case.Summary) { $lines += $case.Summary }
        [IO.File]::WriteAllLines($splitLog, $lines)
        $evidence = Get-TestSectionEvidence -LogPath $splitLog -SectionKind 'tests/parent.rs' -SectionBin 'parent' -RequiredTests @('parent_case') -Filter 'parent_case'
        $accepted = $null -ne $evidence -and $evidence.ExecutedTests -eq 1 -and $evidence.MissingTests.Count -eq 0 -and $evidence.FilterMatches -eq 1
        if ($accepted -ne $case.Accept) { throw "Split parent result attribution disagrees: $($case.Name)" }
    }
    Write-Output "Split parent result parser self-checks passed: $($splitCases.Count) cases; product tests=0."
    $mixed = @(Get-RuntimeContractBatches -Contracts @($failureUnit[0],$checkpointUnit[0],$skills[0]))
    if ($mixed.Count -ne 1 -or @($mixed[0].Command | Where-Object { $_ -eq '--lib' }).Count -ne 1 -or
        @($mixed[0].Command | Where-Object { $_ -eq '--test' }).Count -ne 1 -or $mixed[0].Sections.Count -ne 3 -or $mixed[0].Command -contains '--exact') {
        throw 'Library sections must run once while preserving every required regression'
    }
    $changed = $skills[0].PSObject.Copy()
    $changed.Command = @('cargo','test','--locked','-p','claw-runtime','--no-default-features','--test',$changed.SectionBin)
    if (@(Get-RuntimeContractBatches -Contracts @($skills[1],$changed)).Count -ne 2) {
        throw 'Different feature sets must not share execution evidence'
    }
    $artifactLog = Join-Path $fixtureRoot 'cargo-artifact.log'
    foreach ($artifactCase in @(
        @{ Artifact='claw_gui-0123.exe'; Expected=$true },
        @{ Artifact='claw-gui-0123'; Expected=$true },
        @{ Artifact='unrelated-claw_gui-0123.exe'; Expected=$false },
        @{ Artifact='claw_gui_extra-0123.exe'; Expected=$false }
    )) {
        @("    Running unittests src\main.rs (D:/target/debug/deps/$($artifactCase.Artifact))", 'running 1 test',
          'test native_case ... ok', 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out') |
            Set-Content -LiteralPath $artifactLog
        $artifact = Get-TestSectionEvidence -LogPath $artifactLog -SectionKind 'unittests src/main.rs' -SectionBin 'claw-gui' -RequiredTests native_case
        if (($null -ne $artifact) -ne $artifactCase.Expected -or ($artifactCase.Expected -and ($artifact.ExecutedTests -ne 1 -or $artifact.MissingTests.Count))) {
            throw 'Cargo artifact attribution must match the exact normalized target name'
        }
    }
    $progressChild = Join-Path $fixtureRoot 'live-progress.ps1'
    [IO.File]::WriteAllText($progressChild, @'
param([string]$ObservedLog, [string]$Format)
$ErrorActionPreference = 'Stop'
$lines = switch ($Format) {
    Cargo { @('    Running tests/progress.rs (target/debug/deps/progress-123)', 'running 1 test', 'test progress_case ... ok', 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out') }
    Unittest { @('Ran 1 test in 0.001s', 'OK') }
    Vitest { @('Test Files  1 passed (1)', 'Tests  1 passed (1)') }
}
$progressLines = if ($Format -eq 'Cargo') { $lines[0..($lines.Count - 2)] } else { $lines }
$progressLines | Write-Output
$timer = [Diagnostics.Stopwatch]::StartNew()
while ($timer.ElapsedMilliseconds -lt 5000) {
    try {
        $reader = [IO.StreamReader]::new([IO.FileStream]::new($ObservedLog, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite))
        try {
            if ($reader.ReadToEnd().Contains($progressLines[-1])) {
                if ($Format -eq 'Cargo') { Write-Output $lines[-1] }
                exit 0
            }
        } finally { $reader.Dispose() }
    } catch [IO.IOException] { }
    Start-Sleep -Milliseconds 10
}
throw 'Emitted progress was not readable while its process was still running.'
'@)
    foreach ($format in @('Cargo','Unittest','Vitest')) {
        $progressLog = Join-Path $fixtureRoot "live-progress-$format.log"
        $parameters = @{ Command=@('pwsh','-NoProfile','-File',$progressChild,'-ObservedLog',$progressLog,'-Format',$format); Format=$format; LogPath=$progressLog }
        if ($format -eq 'Cargo') {
            $parameters.SectionKind = 'tests/progress.rs'
            $parameters.SectionBin = 'progress'
            $parameters.RequiredTests = @('progress_case')
        }
        $progress = Invoke-ContractTest @parameters
        if (-not $progress.Passed -or $progress.ExitCode -ne 0 -or $progress.ExecutedTests -ne 1) {
            throw "Live $format section visibility must not wait for process exit."
        }
        if ($progress.DurationMs -isnot [long] -or $progress.DurationMs -lt 0 -or
            ([DateTimeOffset]$progress.CompletedUtc) -lt ([DateTimeOffset]$progress.StartedUtc)) {
            throw "Live $format command must retain monotonic duration and ordered UTC timestamps."
        }
    }
    Write-Output 'Live section visibility self-checks passed: Cargo, unittest and Vitest; product tests=0.'
    $cases = @(
        @{ Name='selected-pass'; Count=1; Result=1; Exit=0; Expected=0; Test='required_case' },
        @{ Name='selected-nested-child'; Count=3; Result=3; Exit=0; Expected=0; Test='required_case'; Child=$true },
        @{ Name='selected-same-count-child'; Count=1; Result=1; Exit=0; Expected=0; Test='required_case'; Child=$true },
        @{ Name='selected-killed-child-parent-complete'; Count=3; Result=3; Exit=0; Expected=0; Test='required_case'; KilledChild=$true },
        @{ Name='selected-truncated-parent-child'; Count=1; Result=1; Exit=0; Expected=1; Test='required_case'; Child=$true; MissingParentSummary=$true },
        @{ Name='selected-zero-parent-child'; Count=0; Result=0; Exit=0; Expected=1; Test=$null; Child=$true },
        @{ Name='selected-zero'; Count=0; Result=0; Exit=0; Expected=1; Test=$null },
        @{ Name='selected-skipped'; Count=1; Result=0; Exit=0; Expected=1; Test=$null },
        @{ Name='selected-missing-case'; Count=1; Result=1; Exit=0; Expected=1; Test='different_case' },
        @{ Name='selected-child-failed'; Count=1; Result=1; Exit=1; Expected=1; Test='required_case' },
        @{ Name='selected-missing'; Count=1; Result=1; Exit=0; Expected=1; Test='required_case'; Missing=$true },
        @{ Name='selected-doctest-only'; Count=0; Result=0; Exit=0; Expected=1; Test=$null; Doctest=$true }
    )
    foreach ($case in $cases) {
        $child = Join-Path $fixtureRoot ($case.Name + '.ps1')
        $lines = @(
            '    Running tests/wanted.rs (target/debug/deps/wanted-123)',
            "running $($case.Count) tests"
        )
        if ($case.Test) { $lines += "test $($case.Test) ... ok" }
        if ($case.Child) {
            $lines += @('running 1 test','test required_case ... ok',
                'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out')
        }
        if ($case.KilledChild) { $lines += 'running 1 test' }
        if (-not $case.MissingParentSummary) {
            $lines += "test result: ok. $($case.Result) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
        }
        $lines += @(
            '    Running tests/unrelated.rs (target/debug/deps/unrelated-123)',
            'running 1 test',
            'test unrelated_case ... ok',
            'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
        )
        if ($case.Missing) { $lines[0] = '    Running tests/missing.rs (target/debug/deps/missing-123)' }
        if ($case.Doctest) { $lines[3] = '   Doc-tests other' }
        $commands = @($lines | ForEach-Object { "Write-Output '$_'" }) + "exit $($case.Exit)"
        [IO.File]::WriteAllLines($child, $commands)
        # Keep command arrays in PowerShell; native argv cannot represent them.
        $invoke = Join-Path $fixtureRoot ($case.Name + '-invoke.ps1')
        $quotedChild = $child.Replace("'", "''")
        $quotedWrapper = $wrapper.Replace("'", "''")
        $quotedLogDir = $fixtureRoot.Replace("'", "''")
        [IO.File]::WriteAllLines($invoke, @(
            '$ErrorActionPreference = "Stop"',
            "& '$quotedWrapper' -LogDir '$quotedLogDir' -Format Cargo -SectionKind tests/wanted.rs -SectionBin wanted -RequiredTests required_case -Command @('pwsh','-NoProfile','-File','$quotedChild')",
            'exit $LASTEXITCODE'
        ))
        $output = @(& pwsh -NoProfile -File $invoke 2>&1)
        if ($LASTEXITCODE -ne $case.Expected) {
            throw "$($case.Name) returned $LASTEXITCODE, expected $($case.Expected): $($output -join ' ')"
        }
        $combined = Invoke-ContractTest -Command @('pwsh','-NoProfile','-File',$child) -Format Cargo -Sections @(
            [pscustomobject]@{ SectionKind='tests/wanted.rs'; SectionBin='wanted'; RequiredTests=@('required_case') },
            [pscustomobject]@{ SectionKind='tests/unrelated.rs'; SectionBin='unrelated'; RequiredTests=@('unrelated_case') }
        ) -LogPath (Join-Path $fixtureRoot ($case.Name + '.log'))
        if ($combined.Passed -ne ($case.Expected -eq 0)) { throw "Combined targets masked $($case.Name)" }
        if ($combined.DurationMs -isnot [long] -or $combined.DurationMs -lt 0 -or
            ([DateTimeOffset]$combined.CompletedUtc) -lt ([DateTimeOffset]$combined.StartedUtc) -or
            $combined.ExitCode -ne $case.Exit -or $combined.LogTruncated -or
            (Get-FileHash -LiteralPath $combined.LogPath).Hash.ToLowerInvariant() -cne $combined.LogSha256) {
            throw "Command timing must preserve exit and log evidence for $($case.Name)."
        }
        $timedRoundtrip = $combined | ConvertTo-Json -Depth 8 | ConvertFrom-Json
        if ($timedRoundtrip.DurationMs -ne $combined.DurationMs -or
            $timedRoundtrip.StartedUtc -cne $combined.StartedUtc -or
            $timedRoundtrip.CompletedUtc -cne $combined.CompletedUtc) {
            throw "Command timing fields were lost during serialization for $($case.Name)."
        }
        if ($case.Expected -eq 0 -and ($combined.Sections[0].RunningTests -ne $case.Count -or
            $combined.Sections[0].ExecutedTests -ne $case.Result -or
            $combined.RunningTests -ne $case.Count + 1 -or $combined.ExecutedTests -ne $case.Result + 1)) {
            throw "Child process summaries inflated $($case.Name)"
        }
        $step = [pscustomobject]@{Name='required-contract';Stage='recovery';Category='Recovery';Required=$true;Command=@('unused')}
        $spec = @{SourceGate='combined';SectionKind='tests/wanted.rs';SectionBin='wanted';Filter=$null;RequiredTests=@('required_case')}
        $source = [pscustomobject]@{
            Name='combined';Status='Pass';ExitCode=$case.Exit;LogPath=$combined.LogPath;LogSha256=$combined.LogSha256;
            LogBytes=(Get-Item -LiteralPath $combined.LogPath).Length;LogTruncated=$false;DurationMs=0;StartedUtc='fixture';CompletedUtc='fixture'
        }
        $rows = [System.Collections.Generic.List[object]]::new()
        $rows.Add($source)
        $attributed = New-AttributionGateResult -Step $step -Spec $spec -Results $rows -RunId fixture
        if ($case.Exit -eq 0 -and (($null -ne $attributed) -ne ($case.Expected -eq 0))) {
            throw "Same-run attribution masked incomplete evidence for '$($case.Name)'"
        }
        $source.Status = 'Fail'
        $failed = New-AttributionGateResult -Step $step -Spec $spec -Results $rows -RunId fixture
        if ($failed.Status -ne 'Fail' -or $failed.LogSha256 -cne $source.LogSha256) { throw 'Shared failures must propagate without executing the contract again' }
        $source.LogTruncated = $true
        if ($null -ne (New-AttributionGateResult -Step $step -Spec $spec -Results $rows -RunId fixture)) { throw 'Truncated logs cannot be attributed' }
    }
    Write-Output 'Per-command timing self-checks passed for passing, zero-execution and child-failure fixtures; product tests=0.'
    $delayedSummaryLog = Join-Path $fixtureRoot 'delayed-parent-summary.log'
    [IO.File]::WriteAllLines($delayedSummaryLog, @(
        '    Running tests/wanted.rs (target/debug/deps/wanted-123)',
        'running 2 tests',
        'test required_case ... ok',
        'test sibling_case ... ok',
        '    Running tests/wanted.rs (target/debug/deps/wanted-123)',
        'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out',
        'running 1 test',
        'test later_target_case ... ok',
        'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
    ))
    $delayedSummary = Get-TestSectionEvidence -LogPath $delayedSummaryLog -SectionKind tests/wanted.rs `
        -SectionBin wanted -RequiredTests @('required_case')
    if ($delayedSummary.RunningTests -ne 2 -or $delayedSummary.ExecutedTests -ne 2 -or
        $delayedSummary.MissingTests.Count -ne 0) {
        throw "A prior target summary reordered behind a duplicate artifact header must remain attributable: $($delayedSummary | ConvertTo-Json -Compress)"
    }
    $missingDelayedSummaryLog = Join-Path $fixtureRoot 'missing-delayed-parent-summary.log'
    [IO.File]::WriteAllLines($missingDelayedSummaryLog, @(
        '    Running tests/wanted.rs (target/debug/deps/wanted-123)',
        'running 1 test',
        'test required_case ... ok',
        '    Running tests/wanted.rs (target/debug/deps/wanted-123)',
        'running 1 test',
        'test later_target_case ... ok',
        'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
    ))
    $missingDelayedSummary = Get-TestSectionEvidence -LogPath $missingDelayedSummaryLog -SectionKind tests/wanted.rs `
        -SectionBin wanted -RequiredTests @('required_case')
    if ($missingDelayedSummary.RunningTests -ne 1 -or $missingDelayedSummary.ExecutedTests -ne 0) {
        throw "A later duplicate artifact result must not close a prior incomplete target: $($missingDelayedSummary | ConvertTo-Json -Compress)"
    }
    Write-Output 'Reordered Cargo summary and duplicate artifact boundary fixtures passed; product tests=0.'
    foreach ($case in @(
        @{Name='filtered-parent-pass'; Result='ok'; Child=$false; Matches=1; Required=@('safety::required_case'); Missing=0; Attributed=$true},
        @{Name='filtered-parent-ignored'; Result='ignored'; Child=$false; Matches=0; Required=@(); Missing=0; Attributed=$false},
        @{Name='filtered-child-only'; Result=$null; Child=$true; Matches=0; Required=@('safety::required_case'); Missing=1; Attributed=$false}
    )) {
        $lines = @('    Running tests/wanted.rs (target/debug/deps/wanted-123)', 'running 2 tests', 'test unrelated_case ... ok')
        if ($case.Child) {
            $lines += @('running 1 test', 'test safety::required_case ... ok',
                'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out', 'test parent_helper ... ok')
        } else { $lines += "test safety::required_case ... $($case.Result)" }
        $lines += if ($case.Result -eq 'ignored') {
            'test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out'
        } else { 'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out' }
        $log = Join-Path $fixtureRoot ($case.Name + '.log')
        [IO.File]::WriteAllLines($log, $lines)
        $section = Get-TestSectionEvidence -LogPath $log -SectionKind tests/wanted.rs -SectionBin wanted -Filter 'safety::' -RequiredTests $case.Required
        if ($section.FilterMatches -ne $case.Matches -or $section.MissingTests.Count -ne $case.Missing) {
            throw "$($case.Name) borrowed an ignored or child test: $($section | ConvertTo-Json -Compress)"
        }
        $source = [pscustomobject]@{Name='combined';Status='Pass';ExitCode=0;LogPath=$log;LogSha256=(Get-FileHash -LiteralPath $log).Hash;
            LogBytes=(Get-Item -LiteralPath $log).Length;LogTruncated=$false;DurationMs=0;StartedUtc='fixture';CompletedUtc='fixture'}
        $rows = [System.Collections.Generic.List[object]]::new()
        $rows.Add($source)
        $spec = @{SourceGate='combined';SectionKind='tests/wanted.rs';SectionBin='wanted';Filter='safety::';RequiredTests=$case.Required}
        if (($null -ne (New-AttributionGateResult -Step $step -Spec $spec -Results $rows -RunId fixture)) -ne $case.Attributed) {
            throw "Same-run attribution accepted incomplete filtered evidence for '$($case.Name)'"
        }
    }
    if ($IsLinux) {
        foreach ($receiptCase in @(
            @{ Name='single'; Contracts=@($settlement[0]); Arguments='-Name budget-work-settlement-contract'; Interrupted=$false },
            @{ Name='interrupted'; Contracts=$contracts; Arguments='-Group all'; Interrupted=$true }
        )) {
            $receiptRoot = Join-Path $fixtureRoot ('receipts-' + $receiptCase.Name)
            New-Item -ItemType Directory -Path $receiptRoot | Out-Null
            $firstBatch = @(Get-RuntimeContractBatches -Contracts $receiptCase.Contracts)[0]
            $lines = @()
            foreach ($section in @($firstBatch.Sections | Group-Object SectionKind,SectionBin)) {
                $target = $section.Group[0]
                $names = @($section.Group.RequiredTests | Sort-Object -Unique)
                $lines += "    Running $($target.SectionKind) (target/debug/deps/$($target.SectionBin)-123)"
                $lines += "running $($names.Count) tests"
                $lines += @($names | ForEach-Object { "test $_ ... ok" })
                $lines += "test result: ok. $($names.Count) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
            }
            $fakeOutput = Join-Path $receiptRoot 'cargo-output.txt'
            [IO.File]::WriteAllLines($fakeOutput, $lines)
            $fakeCargo = Join-Path $receiptRoot 'cargo'
            [IO.File]::WriteAllText($fakeCargo, @'
#!/bin/sh
set -eu
test "$PPID" = "$FSQ_RECEIPT_WRAPPER_PID" || exit 72
count=0
if test -f "$FSQ_RECEIPT_COUNT"; then count=$(cat "$FSQ_RECEIPT_COUNT"); fi
count=$((count + 1))
printf '%s\n' "$count" > "$FSQ_RECEIPT_COUNT"
if test "$FSQ_RECEIPT_INTERRUPT" = true && test "$count" -eq 2; then
    kill -KILL "$FSQ_RECEIPT_WRAPPER_PID"
    exit 73
fi
cat "$FSQ_RECEIPT_OUTPUT"
'@)
            & chmod +x -- $fakeCargo
            if ($LASTEXITCODE -ne 0) { throw 'Could not make isolated fake Cargo executable' }
            $receiptInvoke = Join-Path $receiptRoot 'invoke.ps1'
            $countPath = Join-Path $receiptRoot 'cargo-count.txt'
            $logDir = Join-Path $receiptRoot 'logs'
            [IO.File]::WriteAllLines($receiptInvoke, @(
                '$ErrorActionPreference = "Stop"',
                ('$env:PATH = ''' + $receiptRoot.Replace("'", "''") + ''' + [IO.Path]::PathSeparator + $env:PATH'),
                ('$env:FSQ_RECEIPT_COUNT = ''' + $countPath.Replace("'", "''") + ''''),
                ('$env:FSQ_RECEIPT_OUTPUT = ''' + $fakeOutput.Replace("'", "''") + ''''),
                ('$env:FSQ_RECEIPT_INTERRUPT = ''' + $receiptCase.Interrupted.ToString().ToLowerInvariant() + ''''),
                '$env:FSQ_RECEIPT_WRAPPER_PID = [string]$PID',
                '$env:CLAW_VERIFY_OBSERVE_CARGO = $null',
                ("& '" + $wrapper.Replace("'", "''") + "' -LogDir '" + $logDir.Replace("'", "''") + "' " + $receiptCase.Arguments),
                'exit $LASTEXITCODE'
            ))
            $receiptOutput = @(& pwsh -NoProfile -File $receiptInvoke 2>&1)
            $receiptExit = $LASTEXITCODE
            if (($receiptExit -eq 0) -eq $receiptCase.Interrupted) {
                throw "Batch receipt $($receiptCase.Name) returned unexpected exit ${receiptExit}: $($receiptOutput -join ' ')"
            }
            $runRoot = @(Get-ChildItem -LiteralPath $logDir -Directory)
            if ($runRoot.Count -ne 1) { throw 'Batch receipt fixture must produce exactly one run' }
            $receiptPath = Join-Path $runRoot[0].FullName 'batch-0000.json'
            $receipt = Get-Content -LiteralPath $receiptPath -Raw | ConvertFrom-Json
            if ($receipt.scope -ne 'targeted-batch' -or $receipt.fullGroupCompleted -ne $false -or
                $null -ne $receipt.inputStable -or $receipt.batchIndex -ne 0 -or
                $receipt.inputSha256 -cne (Get-FileHash -LiteralPath $receipt.inputPath).Hash.ToLowerInvariant() -or
                -not $receipt.batch.Result.Passed -or $receipt.batch.Result.ExitCode -ne 0 -or
                $receipt.batch.Result.DurationMs -lt 0 -or
                $receipt.batch.Result.LogSha256 -cne (Get-FileHash -LiteralPath $receipt.batch.Result.LogPath).Hash.ToLowerInvariant() -or
                @(Get-ChildItem -LiteralPath $runRoot[0].FullName -Filter '*.pending').Count) {
                throw 'Completed batch receipt lost its result, timing, input binding or atomic publication'
            }
            $finalPath = Join-Path $runRoot[0].FullName 'result.json'
            if ($receiptCase.Interrupted) {
                if ((Get-Content -LiteralPath $countPath -Raw).Trim() -ne '2' -or
                    (Test-Path -LiteralPath $finalPath) -or
                    (Test-Path -LiteralPath (Join-Path $runRoot[0].FullName 'batch-0001.json'))) {
                    throw 'Interrupted group must preserve only completed batches without a final success report'
                }
            } else {
                $final = Get-Content -LiteralPath $finalPath -Raw | ConvertFrom-Json
                if (-not $final.inputStable -or $final.runId -cne $receipt.runId -or
                    ($receipt.batch | ConvertTo-Json -Depth 10 -Compress) -cne
                    ($final.results[0] | ConvertTo-Json -Depth 10 -Compress)) {
                    throw 'Single completed batch must match the unchanged final group report'
                }
            }
        }
        Write-Output 'Completed-batch receipt self-checks passed: single completion and second-batch interruption; product tests=0.'
        $captureCheck = @(& python3 -B (Join-Path $repoRoot 'scripts/capture-test-failure.py') --self-test 2>&1)
        if ($LASTEXITCODE -ne 0) { throw "Failure fixture self-check failed: $captureCheck" }
        $captureProof = ($captureCheck -join [Environment]::NewLine) | ConvertFrom-Json
        if ($captureProof.checks_passed -ne 9 -or $captureProof.product_tests -ne 0) {
            throw 'Failure capture must exercise all bounds without inflating product test counts'
        }
        $nativeFixture = Join-Path ([IO.Path]::GetTempPath()) ('claw-runtime-facade-estop-' + [guid]::NewGuid().ToString())
        New-Item -ItemType Directory -Path $nativeFixture | Out-Null
        try {
            $payload = [byte[]](1,2,3,4)
            [IO.File]::WriteAllBytes((Join-Path $nativeFixture 'memory.db'), $payload)
            [IO.File]::WriteAllBytes((Join-Path $nativeFixture 'memory.db-wal'), $payload)
            $captureRoot = Join-Path $fixtureRoot 'capture'
            New-Item -ItemType Directory -Path $captureRoot | Out-Null
            $captureChild = Join-Path $fixtureRoot 'failed-fixture.ps1'
            @("Write-Output 'preserved failed estop fixture: $($nativeFixture.Replace("'","''"))'",'exit 101') |
                Set-Content -LiteralPath $captureChild
            $first = Invoke-ContractTest -Command @('pwsh','-NoProfile','-File',$captureChild) -Format Cargo -LogPath (Join-Path $captureRoot 'first.log')
            if ($first.Passed -or $first.ExitCode -ne 101 -or $LASTEXITCODE -ne 101 -or $first.FailureFixture.state -ne 'Preserved' -or
                $first.ExecutedTests -ne 0 -or $first.FailureFixture.files -ne 2) {
                throw 'Failed fixture capture changed the child result or invented product tests'
            }
            foreach ($name in @('memory.db','memory.db-wal')) {
                $saved = Join-Path $captureRoot "estop-saturation-first/fixture/$name"
                if ((Get-FileHash -LiteralPath $saved).Hash -cne (Get-FileHash -LiteralPath (Join-Path $nativeFixture $name)).Hash) {
                    throw 'Failed fixture bytes changed during capture'
                }
            }
            $second = Invoke-ContractTest -Command @('pwsh','-NoProfile','-File',$captureChild) -Format Cargo -LogPath (Join-Path $captureRoot 'second.log')
            if ($second.Passed -or $second.ExitCode -ne 101 -or $LASTEXITCODE -ne 101 -or $second.FailureFixture.state -ne 'RetainedExisting') {
                throw 'Repeated failures must preserve the first fixture and the failed exit code'
            }
        }
        finally {
            $nativeInfo = Get-Item -LiteralPath $nativeFixture
            if ($nativeInfo.Parent.FullName -cne [IO.Path]::GetTempPath().TrimEnd([IO.Path]::DirectorySeparatorChar) -or
                $nativeInfo.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unsafe fixture cleanup refused' }
            Remove-Item -LiteralPath $nativeFixture -Recurse -Force
        }
    } else {
        Write-Output 'NotRun: completed-batch receipt self-checks require Linux; product tests=0.'
    }
    Write-Output 'Runtime test section contracts passed.'
}
finally {
    $resolved = [IO.Path]::GetFullPath($fixtureRoot)
    if (-not $resolved.StartsWith($temporaryRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or
        (Get-Item -LiteralPath $resolved).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Unsafe fixture cleanup refused'
    }
    Remove-Item -LiteralPath $resolved -Recurse -Force
}
