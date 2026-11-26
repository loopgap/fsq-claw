# Validate release-facing package metadata across the Rust workspace and GUI.

param(
    [string]$Root = ".",
    [int]$ExpectedWorkspacePackageCount = 18
)

$ErrorActionPreference = "Stop"
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$violations = New-Object System.Collections.Generic.List[string]

function Add-Violation {
    param([string]$Message)
    [void]$violations.Add($Message)
}

try {
    $rootItem = Get-Item -LiteralPath $Root -Force -ErrorAction Stop
    if (-not $rootItem.PSIsContainer) {
        Add-Violation "release metadata root is not a directory: $Root"
        $rootPath = $null
    }
    else {
        $rootPath = $rootItem.FullName
    }
}
catch {
    Add-Violation "release metadata root cannot be resolved: $Root ($($_.Exception.Message))"
    $rootPath = $null
}

function Get-JsonDocument {
    param(
        [string]$Path,
        [string]$Label,
        [switch]$NormalizeEmptyObjectKeys
    )

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        Add-Violation "$Label is missing: $Path"
        return $null
    }

    try {
        $jsonText = Get-Content -LiteralPath $Path -Raw -ErrorAction Stop
        # PowerShell 7 supports empty JSON object keys through -AsHashtable;
        # Windows PowerShell 5.1 does not.  Normalize only the package-lock
        # root entry for the latter, then address it as __root__ below.
        $convertCommand = Get-Command ConvertFrom-Json -ErrorAction Stop
        if ($convertCommand.Parameters.ContainsKey("AsHashtable")) {
            return ($jsonText | ConvertFrom-Json -AsHashtable)
        }
        if ($NormalizeEmptyObjectKeys) {
            $jsonText = [regex]::Replace($jsonText, '(?s)("packages"\s*:\s*\{\s*)""\s*:', '$1"__root__":')
        }
        return ($jsonText | ConvertFrom-Json)
    }
    catch {
        Add-Violation "$Label is not valid JSON: $Path ($($_.Exception.Message))"
        return $null
    }
}

function Get-PropertyValue {
    param(
        [object]$Object,
        [string]$PropertyName
    )

    if ($null -eq $Object) {
        return $null
    }
    if ($Object -is [System.Collections.IDictionary]) {
        if ($Object.Contains($PropertyName)) {
            return $Object[$PropertyName]
        }
        return $null
    }
    $property = $Object.PSObject.Properties[$PropertyName]
    if ($null -eq $property) {
        return $null
    }
    return $property.Value
}

function Get-StringProperty {
    param(
        [object]$Object,
        [string]$PropertyName
    )

    $value = Get-PropertyValue $Object $PropertyName
    if ($null -eq $value) {
        return $null
    }
    return ([string]$value).Trim()
}

function Test-VersionValue {
    param(
        [string]$Label,
        [object]$Object,
        [string]$PropertyName,
        [string]$ExpectedVersion
    )

    $value = Get-StringProperty $Object $PropertyName
    if ([string]::IsNullOrWhiteSpace($value)) {
        Add-Violation "$Label version is missing or empty"
        return
    }
    if ([string]::IsNullOrWhiteSpace($ExpectedVersion)) {
        Add-Violation "$Label version '$value' cannot be compared because root Cargo version is unavailable"
        return
    }
    if ($value -ne $ExpectedVersion) {
        Add-Violation "$Label version '$value' does not match root Cargo version '$ExpectedVersion'"
    }
}

function Test-RootLicenseContract {
    param([string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        Add-Violation "root LICENSE is missing: $Path"
        return
    }

    try {
        $licenseLines = @(Get-Content -LiteralPath $Path -ErrorAction Stop)
    }
    catch {
        Add-Violation "root LICENSE cannot be read: $Path ($($_.Exception.Message))"
        return
    }

    if ($licenseLines.Count -eq 0 -or ([string]$licenseLines[0]) -cne "MIT License") {
        Add-Violation "root LICENSE first line must be exactly 'MIT License'"
    }

    $copyrightLine = "Copyright (c) 2026 fsq-claw contributors"
    $copyrightMatches = @($licenseLines | Where-Object { ([string]$_) -ceq $copyrightLine })
    if ($copyrightMatches.Count -ne 1) {
        Add-Violation "root LICENSE must contain exactly one copyright line: $copyrightLine"
    }
}

function Test-TauriPackagingContract {
    param([object]$Configuration)

    if ($null -eq $Configuration) {
        return
    }

    $bundle = Get-PropertyValue $Configuration "bundle"
    if ($null -eq $bundle) {
        Add-Violation "GUI Tauri configuration bundle object is missing"
        return
    }

    $targets = Get-PropertyValue $bundle "targets"
    $targetValue = if ($targets -is [System.Array]) {
        [string]::Join(",", @($targets | ForEach-Object { [string]$_ }))
    }
    else {
        [string]$targets
    }
    if ($targetValue -cne "nsis") {
        Add-Violation "GUI Tauri bundle.targets must be exactly 'nsis'"
    }

    $windows = Get-PropertyValue $bundle "windows"
    if ($null -eq $windows) {
        Add-Violation "GUI Tauri bundle.windows object is missing"
        return
    }

    $webviewInstallMode = Get-PropertyValue $windows "webviewInstallMode"
    $webviewType = Get-StringProperty $webviewInstallMode "type"
    if ($webviewType -cne "downloadBootstrapper") {
        Add-Violation "GUI Tauri Windows webviewInstallMode.type must be exactly 'downloadBootstrapper'"
    }

    $nsis = Get-PropertyValue $windows "nsis"
    $installMode = Get-StringProperty $nsis "installMode"
    if ($installMode -cne "currentUser") {
        Add-Violation "GUI Tauri Windows nsis.installMode must be exactly 'currentUser'"
    }
}

function Test-CapabilityContract {
    param([object]$Capabilities)

    if ($null -eq $Capabilities) {
        return
    }

    $windows = @(Get-PropertyValue $Capabilities "windows")
    $mainWindow = @($windows | Where-Object { ([string]$_) -ceq "main" })
    if ($mainWindow.Count -eq 0) {
        Add-Violation "GUI default capability must grant the main window (windows includes 'main')"
    }
    if ($windows.Count -ne 1 -or $mainWindow.Count -ne 1) {
        Add-Violation "GUI default capability windows must contain exactly the main window"
    }
    foreach ($window in $windows) {
        if (([string]$window) -match '(?i)remote') {
            Add-Violation "GUI default capability must not target a remote window: $window"
        }
    }

    $remoteProperty = Get-PropertyValue $Capabilities "remote"
    if ($null -ne $remoteProperty) {
        Add-Violation "GUI default capability must not declare a remote property"
    }
    foreach ($permission in @(Get-PropertyValue $Capabilities "permissions")) {
        if (([string]$permission) -match '(?i)remote') {
            Add-Violation "GUI default capability must not grant a remote permission: $permission"
        }
    }
}

function Test-ReleaseWorkflowContract {
    param([string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        Add-Violation "release candidate workflow is missing: $Path"
        return
    }

    try {
        $workflowLines = @(Get-Content -LiteralPath $Path -ErrorAction Stop)
    }
    catch {
        Add-Violation "release candidate workflow cannot be read: $Path ($($_.Exception.Message))"
        return
    }

    # This small YAML scanner intentionally accepts only the mapping forms used
    # by the workflow contract.  It avoids a YAML dependency and scopes nested
    # keys by indentation so comments or unrelated job inputs cannot satisfy it.
    $activeLines = @($workflowLines | Where-Object { ([string]$_) -notmatch '^\s*#' })
    $onIndex = -1
    for ($index = 0; $index -lt $activeLines.Count; $index++) {
        if (([string]$activeLines[$index]) -match '^(?:on|''on''|"on")\s*:\s*(.*)$') {
            $onIndex = $index
            break
        }
    }
    if ($onIndex -lt 0) {
        Add-Violation "release candidate workflow is missing an 'on' trigger map"
    }
    else {
        $onLine = [string]$activeLines[$onIndex]
        $onIndent = $onLine.Length - $onLine.TrimStart().Length
        $onRemainder = (($onLine -split ':', 2)[1]).Trim()
        $onBlock = New-Object System.Collections.Generic.List[string]
        if (-not [string]::IsNullOrWhiteSpace($onRemainder)) {
            [void]$onBlock.Add($onRemainder)
        }
        for ($index = $onIndex + 1; $index -lt $activeLines.Count; $index++) {
            $line = [string]$activeLines[$index]
            if ([string]::IsNullOrWhiteSpace($line)) {
                continue
            }
            $indent = $line.Length - $line.TrimStart().Length
            if ($indent -le $onIndent) {
                break
            }
            [void]$onBlock.Add($line)
        }
        $onText = $onBlock -join "`n"
        $dispatchMatch = [regex]::Match($onText, '(?m)^\s*(?:workflow_dispatch)\s*:')
        if (-not $dispatchMatch.Success -and $onText -notmatch '(?i)\[\s*workflow_dispatch\s*\]') {
            Add-Violation "release candidate workflow must expose on.workflow_dispatch"
        }
        else {
            $dispatchLines = @($onBlock | Where-Object { $_ -notmatch '^\s*workflow_dispatch\s*:\s*$' })
            $dispatchText = $onText
            $inputsMatch = [regex]::Match($dispatchText, '(?ms)^\s*inputs\s*:.*?(?=^\s{2}\S|\z)')
            if (-not $inputsMatch.Success) {
                Add-Violation "release candidate workflow workflow_dispatch.inputs map is missing"
            }
            else {
                $inputsText = $inputsMatch.Value
                $qualityMatch = [regex]::Match($inputsText, '(?ms)^\s*quality_run_id\s*:.*?(?=^\s{4}\S|\z)')
                if (-not $qualityMatch.Success) {
                    Add-Violation "release candidate workflow input quality_run_id is missing"
                }
                elseif ($qualityMatch.Value -notmatch '(?mi)^\s*required\s*:\s*true\s*(?:#.*)?$') {
                    Add-Violation "release candidate workflow input quality_run_id.required must be true"
                }
            }
        }
    }

    $permissionsIndex = -1
    for ($index = 0; $index -lt $activeLines.Count; $index++) {
        if (([string]$activeLines[$index]) -match '^permissions\s*:\s*(.*)$') {
            $permissionsIndex = $index
            break
        }
    }
    if ($permissionsIndex -lt 0) {
        Add-Violation "release candidate workflow top-level permissions map is missing"
    }
    else {
        $permissionsLine = [string]$activeLines[$permissionsIndex]
        $permissionsIndent = $permissionsLine.Length - $permissionsLine.TrimStart().Length
        $permissionsRemainder = (($permissionsLine -split ':', 2)[1]).Trim()
        $permissionsLines = New-Object System.Collections.Generic.List[string]
        if (-not [string]::IsNullOrWhiteSpace($permissionsRemainder)) {
            [void]$permissionsLines.Add($permissionsRemainder)
        }
        for ($index = $permissionsIndex + 1; $index -lt $activeLines.Count; $index++) {
            $line = [string]$activeLines[$index]
            if ([string]::IsNullOrWhiteSpace($line)) {
                continue
            }
            $indent = $line.Length - $line.TrimStart().Length
            if ($indent -le $permissionsIndent) {
                break
            }
            [void]$permissionsLines.Add($line)
        }
        $permissionsText = $permissionsLines -join "`n"
        foreach ($permission in @("contents", "actions")) {
            $permissionPattern = "(?mi)^\s*$permission\s*:\s*read\s*(?:#.*)?$"
            if ($permissionsText -notmatch $permissionPattern -and
                $permissionsText -notmatch "(?i)\{.*\b$permission\s*:\s*read\b.*\}") {
                Add-Violation "release candidate workflow permissions.$permission must be read"
            }
        }
    }
}

function Test-SbomToolContract {
    param(
        [string]$GeneratorPath,
        [string]$AboutPath
    )

    if (-not (Test-Path -LiteralPath $GeneratorPath -PathType Leaf)) {
        Add-Violation "release compliance generator is missing: $GeneratorPath"
    }
    else {
        $generatorText = Get-Content -LiteralPath $GeneratorPath -Raw
        $toolContracts = @(
            @{ Label = "cargo-cyclonedx"; Pattern = 'CargoCycloneDx\s*=\s*.*?0\.5\.9' },
            @{ Label = "cyclonedx-npm"; Pattern = 'CycloneDxNpm\s*=\s*.*?6\.0\.0' },
            @{ Label = "cargo-about"; Pattern = 'CargoAbout\s*=\s*.*?0\.9\.1' }
        )
        foreach ($contract in $toolContracts) {
            if ($generatorText -notmatch $contract.Pattern) {
                Add-Violation "release compliance generator does not pin $($contract.Label) to the required version"
            }
        }
        if ($generatorText -notmatch '(?i)@cyclonedx/cyclonedx-npm@6\.0\.0') {
            Add-Violation "release compliance generator must invoke cyclonedx-npm 6.0.0 offline"
        }

        $inputContracts = @(
            @{ Label = "clean-state probes"; Pattern = '(?s)--porcelain=v1.*?--untracked-files=all' },
            @{ Label = "HEAD probes"; Pattern = 'rev-parse\s*"?,?\s*"?HEAD' },
            @{ Label = "input hash helper"; Pattern = '(?s)Get-InputSummary.*?Get-Sha256Hex' },
            @{ Label = "Cargo.toml input hash"; Pattern = '"Cargo\.toml"' },
            @{ Label = "Cargo.lock input hash"; Pattern = '"Cargo\.lock"' },
            @{ Label = "GUI manifest input hash"; Pattern = 'crates/claw-gui/package\.json' },
            @{ Label = "GUI lockfile input hash"; Pattern = 'crates/claw-gui/package-lock\.json' },
            @{ Label = "cargo-about input hash"; Pattern = '"about\.toml"' },
            @{ Label = "LICENSE input hash"; Pattern = '"LICENSE"' },
            @{ Label = "workspace Cargo manifest discovery"; Pattern = '(?s)Get-ChildItem.*-Recurse.*-Filter\s+"Cargo\.toml"' },
            @{ Label = "workspace Cargo manifest inputs"; Pattern = 'crateManifestFiles' },
            @{ Label = "optional Cargo config input"; Pattern = '(?s)\.cargo/config\.toml.*?Test-Path' },
            @{ Label = "dynamic input path summary"; Pattern = 'inputPathList' },
            @{ Label = "pre-generation input snapshot"; Pattern = 'initialInputs' },
            @{ Label = "post-generation input snapshot"; Pattern = 'finalInputs' },
            @{ Label = "input stability assertion"; Pattern = 'Assert-InputSummaryStable\s+\$initialInputs\s+\$finalInputs' },
            @{ Label = "pre-generation repository snapshot"; Pattern = 'initialRepository' },
            @{ Label = "post-generation repository snapshot"; Pattern = 'finalRepository' },
            @{ Label = "repository stability output"; Pattern = 'repositoryStable\s*=' },
            @{ Label = "input summary output"; Pattern = 'inputs\s*=\s*\[ordered\]@\{' },
            @{ Label = "tool binary digest summary"; Pattern = 'initialToolBinaryHashes' },
            @{ Label = "post-generation tool binary digest"; Pattern = 'finalToolBinaryHashes' },
            @{ Label = "tool binary stability assertion"; Pattern = 'Assert-ToolBinaryHashesStable\s+\$initialToolBinaryHashes\s+\$finalToolBinaryHashes' },
            @{ Label = "tool binary output"; Pattern = 'toolBinaries\s*=\s*\$toolBinaryRecord' },
            @{ Label = "tool binary summary output"; Pattern = 'toolBinarySummary\s*=\s*\$toolBinarySummary' },
            @{ Label = "nested tool binary output"; Pattern = 'binarySha256\s*=\s*\$initialToolBinaryHashes' },
            @{ Label = "final nested tool binary output"; Pattern = 'binarySha256Final\s*=\s*\$finalToolBinaryHashes' },
            @{ Label = "Node version summary"; Pattern = 'nodeVersion' },
            @{ Label = "npm version summary"; Pattern = 'npmVersion' },
            @{ Label = "SOURCE_DATE_EPOCH summary"; Pattern = 'sourceDateEpoch' }
        )
        foreach ($contract in $inputContracts) {
            if ($generatorText -notmatch $contract.Pattern) {
                Add-Violation "release compliance generator is missing $($contract.Label)"
            }
        }

        $cycloneArgsMatch = [regex]::Match($generatorText, '(?s)\$cargoCycloneDxArgs\s*=\s*@\((.*?)\)')
        if (-not $cycloneArgsMatch.Success -or $cycloneArgsMatch.Groups[1].Value -notmatch '"--(?:locked|frozen)"') {
            Add-Violation "cargo-cyclonedx invocation must use a supported --locked or --frozen compatibility flag"
        }
        if ($generatorText -notmatch 'CARGO_NET_OFFLINE\s*=\s*"true"') {
            Add-Violation "release compliance generator must force Cargo offline mode"
        }
    }

    if (-not (Test-Path -LiteralPath $AboutPath -PathType Leaf)) {
        Add-Violation "cargo-about configuration is missing: $AboutPath"
    }
}

if ($null -ne $rootPath) {
    $cargoManifestPath = Join-Path $rootPath "Cargo.toml"
    if (-not (Test-Path -LiteralPath $cargoManifestPath -PathType Leaf)) {
        Add-Violation "root Cargo manifest is missing: $cargoManifestPath"
    }
    else {
        # Keep stdout parseable while still retaining native-command diagnostics.
        # Cargo emits one JSON document for this invocation; extracting the outer
        # object also tolerates harmless warning lines on stderr.
        try {
            $metadataOutput = @(& cargo metadata --locked --no-deps --format-version 1 --manifest-path $cargoManifestPath 2>&1)
            $cargoExitCode = $LASTEXITCODE
        }
        catch {
            $metadataOutput = @()
            $cargoExitCode = 1
            Add-Violation "cargo metadata could not start: $($_.Exception.Message)"
        }

        if ($cargoExitCode -ne 0) {
            $diagnostic = ($metadataOutput | ForEach-Object { [string]$_ }) -join " "
            if ([string]::IsNullOrWhiteSpace($diagnostic)) {
                $diagnostic = "no diagnostics"
            }
            Add-Violation "cargo metadata failed with exit code ${cargoExitCode}: $diagnostic"
            $metadata = $null
        }
        else {
            $metadataText = ($metadataOutput | ForEach-Object { [string]$_ }) -join "`n"
            $jsonStart = $metadataText.IndexOf("{")
            $jsonEnd = $metadataText.LastIndexOf("}")
            if ($jsonStart -lt 0 -or $jsonEnd -lt $jsonStart) {
                Add-Violation "cargo metadata returned no JSON document"
                $metadata = $null
            }
            else {
                try {
                    $metadata = $metadataText.Substring($jsonStart, $jsonEnd - $jsonStart + 1) | ConvertFrom-Json
                }
                catch {
                    Add-Violation "cargo metadata JSON could not be parsed: $($_.Exception.Message)"
                    $metadata = $null
                }
            }
        }

        $workspaceMemberIds = @()
        $packages = @()
        if ($null -ne $metadata) {
            $workspaceMemberIds = @($metadata.workspace_members)
            $packages = @($metadata.packages)
            if ($workspaceMemberIds.Count -ne $ExpectedWorkspacePackageCount) {
                Add-Violation "Rust workspace member count is $($workspaceMemberIds.Count); expected $ExpectedWorkspacePackageCount"
            }
            if ($packages.Count -ne $ExpectedWorkspacePackageCount) {
                Add-Violation "cargo metadata package count is $($packages.Count); expected $ExpectedWorkspacePackageCount"
            }

            $packagesById = @{}
            foreach ($package in $packages) {
                $packageId = Get-StringProperty $package "id"
                if ([string]::IsNullOrWhiteSpace($packageId)) {
                    Add-Violation "Rust workspace package has an empty metadata id"
                    continue
                }
                if ($packagesById.ContainsKey($packageId)) {
                    Add-Violation "cargo metadata returned duplicate package id: $packageId"
                    continue
                }
                $packagesById[$packageId] = $package
            }

            $workspacePackages = New-Object System.Collections.Generic.List[object]
            foreach ($memberId in $workspaceMemberIds) {
                $memberKey = [string]$memberId
                if (-not $packagesById.ContainsKey($memberKey)) {
                    Add-Violation "workspace member is missing from cargo metadata packages: $memberKey"
                    continue
                }
                [void]$workspacePackages.Add($packagesById[$memberKey])
            }

            $rootPackages = @($workspacePackages | Where-Object { (Get-StringProperty $_ "name") -eq "claw" })
            if ($rootPackages.Count -ne 1) {
                Add-Violation "canonical root package 'claw' count is $($rootPackages.Count); expected exactly one"
                $rootPackage = $null
            }
            else {
                $rootPackage = $rootPackages[0]
            }

            $rootVersion = Get-StringProperty $rootPackage "version"
            if ([string]::IsNullOrWhiteSpace($rootVersion)) {
                Add-Violation "canonical root package 'claw' version is missing or empty"
            }

            if ($workspacePackages.Count -gt 0) {
                $seenVersions = @{}
                $seenRepositories = @{}
                foreach ($package in $workspacePackages) {
                    $packageName = Get-StringProperty $package "name"
                    if ([string]::IsNullOrWhiteSpace($packageName)) {
                        $packageName = "<unnamed>"
                        Add-Violation "Rust workspace package name is missing or empty"
                    }

                    $packageVersion = Get-StringProperty $package "version"
                    if ([string]::IsNullOrWhiteSpace($packageVersion)) {
                        Add-Violation "Rust package '$packageName' version is missing or empty"
                    }
                    else {
                        $seenVersions[$packageVersion] = $true
                        if (-not [string]::IsNullOrWhiteSpace($rootVersion) -and $packageVersion -ne $rootVersion) {
                            Add-Violation "Rust package '$packageName' version '$packageVersion' does not match root Cargo version '$rootVersion'"
                        }
                    }

                    $packageRepository = Get-StringProperty $package "repository"
                    if ([string]::IsNullOrWhiteSpace($packageRepository)) {
                        Add-Violation "Rust package '$packageName' repository is missing or empty"
                    }
                    else {
                        $seenRepositories[$packageRepository] = $true
                    }
                }
                if ($seenVersions.Count -gt 1) {
                    Add-Violation "Rust workspace package versions are not identical: $([string]::Join(', ', @($seenVersions.Keys | Sort-Object)))"
                }
                if ($seenRepositories.Count -gt 1) {
                    Add-Violation "Rust workspace package repositories are not identical: $([string]::Join(', ', @($seenRepositories.Keys | Sort-Object)))"
                }
            }
        }
        else {
            $rootVersion = $null
        }

        $guiPackageJson = Get-JsonDocument (Join-Path $rootPath "crates/claw-gui/package.json") "GUI package.json"
        $guiPackageLock = Get-JsonDocument (Join-Path $rootPath "crates/claw-gui/package-lock.json") "GUI package-lock.json" -NormalizeEmptyObjectKeys
        $tauriConfig = Get-JsonDocument (Join-Path $rootPath "crates/claw-gui/src-tauri/tauri.conf.json") "GUI Tauri configuration"
        $defaultCapability = Get-JsonDocument (Join-Path $rootPath "crates/claw-gui/src-tauri/capabilities/default.json") "GUI default capability"

        Test-VersionValue "GUI package.json" $guiPackageJson "version" $rootVersion
        Test-VersionValue "GUI Tauri configuration" $tauriConfig "version" $rootVersion
        Test-VersionValue "GUI package-lock.json" $guiPackageLock "version" $rootVersion
        Test-RootLicenseContract (Join-Path $rootPath "LICENSE")
        Test-TauriPackagingContract $tauriConfig
        Test-CapabilityContract $defaultCapability
        Test-ReleaseWorkflowContract (Join-Path $rootPath ".github/workflows/release-candidate.yml")
        Test-SbomToolContract (Join-Path $rootPath "scripts/generate-release-compliance.ps1") (Join-Path $rootPath "about.toml")

        $lockPackages = Get-PropertyValue $guiPackageLock "packages"
        if ($null -eq $lockPackages) {
            Add-Violation "GUI package-lock.json packages map is missing"
        }
        else {
            $lockRoot = Get-PropertyValue $lockPackages ""
            if ($null -eq $lockRoot) {
                # Windows PowerShell 5.1 uses the normalized key above.
                $lockRoot = Get-PropertyValue $lockPackages "__root__"
            }
            if ($null -eq $lockRoot) {
                Add-Violation "GUI package-lock.json root package entry packages[''] is missing"
            }
            else {
                Test-VersionValue "GUI package-lock.json root package entry" $lockRoot "version" $rootVersion
            }
        }
    }
}

if ($violations.Count -gt 0) {
    Write-Host "Release metadata check failed:" -ForegroundColor Red
    foreach ($violation in $violations) {
        Write-Host " - $violation" -ForegroundColor Red
    }
    exit 1
}

Write-Host "Release metadata check passed: Rust workspace packages and GUI versions are aligned." -ForegroundColor Green
exit 0
