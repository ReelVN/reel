param(
    [Parameter(Mandatory)] [string] $BinaryDirectory,
    [Parameter(Mandatory)] [string] $Archive
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$archivePath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Archive)
$destination = Split-Path -Parent $archivePath
$stage = Join-Path $destination ('stage-' + [Guid]::NewGuid().ToString('N'))
$bin = New-Item -ItemType Directory -Force -Path (Join-Path $stage 'bin')
$suffix = if ($IsWindows) { '.exe' } else { '' }

$executables = @("reel$suffix", "reel-lsp$suffix", "reel-game$suffix")
$runtimes = @(
    'runtimes/web/preview.js'
    'runtimes/web/reel_web.js'
    'runtimes/web/reel_web_bg.wasm'
    'runtimes/android/arm64-v8a/libreel_android.so'
)

try {
    foreach ($name in ($executables + $runtimes)) {
        $source = Get-Item -LiteralPath (Join-Path $BinaryDirectory $name)
        if ($source.PSIsContainer -or $source.LinkType -eq 'SymbolicLink' -or $source.Length -eq 0) {
            throw "Expected a nonempty regular file at $($source.FullName)."
        }
        $target = Join-Path $bin.FullName $name
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
        Copy-Item -LiteralPath $source.FullName -Destination $target
    }

    if ($IsWindows) {
        Compress-Archive -LiteralPath $bin.FullName -DestinationPath $archivePath -Force
    } else {
        $tools = foreach ($name in $executables) { Join-Path $bin.FullName $name }
        chmod 755 $tools
        tar -czf $archivePath -C $stage bin
    }
} finally {
    $resolved = (Resolve-Path -LiteralPath $stage).Path
    if ((Split-Path -Parent $resolved) -eq $destination) {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
