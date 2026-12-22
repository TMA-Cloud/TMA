# Install, update and remove TMA Cloud with a built installer, checking what each leaves behind.
#
#   packaging/windows/test.ps1 -Installer <setup.exe> [-Previous <older setup.exe>]
#
# It replaces and then removes the app of that name, so for "TMA Cloud" itself it runs only on a
# CI machine. Elsewhere build the installer with /DPRODUCT and /DPROGRAM of its own and pass both.
param(
  [Parameter(Mandatory)] [string] $Installer,
  [string] $Previous,
  [string] $Product = 'TMA Cloud',
  [string] $Program = 'tma-cloud.exe'
)
$ErrorActionPreference = 'Stop'
if ($Product -eq 'TMA Cloud' -and $env:CI -ne 'true') { throw 'This would remove the TMA Cloud installed here.' }

$folder = "$env:LOCALAPPDATA\$Product"
$key = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$Product"
$start = "$([Environment]::GetFolderPath('Programs'))\$Product.lnk"
$desktop = "$([Environment]::GetFolderPath('DesktopDirectory'))\$Product.lnk"
$process = [IO.Path]::GetFileNameWithoutExtension($Program)

function Assert-That([string] $what, [bool] $ok) {
  if (-not $ok) { throw "FAILED: $what" }
  Write-Host "ok: $what"
}
function Invoke-Setup([string] $file, [string] $options) {
  $setup = Start-Process $file $options -PassThru
  # -Wait would also wait for the app that /R starts.
  if (-not $setup.WaitForExit(120000)) { throw "$file $options did not finish" }
  Assert-That "$([IO.Path]::GetFileName($file)) $options succeeds" ($setup.ExitCode -eq 0)
}
function Wait-Until([scriptblock] $check) {
  foreach ($i in 1..60) { if (& $check) { return $true }; Start-Sleep -Milliseconds 500 }
  return $false
}

if ($Previous) {
  Invoke-Setup $Previous '/S'
  Assert-That 'the older version is installed' (Test-Path "$folder\$Program")
  Remove-Item $desktop -ErrorAction SilentlyContinue
} else {
  Invoke-Setup $Installer '/S'
  Assert-That 'a first install adds the desktop shortcut' (Test-Path $desktop)
  Remove-Item $desktop
}

Start-Process "$folder\$Program"
Assert-That 'the app runs before the update' (Wait-Until { Get-Process $process -ErrorAction SilentlyContinue })
$before = (Get-Process $process).Id
Invoke-Setup $Installer '/S /R'
Assert-That 'the update closed the app and started the new one' (Wait-Until {
    $now = (Get-Process $process -ErrorAction SilentlyContinue).Id
    $now -and -not ($now | Where-Object { $_ -in $before })
  })
$version = (Get-Item $Installer).VersionInfo.ProductVersion.Trim()
$entry = Get-ItemProperty $key
Assert-That "Windows lists version $version" ($entry.DisplayVersion -eq $version)
Assert-That 'the folder is remembered' ((Get-ItemProperty "HKCU:\Software\TMA Cloud\$Product").'(default)' -eq $folder)
Assert-That 'the Start menu entry is there' (Test-Path $start)
Assert-That 'the update leaves a deleted desktop shortcut deleted' (-not (Test-Path $desktop))

Invoke-Setup "$folder\uninstall.exe" '/S'
# The uninstaller hands over to a copy of itself, so its own exit says nothing yet.
Assert-That 'uninstalling removes the app' (Wait-Until { -not (Test-Path "$folder\$Program") -and -not (Test-Path $key) })
Assert-That 'and its folder, unless it holds data' (Wait-Until { -not (Test-Path "$folder\uninstall.exe") })
Assert-That 'and its Start menu entry' (-not (Test-Path $start))
Assert-That 'and nothing of it still runs' (-not (Get-Process $process -ErrorAction SilentlyContinue))
Write-Host 'Windows installer: all passed'
