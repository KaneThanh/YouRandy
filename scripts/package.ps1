param(
    [Parameter(Mandatory)][string]$RuntimeDir,
    [Parameter(Mandatory)][string]$OutDir,
    [switch]$SpotifyTrialBuild,
    [string]$SpotifyPublicInputDir
)
$ErrorActionPreference = 'Stop'
$spotifyPublic = $PSBoundParameters.ContainsKey('SpotifyPublicInputDir')
if ($spotifyPublic -and $SpotifyTrialBuild) {
    throw 'Use -SpotifyPublicInputDir separately from -SpotifyTrialBuild.'
}
if ($spotifyPublic -and [string]::IsNullOrWhiteSpace($SpotifyPublicInputDir)) {
    throw 'Supply a directory for -SpotifyPublicInputDir.'
}
$runtime = (Resolve-Path -LiteralPath $RuntimeDir).Path
$outputPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutDir)
$project = Split-Path -Parent $PSScriptRoot
$runtimes = @(
    @('libmpv-2.dll','0.42.0','94FB87247732C59915CD59808BC582E843A71C22214B7B6C1E5563AA8149CEF4'),
    @('yt-dlp.exe','2026.11.23','622ED48023CAC1DAA52A3BF3A6AC38F03514DE214B5F0FA069389FD0F6D17E5C'),
    @('deno.exe','2.9.8','924397800533D3EB0ED0C889B20AD70E18B970D93ACD8135BC043F425E528266')
)
foreach ($item in $runtimes) {
    $path = Join-Path $runtime $item[0]
    if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "Supply the tested $($item[0]) under $runtime" }
    if ((Get-FileHash -LiteralPath $path).Hash -ne $item[2]) { throw "Checksum mismatch for $path (expected $($item[1]))" }
}
$notices = 'libmpv-LGPL.txt','deno-LICENSE.md','yt-dlp-LICENSE.txt','standalone-GPL-3.0.txt'
foreach ($notice in $notices) {
    if (!(Test-Path -LiteralPath (Join-Path $runtime "notices/$notice") -PathType Leaf)) {
        throw "Supply notices/$notice from the corresponding upstream release."
    }
}
if (Test-Path -LiteralPath $outputPath) { throw "Choose a new package directory. $outputPath already exists." }
$featureArgs = @()
if ($SpotifyTrialBuild -or $spotifyPublic) { $featureArgs = @('--features', 'spotify-public-trial') }
$stage = $outputPath + '.staging-' + [guid]::NewGuid().ToString('N')
New-Item -ItemType Directory -Path $stage | Out-Null
try {
    if ($spotifyPublic) {
        & (Join-Path $PSScriptRoot 'stage-spotify-runtime.ps1') -RuntimeDir $SpotifyPublicInputDir -OutDir (Join-Path $stage 'spotify-public')
    }
    $messages = & cargo build --manifest-path (Join-Path $project 'Cargo.toml') --target x86_64-pc-windows-msvc --locked --release --bin yourandy --message-format=json-render-diagnostics @featureArgs
    if ($LASTEXITCODE) { throw 'Release build failed' }
    $executable = $messages | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.target.name -eq 'yourandy' -and $_.executable } | Select-Object -ExpandProperty executable -Last 1
    if (!$executable) { throw 'Cargo did not return the executable path' }
    Copy-Item -LiteralPath $executable -Destination $stage
    foreach ($item in $runtimes) { Copy-Item -LiteralPath (Join-Path $runtime $item[0]) -Destination $stage }
    Copy-Item -LiteralPath (Join-Path $runtime 'notices') -Destination $stage -Recurse
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'runtime-notices.md') -Destination $stage
    foreach ($installer in 'Install YouRandy.cmd', 'install-user.ps1', 'ShellShortcut.cs') {
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $installer) -Destination $stage
    }
    $manifest = foreach ($item in $runtimes) {
        [pscustomobject]@{ name=$item[0]; version=$item[1]; sha256=(Get-FileHash -LiteralPath (Join-Path $stage $item[0])).Hash }
    }
    $manifest | ConvertTo-Json | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $stage 'runtime.json')
    [IO.Directory]::Move($stage, $outputPath)
} finally {
    $remainingStage = Resolve-Path -LiteralPath $stage -ErrorAction SilentlyContinue
    if ($remainingStage -and $remainingStage.Path -eq $stage) {
        [IO.Directory]::Delete($remainingStage.Path, $true)
    }
}
Write-Output "Staged Windows x64 build at $outputPath"
