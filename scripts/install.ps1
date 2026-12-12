param(
    [string]$RuntimeDir = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target/runtime-input'),
    [string]$Target = 'D:\Apps\YouRandy',
    [string]$Programs = [Environment]::GetFolderPath('Programs'),
    [string]$Desktop = [Environment]::GetFolderPath('DesktopDirectory'),
    [string[]]$SpotifyTrialPlaylistId,
    [string]$SpotifyTrialInputDir,
    [string]$SpotifyPublicInputDir
)
# Refresh the always-latest development build in one fixed folder.
# Versioned releases are packaged separately with package.ps1.
$ErrorActionPreference = 'Stop'
$spotifyTrial = $PSBoundParameters.ContainsKey('SpotifyTrialPlaylistId')
$spotifyTrialInput = $PSBoundParameters.ContainsKey('SpotifyTrialInputDir')
$spotifyPublic = $PSBoundParameters.ContainsKey('SpotifyPublicInputDir')
if ($spotifyPublic -and ($spotifyTrial -or $spotifyTrialInput)) {
    throw 'Use -SpotifyPublicInputDir separately from the Spotify trial options.'
}
if ($spotifyPublic -and [string]::IsNullOrWhiteSpace($SpotifyPublicInputDir)) {
    throw 'Supply a directory for -SpotifyPublicInputDir.'
}
if ($spotifyTrial -ne $spotifyTrialInput -or
    ($spotifyTrial -and [string]::IsNullOrWhiteSpace($SpotifyTrialInputDir))) {
    throw 'Supply -SpotifyTrialPlaylistId and -SpotifyTrialInputDir together.'
}
if ($spotifyTrial) {
    if ($SpotifyTrialPlaylistId.Count -lt 1 -or $SpotifyTrialPlaylistId.Count -gt 3) {
        throw 'Supply one to three Spotify trial playlist IDs.'
    }
    foreach ($id in $SpotifyTrialPlaylistId) {
        if ($id -cnotmatch '\A[A-Za-z0-9]{22}\z') {
            throw 'Each Spotify trial playlist ID must contain exactly 22 ASCII letters or digits.'
        }
    }
}
$targetPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Target).TrimEnd('\')

function Assert-NotRunning {
    $running = Get-Process -Name yourandy -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and $_.Path.StartsWith("$targetPath\", [StringComparison]::OrdinalIgnoreCase) }
    if ($running) {
        throw "YouRandy is running from $targetPath. Choose Exit from its tray icon, then run this script again."
    }
}
Assert-NotRunning
if (!('ShellShortcut' -as [type])) {
    Add-Type -LiteralPath (Join-Path $PSScriptRoot 'ShellShortcut.cs')
}

$parent = Split-Path -Parent $targetPath
New-Item -ItemType Directory -Force -Path $parent | Out-Null
$suffix = [guid]::NewGuid().ToString('N')
$staged = "$targetPath.new-$suffix"
$old = "$targetPath.old-$suffix"
$packageArgs = @{ RuntimeDir = $RuntimeDir; OutDir = $staged; SpotifyTrialBuild = $spotifyTrial }
if ($spotifyPublic) { $packageArgs.SpotifyPublicInputDir = $SpotifyPublicInputDir }
try {
    & (Join-Path $PSScriptRoot 'package.ps1') @packageArgs
    if (!(Test-Path -LiteralPath (Join-Path $staged 'yourandy.exe'))) { throw 'Packaging did not produce yourandy.exe' }
    if ($spotifyTrial) {
        $trialRuntime = Join-Path $staged 'spotify-trial'
        & (Join-Path $PSScriptRoot 'stage-spotify-runtime.ps1') -RuntimeDir $SpotifyTrialInputDir -OutDir $trialRuntime
        Set-Content -LiteralPath (Join-Path $trialRuntime 'playlist-id.txt') -Encoding ASCII -Value $SpotifyTrialPlaylistId
    }
    # The app may have been opened while packaging ran.
    Assert-NotRunning
    # Swap whole folders so a failed update leaves the previous build intact.
    if (Test-Path -LiteralPath $targetPath) { [IO.Directory]::Move($targetPath, $old) }
    try {
        [IO.Directory]::Move($staged, $targetPath)
    } catch {
        if (Test-Path -LiteralPath $old) { [IO.Directory]::Move($old, $targetPath) }
        throw
    }
} finally {
    if (Test-Path -LiteralPath $staged) { Remove-Item -LiteralPath $staged -Recurse -Force }
}
if (Test-Path -LiteralPath $old) { Remove-Item -LiteralPath $old -Recurse -Force }
$commit = git -C (Split-Path -Parent $PSScriptRoot) log -1 --format='%h %s' 2>$null
Set-Content -LiteralPath (Join-Path $targetPath 'BUILD.txt') -Encoding UTF8 -Value @(
    "Development build installed $(Get-Date -Format 'yyyy-MM-dd HH:mm')",
    "Last commit: $commit (uncommitted changes may be included)"
)
Write-Output "Development build ready: $targetPath\yourandy.exe"

# The development shortcuts stay valid across refreshes. Keep shortcuts owned by a packaged install.
$exe = Join-Path $targetPath 'yourandy.exe'
foreach ($folder in $Programs, $Desktop) {
    $shortcut = Join-Path $folder 'YouRandy.lnk'
    [IO.Directory]::CreateDirectory($folder) | Out-Null
    if ([ShellShortcut]::Save($shortcut, $exe, $targetPath, $true)) {
        Write-Output "Shortcut: $shortcut"
    }
}
