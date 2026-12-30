# Builds KK for other people, in target/KK.zip. Needs lib/libmpv-2.dll.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
if (-not (Test-Path 'lib/libmpv-2.dll')) { throw 'lib/libmpv-2.dll is missing: take it from the last KK.zip.' }
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $PSScriptRoot 'target' }
$root = (Resolve-Path '../..').Path

# The C library is inside: not every PC has it. The folders of whoever builds are not.
$flags = '-Ctarget-feature=+crt-static', "--remap-path-prefix=$env:USERPROFILE=home", "--remap-path-prefix=$root=kk"
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
$env:CFLAGS = "/d1trimfile:$env:USERPROFILE\" # the same, for the parts in C
$ErrorActionPreference = 'Continue' # cargo speaks on the error output
cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw 'cargo failed' }
$ErrorActionPreference = 'Stop'

$folder = Join-Path $target 'KK'
$zip = Join-Path $target 'KK.zip'
foreach ($old in $folder, $zip) { if (Test-Path $old) { Remove-Item $old -Recurse -Force } }
New-Item -ItemType Directory $folder | Out-Null
Copy-Item (Join-Path $target 'release/kk.exe'), 'lib/libmpv-2.dll', (Join-Path $root 'LICENSE') $folder
Compress-Archive $folder $zip
Get-Item $zip | Select-Object FullName, Length
