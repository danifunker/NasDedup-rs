#
# To run it: right-click the file and choose "Run with PowerShell".
#   -CheckOnly      shows what it would do and changes nothing
#   -Yes            does not ask before it begins
#   -DeleteForGood  also deletes where there is no recycle bin
#   -ReadBoth       also reads copies that stay on another computer in full
#
# Before each file goes, this checks that it is unchanged and that what stays is still there.
# Files go to the Recycle Bin, and on a NAS to the recycle bin of the share. What does not pass,
# or fails, is left alone and the rest goes on. A log is written beside this script.
param([switch]$CheckOnly, [switch]$Yes, [switch]$DeleteForGood, [switch]$ReadBoth)
$ErrorActionPreference = 'Stop'
if ('#FORGOOD#' -eq 'yes') { $DeleteForGood = $true }

$files = @(
#FILES#
)

#BIN#

# Not Get-FileHash: a PowerShell started from another version may not find it.
function Get-Sha256($path) {
  $sha = [Security.Cryptography.SHA256]::Create()
  $file = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite, Delete')
  try { [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-', '') }
  finally { $file.Dispose(); $sha.Dispose() }
}

# Two seconds, since some file systems keep no finer times.
function Test-Time($path, $time) {
  $null -eq $time -or [Math]::Abs((Get-Item -LiteralPath $path -Force).LastWriteTimeUtc.ToFileTimeUtc() - $time) -le 20000000
}

# Why a file has to stay, or nothing.
function Get-Obstacle($f) {
  if ($f.What -eq 'folder') {
    if (-not (Test-Path -LiteralPath $f.Path -PathType Container)) { return 'it is not there any more' }
    if ((Get-Item -LiteralPath $f.Path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { return 'it is a link' }
    return [NasDedupBin]::Look($f.Path, $f.Time, $true)
  }
  if (-not (Test-Path -LiteralPath $f.Path -PathType Leaf)) { return 'it is not there any more' }
  $own = Get-Item -LiteralPath $f.Path -Force
  if ($own.Attributes -band [IO.FileAttributes]::ReparsePoint) { return 'it is a link' }
  if ($f.What -ne 'file') {
    if (-not (Test-Path -LiteralPath $f.Stays -PathType Leaf)) {
      return "the one that stays cannot be found: $($f.Stays)"
    }
    if ($f.Path -eq $f.Stays -or [NasDedupBin]::Same($f.Path, $f.Stays)) { return 'it is the one that stays' }
    if ((Get-Item -LiteralPath $f.Stays -Force).Length -ne $f.StaysSize) { return "the one that stays has changed: $($f.Stays)" }
    if (-not (Test-Time $f.Stays $f.StaysTime)) { return "the one that stays has another date: $($f.Stays)" }
  }
  if ($own.Length -ne $f.Size) { return 'it has changed' }
  if ($f.Sha256) { if ((Get-Sha256 $f.Path) -ne $f.Sha256) { return 'it has changed' } }
  elseif (-not (Test-Time $f.Path $f.Time)) { return 'it has changed' }
  if ($f.What -ne 'file' -and ($f.StaysHere -or $ReadBoth) -and (Get-Sha256 $f.Stays) -ne $f.StaysSha256) {
    return "the one that stays has changed: $($f.Stays)"
  }
}

$log = $null
foreach ($folder in @($PSScriptRoot, [IO.Path]::GetTempPath())) {
  if (-not $folder) { continue }
  $try = Join-Path $folder ('cleanup-{0:yyyyMMdd-HHmmss}.log' -f (Get-Date))
  try { [IO.File]::AppendAllText($try, ''); $log = $try; break } catch { }
}
function Write-Both($text) {
  Write-Host $text
  if ($log) { try { [IO.File]::AppendAllText($log, "$text`r`n") } catch { } }
}

$bytes = 0
foreach ($f in $files) { $bytes += $f.Size }
Write-Both ('{0} to be removed, {1:N1} MB. {2:yyyy-MM-dd HH:mm:ss}' -f $files.Count, ($bytes / 1MB), (Get-Date))
if ($log) { Write-Host "Log: $log" }
if (-not $CheckOnly -and -not $Yes) {
  if ((Read-Host 'Type YES to go on') -cne 'YES') { Write-Both 'Nothing was changed.'; exit 0 }
}
$done = 0; $left = 0; $freed = 0
foreach ($f in $files) {
  try {
    $why = Get-Obstacle $f
    if (-not $why -and -not $CheckOnly) { $why = Remove-It $f.Path $DeleteForGood }
  } catch { $why = "error: $($_.Exception.Message)" }
  if ($why) { $left++; Write-Both "Left: $($f.Path) - $why" }
  else { $done++; $freed += $f.Size; Write-Both "OK: $($f.Path)" }
}
if ($CheckOnly) { Write-Both "$done can go, $left would be left. Nothing was changed." }
else { Write-Both ('{0} removed, {1} left. {2:N1} MB. {3:yyyy-MM-dd HH:mm:ss}' -f $done, $left, ($freed / 1MB), (Get-Date)) }
if (-not $Yes -and -not $CheckOnly) { [void](Read-Host 'Press Enter to close') }
