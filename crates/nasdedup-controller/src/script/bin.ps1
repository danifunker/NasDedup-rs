Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.IO;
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

  [StructLayout(LayoutKind.Sequential, Pack = 4)]
  struct Info {
    public uint Attributes; public long Created; public long Read; public long Written;
    public uint Volume; public uint SizeHigh; public uint SizeLow; public uint Links;
    public uint IndexHigh; public uint IndexLow;
  }
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern IntPtr CreateFileW(string name, uint access, uint share, IntPtr security, uint how, uint flags, IntPtr like);
  [DllImport("kernel32.dll")] static extern bool GetFileInformationByHandle(IntPtr file, out Info info);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr file);
  static bool Know(string path, out Info info) {
    info = new Info();
    var file = CreateFileW(path, 0, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero);
    if (file == new IntPtr(-1)) return false;
    try { return GetFileInformationByHandle(file, out info); } finally { CloseHandle(file); }
  }
  // One file under two names, such as a drive letter and the share it stands for.
  public static bool Same(string one, string other) {
    Info a, b;
    return Know(one, out a) && Know(other, out b) && a.Volume == b.Volume
      && a.IndexHigh == b.IndexHigh && a.IndexLow == b.IndexLow && (a.IndexHigh | a.IndexLow) != 0;
  }

  // Why a folder has to stay, or null. Never goes into a link.
  public static string Look(string folder, long limit, bool links) {
    var todo = new Stack<string>();
    todo.Push(folder);
    while (todo.Count > 0) {
      foreach (var one in new DirectoryInfo(todo.Pop()).EnumerateFileSystemInfos()) {
        if ((one.Attributes & FileAttributes.ReparsePoint) != 0) {
          if (!links) return "it has a link in it: " + one.FullName;
          continue;
        }
        if ((one.Attributes & FileAttributes.Directory) != 0) { todo.Push(one.FullName); continue; }
        if (limit != 0 && one.LastWriteTimeUtc.ToFileTimeUtc() > limit + 20000000)
          return "something in it changed since: " + one.FullName;
      }
    }
    return null;
  }
}
'@

function Move-ToBin($path) { [NasDedupBin]::Take($path) }

# Take a file or folder away, to where it can be fetched back. Gives why it could not, or nothing.
function Remove-It($path, $forGood) {
  $root = [IO.Path]::GetPathRoot($path)
  if (-not $root.StartsWith('\\')) {
    $kind = ([IO.DriveInfo]$root).DriveType
    if ($kind -eq 'Fixed') {
      if (-not (Move-ToBin $path) -or (Test-Path -LiteralPath $path)) { return 'Windows did not move it' }
      return
    }
    if ($kind -eq 'Network') {
      $letter = Get-PSDrive -Name $root.Substring(0, 1) -ErrorAction SilentlyContinue
      if ($letter -and "$($letter.DisplayRoot)".StartsWith('\\')) { $root = $letter.DisplayRoot }
    }
  }
  # A share of a NAS with a recycle bin moves there what is deleted over the network.
  $kept = $false
  if ($root.StartsWith('\\')) {
    $share = ($root.TrimStart('\') -split '\\')[0..1] -join '\'
    $kept = Test-Path -LiteralPath "\\$share\#recycle"
  }
  if (-not $kept -and -not $forGood) {
    return 'no recycle bin was found there; allow deleting for good if that is what you want'
  }
  if (Test-Path -LiteralPath $path -PathType Container) {
    $why = [NasDedupBin]::Look($path, 0, $false)
    if ($why) { return $why }
    Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction Stop
  } else {
    Remove-Item -LiteralPath $path -Force -ErrorAction Stop
  }
  if (Test-Path -LiteralPath $path) { return 'it is still there' }
}
