# Recover a Windows Mobile Hotspot whose client (Radxa board) disappeared while
# the hotspot itself still reports On. Run with Windows PowerShell 5.1:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File recover-mobile-hotspot.ps1
# The script does nothing when a client is still associated; otherwise it cycles
# the hotspot once and prints BEFORE/AFTER state. It never reboots the board.
param(
    [int]$WaitSeconds = 8
)

if ($PSVersionTable.PSEdition -ne 'Desktop') {
    Write-Error "Run with Windows PowerShell 5.1 (WinRT APIs are unavailable in pwsh 7)."
    exit 64
}

try {
    [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager, Windows.Networking.NetworkOperators, ContentType=WindowsRuntime] | Out-Null
    [Windows.Networking.Connectivity.NetworkInformation, Windows.Networking.Connectivity, ContentType=WindowsRuntime] | Out-Null
    $profile = [Windows.Networking.Connectivity.NetworkInformation]::GetInternetConnectionProfile()
    if ($null -eq $profile) { Write-Error "No Internet connection profile."; exit 2 }
    $manager = [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager]::CreateFromConnectionProfile($profile)
    $before = "{0} clients={1}" -f $manager.TetheringOperationalState, $manager.ClientCount
    Write-Output ("BEFORE=" + $before)
    if ($manager.TetheringOperationalState -eq "On" -and $manager.ClientCount -gt 0) {
        Write-Output "ACTION=NOOP (client already associated)"
        exit 0
    }
    if ($manager.TetheringOperationalState -ne "On") {
        $manager.StartTetheringAsync() | Out-Null
        Start-Sleep -Seconds $WaitSeconds
    } else {
        $manager.StopTetheringAsync() | Out-Null
        Start-Sleep -Seconds 3
        $manager.StartTetheringAsync() | Out-Null
        Start-Sleep -Seconds $WaitSeconds
    }
    $after = "{0} clients={1}" -f $manager.TetheringOperationalState, $manager.ClientCount
    Write-Output ("AFTER=" + $after)
    Write-Output "ACTION=CYCLED"
    exit 0
} catch {
    Write-Error ("HOTSPOT_RECOVERY_FAILED: " + $_.Exception.Message)
    exit 1
}
