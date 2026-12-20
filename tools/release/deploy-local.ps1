# Builds bluearchive-rio locally in release mode and safely replaces the installed Windows
# executable (%LOCALAPPDATA%\Programs\bluearchive-rio\bluearchive-rio.exe by default).
# If an instance from that exact install path is running, asks its window to close first so
# SQLite and settings flush cleanly, replaces the binary via .new/.old staging with rollback
# on failure, relaunches it explicitly on WinSta0\Default reparented under explorer.exe
# (avoiding isolated runner desktops and caller Job Objects), and verifies a visible window
# appears on WinSta0\Default (windows-link detects the new window automatically via SHELLHOOK).
param(
  [string]$InstallPath = (Join-Path $env:LOCALAPPDATA 'Programs\bluearchive-rio\bluearchive-rio.exe'),
  [switch]$SkipBuild,
  [switch]$NoStart,
  [switch]$AlwaysStart
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not ('BluearchiveRioInteractiveLauncher' -as [type])) {
  Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class BluearchiveRioInteractiveLauncher
{
    private const uint CREATE_BREAKAWAY_FROM_JOB = 0x01000000;
    private const uint EXTENDED_STARTUPINFO_PRESENT = 0x00080000;
    private const uint PROCESS_CREATE_PROCESS = 0x0080;
    private const uint DESKTOP_READOBJECTS = 0x0001;
    private const uint DESKTOP_ENUMERATE = 0x0040;
    private const uint WM_CLOSE = 0x0010;
    private const string DEFAULT_DESKTOP = "WinSta0\\Default";
    private static readonly IntPtr PROC_THREAD_ATTRIBUTE_PARENT_PROCESS = (IntPtr)0x00020000;

    private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct STARTUPINFO
    {
        public int cb;
        public string lpReserved;
        public string lpDesktop;
        public string lpTitle;
        public int dwX;
        public int dwY;
        public int dwXSize;
        public int dwYSize;
        public int dwXCountChars;
        public int dwYCountChars;
        public int dwFillAttribute;
        public int dwFlags;
        public short wShowWindow;
        public short cbReserved2;
        public IntPtr lpReserved2;
        public IntPtr hStdInput;
        public IntPtr hStdOutput;
        public IntPtr hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct STARTUPINFOEX
    {
        public STARTUPINFO StartupInfo;
        public IntPtr lpAttributeList;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct PROCESS_INFORMATION
    {
        public IntPtr hProcess;
        public IntPtr hThread;
        public int dwProcessId;
        public int dwThreadId;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr OpenProcess(uint dwDesiredAccess, bool bInheritHandle, int dwProcessId);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr hObject);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool InitializeProcThreadAttributeList(
        IntPtr lpAttributeList, int dwAttributeCount, int dwFlags, ref IntPtr lpSize);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool UpdateProcThreadAttribute(
        IntPtr lpAttributeList, uint dwFlags, IntPtr Attribute, IntPtr lpValue,
        IntPtr cbSize, IntPtr lpPreviousValue, IntPtr lpReturnSize);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern void DeleteProcThreadAttributeList(IntPtr lpAttributeList);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool CreateProcessW(
        string lpApplicationName,
        string lpCommandLine,
        IntPtr lpProcessAttributes,
        IntPtr lpThreadAttributes,
        bool bInheritHandles,
        uint dwCreationFlags,
        IntPtr lpEnvironment,
        string lpCurrentDirectory,
        ref STARTUPINFOEX lpStartupInfo,
        out PROCESS_INFORMATION lpProcessInformation);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool CreateProcessW(
        string lpApplicationName,
        string lpCommandLine,
        IntPtr lpProcessAttributes,
        IntPtr lpThreadAttributes,
        bool bInheritHandles,
        uint dwCreationFlags,
        IntPtr lpEnvironment,
        string lpCurrentDirectory,
        ref STARTUPINFO lpStartupInfo,
        out PROCESS_INFORMATION lpProcessInformation);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr OpenDesktop(string lpszDesktop, uint dwFlags, bool fInherit, uint dwDesiredAccess);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool CloseDesktop(IntPtr hDesktop);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool EnumDesktopWindows(IntPtr hDesktop, EnumWindowsProc lpfn, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr hWnd);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool PostMessageW(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);

    public static int Launch(string exePath, string workingDir, int parentPid)
    {
        string cmdLine = "\"" + exePath + "\"";
        if (parentPid > 0)
        {
            int pid = TryLaunchWithParent(exePath, cmdLine, workingDir, parentPid);
            if (pid > 0)
            {
                return pid;
            }
        }
        int breakawayPid = TryLaunchSimple(exePath, cmdLine, workingDir, CREATE_BREAKAWAY_FROM_JOB);
        if (breakawayPid > 0)
        {
            return breakawayPid;
        }
        int fallbackPid = TryLaunchSimple(exePath, cmdLine, workingDir, 0);
        if (fallbackPid > 0)
        {
            return fallbackPid;
        }
        throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateProcessW failed for " + exePath);
    }

    public static long FindVisibleWindowOnDefaultDesktop(int[] pids)
    {
        HashSet<uint> targetPids = BuildPidSet(pids);
        if (targetPids.Count == 0)
        {
            return 0;
        }
        IntPtr hDesk = OpenDesktop("Default", 0, false, DESKTOP_READOBJECTS | DESKTOP_ENUMERATE);
        if (hDesk == IntPtr.Zero)
        {
            return 0;
        }
        long found = 0;
        try
        {
            EnumDesktopWindows(hDesk, (hWnd, lParam) =>
            {
                uint pid;
                GetWindowThreadProcessId(hWnd, out pid);
                if (targetPids.Contains(pid) && IsWindowVisible(hWnd))
                {
                    found = hWnd.ToInt64();
                    return false;
                }
                return true;
            }, IntPtr.Zero);
        }
        finally
        {
            CloseDesktop(hDesk);
        }
        return found;
    }

    public static int PostCloseToDefaultDesktopWindows(int[] pids)
    {
        HashSet<uint> targetPids = BuildPidSet(pids);
        if (targetPids.Count == 0)
        {
            return 0;
        }
        IntPtr hDesk = OpenDesktop("Default", 0, false, DESKTOP_READOBJECTS | DESKTOP_ENUMERATE);
        if (hDesk == IntPtr.Zero)
        {
            return 0;
        }
        int posted = 0;
        try
        {
            EnumDesktopWindows(hDesk, (hWnd, lParam) =>
            {
                uint pid;
                GetWindowThreadProcessId(hWnd, out pid);
                if (targetPids.Contains(pid) && IsWindowVisible(hWnd))
                {
                    if (PostMessageW(hWnd, WM_CLOSE, IntPtr.Zero, IntPtr.Zero))
                    {
                        posted++;
                    }
                }
                return true;
            }, IntPtr.Zero);
        }
        finally
        {
            CloseDesktop(hDesk);
        }
        return posted;
    }

    private static HashSet<uint> BuildPidSet(int[] pids)
    {
        HashSet<uint> set = new HashSet<uint>();
        if (pids == null)
        {
            return set;
        }
        foreach (int p in pids)
        {
            if (p > 0)
            {
                set.Add((uint)p);
            }
        }
        return set;
    }

    private static int TryLaunchWithParent(string exePath, string cmdLine, string workingDir, int parentPid)
    {
        IntPtr parentHandle = OpenProcess(PROCESS_CREATE_PROCESS, false, parentPid);
        if (parentHandle == IntPtr.Zero)
        {
            return 0;
        }
        IntPtr attrList = IntPtr.Zero;
        IntPtr parentHandlePtr = IntPtr.Zero;
        bool listInitialized = false;
        try
        {
            IntPtr size = IntPtr.Zero;
            InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref size);
            if (size == IntPtr.Zero)
            {
                return 0;
            }
            attrList = Marshal.AllocHGlobal(size);
            if (!InitializeProcThreadAttributeList(attrList, 1, 0, ref size))
            {
                return 0;
            }
            listInitialized = true;
            parentHandlePtr = Marshal.AllocHGlobal(IntPtr.Size);
            Marshal.WriteIntPtr(parentHandlePtr, parentHandle);
            if (!UpdateProcThreadAttribute(
                attrList,
                0,
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS,
                parentHandlePtr,
                (IntPtr)IntPtr.Size,
                IntPtr.Zero,
                IntPtr.Zero))
            {
                return 0;
            }

            STARTUPINFOEX si = new STARTUPINFOEX();
            si.StartupInfo.cb = Marshal.SizeOf(typeof(STARTUPINFOEX));
            si.StartupInfo.lpDesktop = DEFAULT_DESKTOP;
            si.lpAttributeList = attrList;
            PROCESS_INFORMATION pi;
            uint flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_BREAKAWAY_FROM_JOB;
            bool ok = CreateProcessW(exePath, cmdLine, IntPtr.Zero, IntPtr.Zero, false, flags, IntPtr.Zero, workingDir, ref si, out pi);
            if (!ok)
            {
                flags = EXTENDED_STARTUPINFO_PRESENT;
                ok = CreateProcessW(exePath, cmdLine, IntPtr.Zero, IntPtr.Zero, false, flags, IntPtr.Zero, workingDir, ref si, out pi);
            }
            if (!ok)
            {
                return 0;
            }
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            return pi.dwProcessId;
        }
        finally
        {
            if (listInitialized)
            {
                DeleteProcThreadAttributeList(attrList);
            }
            if (parentHandlePtr != IntPtr.Zero)
            {
                Marshal.FreeHGlobal(parentHandlePtr);
            }
            if (attrList != IntPtr.Zero)
            {
                Marshal.FreeHGlobal(attrList);
            }
            CloseHandle(parentHandle);
        }
    }

    private static int TryLaunchSimple(string exePath, string cmdLine, string workingDir, uint flags)
    {
        STARTUPINFO si = new STARTUPINFO();
        si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
        si.lpDesktop = DEFAULT_DESKTOP;
        PROCESS_INFORMATION pi;
        if (!CreateProcessW(exePath, cmdLine, IntPtr.Zero, IntPtr.Zero, false, flags, IntPtr.Zero, workingDir, ref si, out pi))
        {
            return 0;
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        return pi.dwProcessId;
    }
}
'@
}

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

$manifest = [IO.File]::ReadAllText((Join-Path $root 'Cargo.toml'))
$verMatch = [regex]::Match($manifest, '\[package\]\r?\nname = "bluearchive-rio"\r?\nversion = "([0-9.]+)"')
if (-not $verMatch.Success) { throw "Cargo.toml names no version of bluearchive-rio" }
$version = $verMatch.Groups[1].Value

if (-not $SkipBuild) {
  Push-Location $root
  try {
    & cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release --locked failed (exit $LASTEXITCODE)" }
  } finally {
    Pop-Location
  }
}

$built = Join-Path $root 'target\release\bluearchive-rio.exe'
if (-not (Test-Path -LiteralPath $built)) {
  throw "Release binary not found: $built"
}

$installFull = [IO.Path]::GetFullPath($InstallPath)
$installDir = Split-Path -Parent $installFull
if (-not (Test-Path -LiteralPath $installDir)) {
  New-Item -ItemType Directory -Path $installDir -Force | Out-Null
}

function Get-InstalledRioProcesses([string]$TargetFull) {
  @(Get-CimInstance Win32_Process -Filter "Name = 'bluearchive-rio.exe'" | Where-Object {
    $_.ExecutablePath -and ([IO.Path]::GetFullPath($_.ExecutablePath) -ieq $TargetFull)
  })
}

function Wait-ForInstalledRioProcesses {
  param(
    [Parameter(Mandatory = $true)][string]$TargetFull,
    [int]$TimeoutSeconds = 10
  )
  $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
  while ((Get-Date) -lt $deadline) {
    $procs = @(Get-InstalledRioProcesses $TargetFull)
    if ($procs.Count -gt 0) {
      return $procs
    }
    Start-Sleep -Milliseconds 250
  }
  return @()
}

function Wait-ForDefaultDesktopWindow {
  param(
    [Parameter(Mandatory = $true)][int[]]$ProcessIds,
    [int]$TimeoutSeconds = 10
  )
  $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
  while ((Get-Date) -lt $deadline) {
    $hwnd = [BluearchiveRioInteractiveLauncher]::FindVisibleWindowOnDefaultDesktop($ProcessIds)
    if ($hwnd -ne 0) {
      return $hwnd
    }
    Start-Sleep -Milliseconds 250
  }
  return [long]0
}

function Start-InteractiveRio {
  param([Parameter(Mandatory = $true)][string]$ExePath)

  # Explicitly target WinSta0\Default and reparent under the current session's explorer.exe
  # so the window renders on the real interactive desktop (not an isolated runner desktop)
  # and does not inherit the caller's Job Object.
  $workingDir = Split-Path -Parent $ExePath
  $currentSession = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
  $explorer = @(Get-Process -Name 'explorer' -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $currentSession }) | Select-Object -First 1
  $parentPid = if ($null -ne $explorer) { [int]$explorer.Id } else { 0 }
  $launchedPid = [BluearchiveRioInteractiveLauncher]::Launch($ExePath, $workingDir, $parentPid)
  return [pscustomobject]@{
    Pid = $launchedPid
    Mode = "interactive-default-desktop(pid=$launchedPid, parent=$parentPid)"
  }
}

function Remove-FileWithRetry {
  param(
    [Parameter(Mandatory = $true)][string]$Path,
    [int]$Retries = 20,
    [switch]$ThrowOnFailure
  )
  if (-not (Test-Path -LiteralPath $Path)) {
    return $true
  }
  for ($i = 0; $i -lt $Retries; $i++) {
    try {
      Remove-Item -LiteralPath $Path -Force -ErrorAction Stop
      return $true
    } catch {
      Start-Sleep -Milliseconds 250
    }
  }
  if ($ThrowOnFailure) {
    throw "Could not remove $Path"
  }
  return $false
}

function Stop-InstalledRioProcesses {
  param([Parameter(Mandatory = $true)][string]$TargetFull)

  $running = @(Get-InstalledRioProcesses $TargetFull)
  if ($running.Count -eq 0) {
    return
  }

  $runningIds = @($running | ForEach-Object { [int]$_.ProcessId })
  foreach ($pidValue in $runningIds) {
    $proc = Get-Process -Id $pidValue -ErrorAction SilentlyContinue
    if ($null -ne $proc) {
      $null = $proc.CloseMainWindow()
    }
  }
  $null = [BluearchiveRioInteractiveLauncher]::PostCloseToDefaultDesktopWindows($runningIds)

  $deadline = (Get-Date).AddSeconds(5)
  while ((Get-Date) -lt $deadline) {
    if (@(Get-InstalledRioProcesses $TargetFull).Count -eq 0) { return }
    Start-Sleep -Milliseconds 200
  }

  $remaining = @(Get-InstalledRioProcesses $TargetFull)
  foreach ($procInfo in $remaining) {
    Stop-Process -Id $procInfo.ProcessId -Force -ErrorAction SilentlyContinue
  }
  $deadline = (Get-Date).AddSeconds(5)
  while ((Get-Date) -lt $deadline) {
    if (@(Get-InstalledRioProcesses $TargetFull).Count -eq 0) { return }
    Start-Sleep -Milliseconds 200
  }
  if (@(Get-InstalledRioProcesses $TargetFull).Count -gt 0) {
    throw "Could not stop running bluearchive-rio.exe at $TargetFull"
  }
}

$running = @(Get-InstalledRioProcesses $installFull)
$wasRunning = ($running.Count -gt 0)

if ($wasRunning) {
  Stop-InstalledRioProcesses -TargetFull $installFull
}

$staged = [IO.Path]::ChangeExtension($installFull, '.new')
$backup = [IO.Path]::ChangeExtension($installFull, '.old')

Copy-Item -LiteralPath $built -Destination $staged -Force
$null = Remove-FileWithRetry -Path $backup

$movedOld = $false
if (Test-Path -LiteralPath $installFull) {
  Move-Item -LiteralPath $installFull -Destination $backup -Force
  $movedOld = $true
}

try {
  Move-Item -LiteralPath $staged -Destination $installFull -Force
} catch {
  if ($movedOld -and (Test-Path -LiteralPath $backup) -and (-not (Test-Path -LiteralPath $installFull))) {
    try { Move-Item -LiteralPath $backup -Destination $installFull -Force } catch {}
  }
  $null = Remove-FileWithRetry -Path $staged
  throw
}

$started = $false
$launchSummary = ''
if ((-not $NoStart) -and ($wasRunning -or $AlwaysStart)) {
  $launch = Start-InteractiveRio -ExePath $installFull
  $startedProcs = @(Wait-ForInstalledRioProcesses -TargetFull $installFull -TimeoutSeconds 10)
  if ($startedProcs.Count -eq 0) {
    if ($movedOld -and (Test-Path -LiteralPath $backup)) {
      $null = Remove-FileWithRetry -Path $installFull -ThrowOnFailure
      Move-Item -LiteralPath $backup -Destination $installFull -Force
      $null = Start-InteractiveRio -ExePath $installFull
    }
    throw "New bluearchive-rio process did not start; rolled back to previous executable."
  }

  $startedIds = @($startedProcs | ForEach-Object { [int]$_.ProcessId })
  $visibleHwnd = Wait-ForDefaultDesktopWindow -ProcessIds $startedIds -TimeoutSeconds 10
  if ($visibleHwnd -eq 0) {
    throw ("bluearchive-rio started ({0}, PID: {1}) but no visible window was detected on WinSta0\Default within 10s" -f $launch.Mode, ($startedIds -join ', '))
  }

  $started = $true
  $hwndHex = ('0x{0:X}' -f $visibleHwnd)
  $launchSummary = (", {0}, PID: {1}, WinSta0\Default HWND: {2}" -f $launch.Mode, ($startedIds -join ', '), $hwndHex)
}

$null = Remove-FileWithRetry -Path $backup

$hash = (Get-FileHash -LiteralPath $installFull -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Output ("deployed bluearchive-rio v{0} -> {1} (sha256: {2}, restarted: {3}{4})" -f $version, $installFull, $hash, $started, $launchSummary)
