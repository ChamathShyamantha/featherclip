<#
Builds the Microsoft Store package (an .msix) from a release build.

    .\store\build.ps1 -Identity "12345Name.Featherclip" -Publisher "CN=ABCDEF12-..." -PublisherName "Your name"

Identity, Publisher and PublisherName must be copied exactly from Partner
Center: Product management > Product identity. Without them the script makes
a test package you can install on this PC but not upload.

The Store signs the package itself, so nothing here needs a certificate.
Needs the Windows SDK (makeappx.exe and makepri.exe).
#>
param(
    [string]$Identity = "Featherclip.Dev",
    [string]$Publisher = "CN=Featherclip Dev",
    [string]$PublisherName = "Featherclip Dev",
    [string]$DisplayName = "Featherclip",
    [string]$Exe = "",
    [string]$Out = ""
)
$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
if (-not $Exe) { $Exe = Join-Path $root "target\release\featherclip.exe" }
if (-not $Out) { $Out = Join-Path $root "target\store" }
if (-not (Test-Path $Exe)) { throw "Build the app first (cargo build --release). Not found: $Exe" }

# The newest SDK that has both tools.
$kits = Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"
$sdk = Get-ChildItem $kits -Directory -ErrorAction SilentlyContinue |
    Where-Object { (Test-Path (Join-Path $_.FullName "x64\makeappx.exe")) -and (Test-Path (Join-Path $_.FullName "x64\makepri.exe")) } |
    Sort-Object Name -Descending | Select-Object -First 1
if (-not $sdk) { throw "The Windows SDK was not found under $kits" }
$makeappx = Join-Path $sdk.FullName "x64\makeappx.exe"
$makepri = Join-Path $sdk.FullName "x64\makepri.exe"

# Store versions have four parts and the last must be 0.
$cargo = Get-Content (Join-Path $root "Cargo.toml") -Raw
if ($cargo -notmatch '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"') { throw "No version in Cargo.toml" }
$version = $Matches[1] + ".0"

$layout = Join-Path $Out "layout"
if (Test-Path $layout) { Remove-Item $layout -Recurse -Force }
New-Item -ItemType Directory -Force (Join-Path $layout "Assets") | Out-Null
Copy-Item $Exe (Join-Path $layout "featherclip.exe")

# The app draws its own icons, so there are no image files to keep in step.
$art = Start-Process -FilePath $Exe -ArgumentList "--store-art", "`"$(Join-Path $layout 'Assets')`"" -Wait -PassThru
if ($art.ExitCode -ne 0) { throw "Drawing the icons failed" }

$manifest = Get-Content (Join-Path $PSScriptRoot "AppxManifest.xml") -Raw
$fill = @{ "@IDENTITY@" = $Identity; "@PUBLISHER@" = $Publisher; "@PUBLISHER_NAME@" = $PublisherName; "@DISPLAY_NAME@" = $DisplayName; "@VERSION@" = $version }
foreach ($key in $fill.Keys) { $manifest = $manifest.Replace($key, [System.Security.SecurityElement]::Escape($fill[$key])) }
[System.IO.File]::WriteAllText((Join-Path $layout "AppxManifest.xml"), $manifest, (New-Object System.Text.UTF8Encoding $false))

# The resource index is what lets Windows pick the right icon size.
$config = Join-Path $Out "priconfig.xml"
& $makepri createconfig /cf $config /dq en-US /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw "makepri createconfig failed" }
# One package, so no splitting into per-scale resource packs.
$xml = (Get-Content $config -Raw) -replace '(?s)<packaging>.*?</packaging>', ''
[System.IO.File]::WriteAllText($config, $xml, (New-Object System.Text.UTF8Encoding $false))
& $makepri new /pr $layout /cf $config /of (Join-Path $layout "resources.pri") /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw "makepri new failed" }

$package = Join-Path $Out "Featherclip_${version}_x64.msix"
& $makeappx pack /d $layout /p $package /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw "makeappx failed (run it by hand to see why): `"$makeappx`" pack /d `"$layout`" /p `"$package`" /o" }

# Pictures for the Store listing, drawn by the app from sample data.
$listing = Join-Path $Out "listing"
$shots = Start-Process -FilePath $Exe -ArgumentList "--ui-shot", "`"$listing`"" -Wait -PassThru
if ($shots.ExitCode -ne 0) { Write-Warning "The listing screenshots could not be drawn" }

"Package:     $package ($([math]::Round((Get-Item $package).Length / 1KB)) KB, version $version)"
"Identity:    $Identity, $Publisher"
"Screenshots: $listing"
if ($Identity -eq "Featherclip.Dev") {
    "This is a test package. To try it on this PC (developer mode must be on):"
    "    Add-AppxPackage -Register `"$(Join-Path $layout 'AppxManifest.xml')`""
}
