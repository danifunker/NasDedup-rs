#
# To run it: right-click the file and choose "Run with PowerShell".
# To see what it would do and change nothing, run it with -CheckOnly.
#
# Before each file goes, this checks that the file is unchanged and that the copy that stays is
# still there. A file goes to the Recycle Bin. What does not pass is left alone.
param([switch]$CheckOnly, [switch]$Yes)
$ErrorActionPreference = 'Stop'

$files = @(
#FILES#
)

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class NasDedupBin {
  // Windows leaves no gaps between these in a 32-bit program, and does in a 64-bit one.
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  struct Wide {
    public IntPtr Window; public uint What;
    [MarshalAs(UnmanagedType.LPWStr)] public string From;
    [MarshalAs(UnmanagedType.LPWStr)] public string To;
    public ushort Flags; public int Aborted; public IntPtr Names;
    [MarshalAs(UnmanagedType.LPWStr)] public string Title;
  }
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode, Pack = 1)]
  struct Narrow {
    public IntPtr Window; public uint What;
    [MarshalAs(UnmanagedType.LPWStr)] public string From;
    [MarshalAs(UnmanagedType.LPWStr)] public string To;
    public ushort Flags; public int Aborted; public IntPtr Names;
    [MarshalAs(UnmanagedType.LPWStr)] public string Title;
  }
  [DllImport("shell32.dll", CharSet = CharSet.Unicode, EntryPoint = "SHFileOperationW")]
  static extern int DoWide(ref Wide o);
  [DllImport("shell32.dll", CharSet = CharSet.Unicode, EntryPoint = "SHFileOperationW")]
  static extern int DoNarrow(ref Narrow o);
  // To the bin, with a question only for what the bin cannot keep.
  const ushort How = 0x40 | 0x10 | 0x4000 | 0x4;
  public static bool Take(string path) {
    if (IntPtr.Size == 8) {
      var w = new Wide();
      w.What = 3; w.From = path + "\0"; w.Flags = How;
      return DoWide(ref w) == 0 && w.Aborted == 0;
    }
    var n = new Narrow();
    n.What = 3; n.From = path + "\0"; n.Flags = How;
    return DoNarrow(ref n) == 0 && n.Aborted == 0;
  }
}
'@

function Move-ToBin($path) { [NasDedupBin]::Take($path) }

# Not Get-FileHash: a PowerShell started from another version may not find it.
function Get-Sha256($path) {
  $sha = [Security.Cryptography.SHA256]::Create()
  $file = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite, Delete')
  try { [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-', '') }
  finally { $file.Dispose(); $sha.Dispose() }
}

# Why a file has to stay, or nothing.
function Get-Obstacle($f) {
  if (-not (Test-Path -LiteralPath $f.Path -PathType Leaf)) { return 'it is not there any more' }
  $drive = [IO.Path]::GetPathRoot($f.Path)
  if ($drive.StartsWith('\\') -or ([IO.DriveInfo]$drive).DriveType -ne 'Fixed') {
    return 'its drive has no Recycle Bin'
  }
  if ($f.Path -eq $f.Stays) { return 'it is the copy that stays' }
  if (-not (Test-Path -LiteralPath $f.Stays -PathType Leaf)) {
    return "the copy that stays cannot be found: $($f.Stays)"
  }
  $stays = Get-Item -LiteralPath $f.Stays -Force
  if ($stays.Length -ne $f.Size) { return "the copy that stays has changed: $($f.Stays)" }
  # Two seconds, since some file systems keep no finer times.
  if ($null -ne $f.StaysTime -and [Math]::Abs($stays.LastWriteTimeUtc.ToFileTimeUtc() - $f.StaysTime) -gt 20000000) {
    return "the copy that stays has another date: $($f.Stays)"
  }
  if ((Get-Item -LiteralPath $f.Path -Force).Length -ne $f.Size) { return 'it has changed' }
  if ((Get-Sha256 $f.Path) -ne $f.Sha256) { return 'it has changed' }
  if ($f.StaysHere -and (Get-Sha256 $f.Stays) -ne $f.Sha256) {
    return "the copy that stays has changed: $($f.Stays)"
  }
}

$bytes = 0
foreach ($f in $files) { $bytes += $f.Size }
Write-Host ('{0} files, {1:N1} MB, are to go to the Recycle Bin.' -f $files.Count, ($bytes / 1MB))
if (-not $CheckOnly -and -not $Yes) {
  if ((Read-Host 'Type YES to go on') -cne 'YES') { Write-Host 'Nothing was changed.'; exit 0 }
}
$done = 0; $left = 0
foreach ($f in $files) {
  try { $why = Get-Obstacle $f } catch { $why = $_.Exception.Message }
  if (-not $why -and -not $CheckOnly) {
    try { if (-not (Move-ToBin $f.Path) -or (Test-Path -LiteralPath $f.Path)) { $why = 'Windows did not move it' } }
    catch { $why = $_.Exception.Message }
  }
  if ($why) { $left++; Write-Host "Left: $($f.Path) - $why" }
  else { $done++; Write-Host "OK: $($f.Path)" }
}
if ($CheckOnly) { Write-Host "$done can go, $left would be left. Nothing was changed." }
else { Write-Host "$done removed, $left left." }
if (-not $Yes -and -not $CheckOnly) { [void](Read-Host 'Press Enter to close') }
