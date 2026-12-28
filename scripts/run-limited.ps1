# Runs a program under a hard memory limit and reports its peak use.
#
# Windows refuses any allocation past the limit, so a program that needs more
# fails instead of quietly using what this PC happens to have.
#
# Example:
#   .\scripts\run-limited.ps1 -LimitGB 8 -Exe X:\s2p\target\release\s2p.exe -Arguments ingest,scan.e57,--work,X:\s2p\job1

param(
    [double]$LimitGB = 8,
    [Parameter(Mandatory)] [string]$Exe,
    [Parameter(Mandatory)] [string[]]$Arguments
)

$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class MemoryJob
{
    [StructLayout(LayoutKind.Sequential)]
    struct Basic
    {
        public long PerProcessTime, PerJobTime;
        public uint LimitFlags;
        public UIntPtr MinWorkingSet, MaxWorkingSet;
        public uint ActiveProcesses;
        public UIntPtr Affinity;
        public uint PriorityClass, SchedulingClass;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct Extended
    {
        public Basic Basic;
        public ulong Io0, Io1, Io2, Io3, Io4, Io5;
        public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory;
    }

    const int ExtendedLimitInformation = 9;
    const uint JobMemoryFlag = 0x200, KillOnCloseFlag = 0x2000;

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr CreateJobObject(IntPtr security, string name);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetInformationJobObject(IntPtr job, int kind, ref Extended info, int size);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool QueryInformationJobObject(IntPtr job, int kind, out Extended info, int size, IntPtr used);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);

    public static IntPtr Create(ulong bytes)
    {
        IntPtr job = CreateJobObject(IntPtr.Zero, null);
        if (job == IntPtr.Zero) throw new Win32Exception();
        var info = new Extended();
        info.Basic.LimitFlags = JobMemoryFlag | KillOnCloseFlag;
        info.JobMemory = (UIntPtr)bytes;
        if (!SetInformationJobObject(job, ExtendedLimitInformation, ref info, Marshal.SizeOf(typeof(Extended))))
            throw new Win32Exception();
        return job;
    }

    public static void Add(IntPtr job, IntPtr process)
    {
        if (!AssignProcessToJobObject(job, process)) throw new Win32Exception();
    }

    public static ulong Peak(IntPtr job)
    {
        Extended info;
        if (!QueryInformationJobObject(job, ExtendedLimitInformation, out info, Marshal.SizeOf(typeof(Extended)), IntPtr.Zero))
            throw new Win32Exception();
        return (ulong)info.PeakJobMemory;
    }
}
'@

$job = [MemoryJob]::Create([uint64]($LimitGB * 1GB))
$start = [System.Diagnostics.ProcessStartInfo]::new($Exe)
$start.UseShellExecute = $false
foreach ($a in $Arguments) { $start.ArgumentList.Add($a) }

$clock = [System.Diagnostics.Stopwatch]::StartNew()
$process = [System.Diagnostics.Process]::Start($start)
[MemoryJob]::Add($job, $process.Handle)
# Read while running: Windows drops this figure once the process has ended.
$peakRam = 0
while (-not $process.WaitForExit(250)) {
    $process.Refresh()
    try { $peakRam = [math]::Max($peakRam, $process.PeakWorkingSet64) } catch { }
}
$clock.Stop()

'Exit code {0}; {1:N0} s; peak memory {2:N2} GB reserved, {3:N2} GB in RAM; limit {4} GB' -f `
    $process.ExitCode, $clock.Elapsed.TotalSeconds, ([MemoryJob]::Peak($job) / 1GB), ($peakRam / 1GB), $LimitGB
exit $process.ExitCode
