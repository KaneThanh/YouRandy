param(
    [string]$RuntimeDir = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target/runtime-input'),
    [string]$Target = 'D:\Apps\YouRandy',
    [string]$Programs = [Environment]::GetFolderPath('Programs'),
    [string]$Desktop = [Environment]::GetFolderPath('DesktopDirectory')
)
# Refresh the always-latest development build in one fixed folder.
# Versioned releases are packaged separately with package.ps1.
$ErrorActionPreference = 'Stop'
$targetPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Target).TrimEnd('\')

function Assert-NotRunning {
    $running = Get-Process -Name yourandy -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and $_.Path.StartsWith("$targetPath\", [StringComparison]::OrdinalIgnoreCase) }
    if ($running) {
        throw "YouRandy is running from $targetPath. Choose Exit from its tray icon, then run this script again."
    }
}
Assert-NotRunning

$parent = Split-Path -Parent $targetPath
New-Item -ItemType Directory -Force -Path $parent | Out-Null
$suffix = [guid]::NewGuid().ToString('N')
$staged = "$targetPath.new-$suffix"
$old = "$targetPath.old-$suffix"
try {
    & (Join-Path $PSScriptRoot 'package.ps1') -RuntimeDir $RuntimeDir -OutDir $staged
    if (!(Test-Path -LiteralPath (Join-Path $staged 'yourandy.exe'))) { throw 'Packaging did not produce yourandy.exe' }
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
$shell = New-Object -ComObject WScript.Shell
foreach ($folder in $Programs, $Desktop) {
    $shortcut = Join-Path $folder 'YouRandy.lnk'
    $link = $shell.CreateShortcut($shortcut)
    if ($link.TargetPath -and $link.TargetPath -ne $exe) { continue }
    [IO.Directory]::CreateDirectory($folder) | Out-Null
    $link.TargetPath = $exe
    $link.WorkingDirectory = $targetPath
    $link.Description = 'YouRandy music player'
    $link.Save()
    Write-Output "Shortcut: $shortcut"
}
