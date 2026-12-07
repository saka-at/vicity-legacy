param([string]$Victory, [string]$Build, [string]$Reporter)
if ($env:VICTORY_HOME) { return $env:VICTORY_HOME }
# A comparison runtime can predate data-root. Use a current build from the
# checkout or the reporting binary when one is available.
$candidates = @(
    (Join-Path $PSScriptRoot "..\target\$Build\victory.exe")
    $Reporter
    $Victory
    (Join-Path $PSScriptRoot '..\target\release\victory.exe')
    (Join-Path $PSScriptRoot '..\target\diag\victory.exe')
) | Select-Object -Unique
foreach ($candidate in $candidates) {
    if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
        $encoding = [Console]::OutputEncoding
        try {
            [Console]::OutputEncoding = New-Object Text.UTF8Encoding($false)
            $root = & $candidate data-root
            if ($LASTEXITCODE -eq 0 -and $root) { return $root }
        } finally {
            [Console]::OutputEncoding = $encoding
        }
    }
}
throw 'Build Vicity with the data-root command or set VICTORY_HOME to the shared data folder.'
