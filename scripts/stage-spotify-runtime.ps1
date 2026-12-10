# Stages the offline developer trial runtime separately from the Windows app package.
param(
    [Parameter(Mandatory)][string]$RuntimeDir,
    [Parameter(Mandatory)][string]$OutDir
)
$ErrorActionPreference = 'Stop'
$runtime = (Resolve-Path -LiteralPath $RuntimeDir).Path
$outputPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutDir)
if (Test-Path -LiteralPath $outputPath) { throw "Choose a new trial runtime directory. $outputPath already exists." }

$inputs = @(
    [pscustomobject]@{ name = 'python-3.12.10-embed-amd64.zip'; version = '3.12.10'; sha256 = '4ACBED6DD1C744B0376E3B1CF57CE906F9DC9E95E68824584C8099A63025A3C3'; source = 'https://www.python.org/downloads/release/python-31210/' }
    [pscustomobject]@{ name = 'spotapi-2.1.3-py3-none-any.whl'; version = '2.1.3'; sha256 = 'B745A94DA3A7F92D532F4D022DCF55859E9DBB1CF4EB47203FEA84088320CB3D'; source = 'https://pypi.org/project/spotapi/2.1.3/#files' }
    [pscustomobject]@{ name = 'wreq-0.12.3-cp311-abi3-win_amd64.whl'; version = '0.12.3'; sha256 = 'BE7AF965FB535B974277A03F1E01ECBE74570860E51475EFD7546CE7068332AC'; source = 'https://pypi.org/project/wreq/0.12.3/#files' }
    [pscustomobject]@{ name = 'msvcp140.dll'; version = '14.44.35211.0'; sha256 = '0F885B509A685D2BBFA652FED26B5FB31D88FBDAB0A978C641D1C7B8AA460AA9'; source = 'Visual Studio Build Tools VC143 x64 CRT redist 14.44.35112' }
)
foreach ($inputFile in $inputs) {
    $path = Join-Path $runtime $inputFile.name
    if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "Supply the pinned $($inputFile.name) under $runtime." }
    if ((Get-FileHash -LiteralPath $path).Hash -ne $inputFile.sha256) { throw "Checksum mismatch for $path." }
}

Add-Type -AssemblyName System.IO.Compression.FileSystem
$stage = $outputPath + '.staging-' + [guid]::NewGuid().ToString('N')
New-Item -ItemType Directory -Path $stage -Force | Out-Null
try {
    [IO.Compression.ZipFile]::ExtractToDirectory((Join-Path $runtime $inputs[0].name), $stage)
    $packages = Join-Path $stage 'packages'
    foreach ($wheel in $inputs | Where-Object { $_.name.EndsWith('.whl') }) {
        # Keep each wheel's dist-info metadata, notices and SBOM with the installed modules.
        [IO.Compression.ZipFile]::ExtractToDirectory((Join-Path $runtime $wheel.name), $packages)
    }
    Copy-Item -LiteralPath (Join-Path $runtime 'msvcp140.dll'), (Join-Path $PSScriptRoot 'spotify_playlist_reader.py') -Destination $stage
    Add-Content -LiteralPath (Join-Path $stage 'python312._pth') -Encoding ASCII -Value 'packages'
    $inputs | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $stage 'runtime.json') -Encoding UTF8
    [IO.Directory]::Move($stage, $outputPath)
} finally {
    $remainingStage = Resolve-Path -LiteralPath $stage -ErrorAction SilentlyContinue
    if ($remainingStage -and $remainingStage.Path -eq $stage) {
        [IO.Directory]::Delete($remainingStage.Path, $true)
    }
}
Write-Output "Staged Windows x64 Spotify developer trial runtime at $outputPath"
