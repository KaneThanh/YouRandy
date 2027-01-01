param(
    [string]$Package = $PSScriptRoot,
    [string]$Destination = (Join-Path $env:LOCALAPPDATA 'Programs\YouRandy'),
    [string]$Programs = [Environment]::GetFolderPath('Programs'),
    [string]$Desktop = [Environment]::GetFolderPath('DesktopDirectory')
)
$ErrorActionPreference = 'Stop'
$Destination = [IO.Path]::GetFullPath($Destination)
$files = @('yourandy.exe', 'libmpv-2.dll', 'yt-dlp.exe', 'deno.exe', 'runtime.json',
    'runtime-notices.md', 'notices\libmpv-LGPL.txt', 'notices\deno-LICENSE.md',
    'notices\yt-dlp-LICENSE.txt', 'notices\standalone-GPL-3.0.txt')
$spotify = Join-Path $Package 'spotify-public'
if (!(Test-Path -LiteralPath (Join-Path $spotify 'python.exe') -PathType Leaf)) {
    throw 'Missing spotify-public. Extract the entire download and run Install YouRandy again.'
}
$root = (Get-Item -LiteralPath $Package).FullName.TrimEnd('\')
$files += Get-ChildItem -LiteralPath (Join-Path $root 'spotify-public') -Recurse -File |
    ForEach-Object { $_.FullName.Substring($root.Length + 1) }
foreach ($file in $files) {
    if (!(Test-Path -LiteralPath (Join-Path $Package $file) -PathType Leaf)) {
        throw "Missing $file. Extract the entire download and run Install YouRandy again."
    }
}
$exe = Join-Path $Destination 'yourandy.exe'
if (Get-Process -Name yourandy -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe }) {
    throw 'Choose Exit on the YouRandy tray icon, then run Install YouRandy again.'
}
if (!('ShellShortcut' -as [type])) {
    Add-Type -LiteralPath (Join-Path $PSScriptRoot 'ShellShortcut.cs')
}
foreach ($folder in $files | ForEach-Object { Split-Path -Parent (Join-Path $Destination $_) } | Select-Object -Unique) {
    [IO.Directory]::CreateDirectory($folder) | Out-Null
}
# Serialize upgrades. The OS releases this lock if the installer exits.
$lockPath = Join-Path $Destination '.install.lock'
try {
    $lock = [IO.FileStream]::new($lockPath, 'OpenOrCreate', 'ReadWrite', 'None', 4096, 'DeleteOnClose')
} catch {
    throw "Cannot start the update. Check that another installation is not running and that you can write to $Destination."
}
$suffix = '.' + [guid]::NewGuid().ToString('N')
$changed = [Collections.Generic.List[string]]::new()
$temporary = [Collections.Generic.List[string]]::new()
$backups = [Collections.Generic.List[string]]::new()
$previousExe = $exe + $suffix + '.old'
try {
    # Stage every byte before changing the installed files. Publish the executable last.
    foreach ($file in $files) {
        $stage = (Join-Path $Destination $file) + $suffix
        $temporary.Add($stage)
        [IO.File]::Copy((Join-Path $Package $file), $stage)
    }
    if ([IO.File]::Exists($exe)) {
        [IO.File]::Move($exe, $previousExe)
    }
    try {
        if (Get-Process -Name yourandy -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -in @($exe, $previousExe) }) {
            throw 'Choose Exit on the YouRandy tray icon, then run Install YouRandy again.'
        }
        foreach ($file in $files | Where-Object { $_ -ne 'yourandy.exe' }) {
            $targetFile = Join-Path $Destination $file
            $stage = $targetFile + $suffix
            if ([IO.File]::Exists($targetFile)) {
                $backup = $stage + '.old'
                [IO.File]::Replace($stage, $targetFile, $backup)
                $backups.Add($backup)
            } else {
                [IO.File]::Move($stage, $targetFile)
            }
            $changed.Add($targetFile)
        }
        [IO.File]::Move(($exe + $suffix), $exe)
    } catch {
        $changed.Reverse()
        foreach ($file in $changed) {
            $backup = $file + $suffix + '.old'
            if ([IO.File]::Exists($backup)) {
                [IO.File]::Copy($backup, $file, $true)
                [IO.File]::Delete($backup)
            } else {
                [IO.File]::Delete($file)
            }
        }
        if ([IO.File]::Exists($previousExe)) { [IO.File]::Move($previousExe, $exe) }
        throw
    }
    [IO.File]::Delete($previousExe)
    foreach ($file in $backups) { [IO.File]::Delete($file) }
} finally {
    $lock.Dispose()
    foreach ($file in $temporary) { [IO.File]::Delete($file) }
}
foreach ($folder in @($Programs, $Desktop)) {
    [IO.Directory]::CreateDirectory($folder) | Out-Null
    $null = [ShellShortcut]::Save((Join-Path $folder 'YouRandy.lnk'), $exe, $Destination, $false)
}
Write-Output 'YouRandy is ready. Open it from Start or the desktop.'
