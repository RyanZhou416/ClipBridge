using System.Collections.Concurrent;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json.Nodes;

namespace ClipBridge.WindowProbe;

/// <summary>
/// Isolated process supervisor migrated from Argus's tools/window-probe/src/windows.rs:
/// - Creates an offscreen Win32 Desktop (CreateDesktopW, never SwitchDesktop) so the
///   child window is 100% invisible on the user's desktop, never appears on the taskbar,
///   and can never steal foreground focus.
/// - Assigns the child process to a Windows Job Object with KILL_ON_JOB_CLOSE and a
///   commit memory limit (default 2 GiB) before resuming its main thread.
/// - Runs a dedicated capture worker bound to the hidden desktop via SetThreadDesktop
///   so PrintWindow(PW_RENDERFULLCONTENT) captures offscreen frames cleanly.
/// - Runs a 50ms foreground-theft watchdog on the main desktop.
/// </summary>
internal static class HiddenDesktopHost
{
    private const uint DesktopAccess = 0x000F01FF; // GENERIC_ALL / full desktop rights
    private const uint CreateSuspended = 0x00000004;
    private const uint StartfUseShowWindow = 0x00000001;
    private const short SwShowNoActivate = 4;
    private const uint JobObjectExtendedLimitInfoClass = 9;
    private const uint JobLimitProcessMemory = 0x00000100;
    private const uint JobLimitKillOnJobClose = 0x00002000;

    public static async Task<int> RunAsync(string[] args)
    {
        var sep = Array.IndexOf(args, "--");
        var ownArgs = sep >= 0 ? args[..sep] : args;
        var childArgs = sep >= 0 ? args[(sep + 1)..] : Array.Empty<string>();

        string? exe = null;
        string? cwd = null;
        var useHiddenDesktop = true;
        var commitLimitMb = 2048UL;

        for (var i = 0; i < ownArgs.Length; i++)
        {
            var a = ownArgs[i];
            if (a == "--exe" && i + 1 < ownArgs.Length) { exe = ownArgs[++i]; }
            else if (a == "--cwd" && i + 1 < ownArgs.Length) { cwd = ownArgs[++i]; }
            else if (a == "--visible-bottom") { useHiddenDesktop = false; }
            else if (a == "--hidden-desktop") { useHiddenDesktop = true; }
            else if (a == "--commit-limit-mb" && i + 1 < ownArgs.Length && ulong.TryParse(ownArgs[++i], out var mb))
            {
                commitLimitMb = Math.Clamp(mb, 512UL, 8192UL);
            }
        }

        if (string.IsNullOrWhiteSpace(exe))
        {
            throw new ArgumentException("host requires --exe <path>.");
        }

        exe = Path.GetFullPath(exe);
        cwd = string.IsNullOrWhiteSpace(cwd) ? Path.GetDirectoryName(exe)! : Path.GetFullPath(cwd);

        IntPtr hiddenDesktop = IntPtr.Zero;
        string? desktopName = null;
        IntPtr jobHandle = IntPtr.Zero;
        IntPtr procHandle = IntPtr.Zero;
        IntPtr threadHandle = IntPtr.Zero;
        uint childPid = 0;

        using var watchdogCts = new CancellationTokenSource();
        using var desktopWorkQueue = new BlockingCollection<(Func<JsonObject> Work, TaskCompletionSource<JsonObject> Tcs)>();
        Thread? desktopWorker = null;
        var foregroundTheftCount = 0;

        try
        {
            jobHandle = CreateLimitedJob(commitLimitMb * 1024UL * 1024UL);

            if (useHiddenDesktop)
            {
                desktopName = $"ClipBridgeTest-{Environment.ProcessId}-{DateTimeOffset.UtcNow.ToUnixTimeMilliseconds()}";
                hiddenDesktop = CreateDesktopW(desktopName, IntPtr.Zero, IntPtr.Zero, 0, DesktopAccess, IntPtr.Zero);
                if (hiddenDesktop == IntPtr.Zero)
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), $"CreateDesktopW('{desktopName}') failed.");
                }
            }

            var cmdLine = BuildCommandLine(exe, childArgs);
            var si = new StartupInfoW
            {
                Cb = Marshal.SizeOf<StartupInfoW>(),
                LpDesktop = useHiddenDesktop ? $"WinSta0\\{desktopName}" : null,
                DwFlags = StartfUseShowWindow,
                WShowWindow = SwShowNoActivate,
            };

            if (!CreateProcessW(
                exe,
                new StringBuilder(cmdLine),
                IntPtr.Zero,
                IntPtr.Zero,
                false,
                CreateSuspended,
                IntPtr.Zero,
                cwd,
                ref si,
                out var pi))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), $"CreateProcessW('{exe}') failed.");
            }

            procHandle = pi.HProcess;
            threadHandle = pi.HThread;
            childPid = pi.DwProcessId;

            if (!AssignProcessToJobObject(jobHandle, procHandle))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "AssignProcessToJobObject failed.");
            }

            if (ResumeThread(threadHandle) == uint.MaxValue)
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "ResumeThread failed.");
            }

            if (useHiddenDesktop)
            {
                var desktopHandleCopy = hiddenDesktop;
                desktopWorker = new Thread(() =>
                {
                    _ = SetThreadDesktop(desktopHandleCopy);
                    foreach (var (work, tcs) in desktopWorkQueue.GetConsumingEnumerable())
                    {
                        try { tcs.TrySetResult(work()); }
                        catch (Exception ex)
                        {
                            tcs.TrySetResult(new JsonObject
                            {
                                ["ok"] = false,
                                ["error"] = $"{ex.GetType().Name}: {ex.Message}",
                            });
                        }
                    }
                })
                {
                    IsBackground = true,
                    Name = "HiddenDesktopCaptureWorker",
                };
                desktopWorker.Start();
            }

            var watchdogTask = Task.Run(async () =>
            {
                while (!watchdogCts.IsCancellationRequested)
                {
                    var fg = GetForegroundWindow();
                    if (fg != IntPtr.Zero)
                    {
                        _ = GetWindowThreadProcessId(fg, out var fgPid);
                        if (fgPid == childPid)
                        {
                            Interlocked.Increment(ref foregroundTheftCount);
                        }
                    }

                    try { await Task.Delay(50, watchdogCts.Token); }
                    catch (OperationCanceledException) { break; }
                }
            });

            var startedMsg = new JsonObject
            {
                ["ok"] = true,
                ["event"] = "started",
                ["pid"] = childPid,
                ["hiddenDesktop"] = useHiddenDesktop,
                ["desktopName"] = desktopName ?? string.Empty,
            };
            Console.WriteLine(startedMsg.ToJsonString());
            Console.Out.Flush();

            string? line;
            while ((line = await Console.In.ReadLineAsync()) is not null)
            {
                if (string.IsNullOrWhiteSpace(line))
                {
                    continue;
                }

                JsonObject response;
                var stopRequested = false;
                try
                {
                    var req = JsonNode.Parse(line)?.AsObject()
                        ?? throw new ArgumentException("Request must be a JSON object.");
                    var cmd = req["cmd"]?.GetValue<string>()?.Trim().ToLowerInvariant() ?? string.Empty;

                    switch (cmd)
                    {
                        case "status":
                        {
                            var alive = GetExitCodeProcess(procHandle, out var exitCode) && exitCode == 259; // STILL_ACTIVE
                            response = new JsonObject
                            {
                                ["ok"] = true,
                                ["pid"] = childPid,
                                ["alive"] = alive,
                                ["exitCode"] = alive ? null : (int)exitCode,
                                ["hiddenDesktop"] = useHiddenDesktop,
                                ["foregroundTheftCount"] = Volatile.Read(ref foregroundTheftCount),
                            };
                            break;
                        }

                        case "capture":
                        {
                            var hwnd = new IntPtr(req["hwnd"]!.GetValue<long>());
                            var outPath = req["out"]!.GetValue<string>();
                            var method = req["method"]?.GetValue<string>()?.Trim().ToLowerInvariant() ?? "auto";
                            var timeoutMs = req["timeoutMs"]?.GetValue<int>() ?? 6000;

                            if (useHiddenDesktop)
                            {
                                var tcs = new TaskCompletionSource<JsonObject>(TaskCreationOptions.RunContinuationsAsynchronously);
                                desktopWorkQueue.Add((() => PrintWindowCapture.CaptureWindow(hwnd, outPath), tcs));
                                response = await tcs.Task;
                            }
                            else if (method == "print")
                            {
                                response = PrintWindowCapture.CaptureWindow(hwnd, outPath);
                            }
                            else
                            {
                                try
                                {
                                    response = await WgcCapture.CaptureWindowAsync(hwnd, outPath, timeoutMs);
                                }
                                catch (Exception) when (method == "auto")
                                {
                                    response = PrintWindowCapture.CaptureWindow(hwnd, outPath);
                                }
                            }

                            response["foregroundTheftCount"] = Volatile.Read(ref foregroundTheftCount);
                            break;
                        }

                        case "stop":
                        {
                            stopRequested = true;
                            var waitMs = req["waitMs"]?.GetValue<int>() ?? 4000;
                            if (WaitForSingleObject(procHandle, (uint)Math.Clamp(waitMs, 100, 15000)) != 0)
                            {
                                _ = TerminateJobObject(jobHandle, 0);
                                _ = WaitForSingleObject(procHandle, 3000);
                            }

                            response = new JsonObject
                            {
                                ["ok"] = true,
                                ["stopped"] = true,
                                ["foregroundTheftCount"] = Volatile.Read(ref foregroundTheftCount),
                            };
                            break;
                        }

                        default:
                            response = new JsonObject { ["ok"] = false, ["error"] = $"unknown host cmd '{cmd}'" };
                            break;
                    }
                }
                catch (Exception ex)
                {
                    response = new JsonObject { ["ok"] = false, ["error"] = $"{ex.GetType().Name}: {ex.Message}" };
                }

                Console.WriteLine(response.ToJsonString());
                Console.Out.Flush();
                if (stopRequested)
                {
                    break;
                }
            }

            watchdogCts.Cancel();
            try { await watchdogTask; } catch (Exception) { }
            return 0;
        }
        finally
        {
            desktopWorkQueue.CompleteAdding();
            try { desktopWorker?.Join(2000); } catch (Exception) { }

            if (jobHandle != IntPtr.Zero)
            {
                _ = TerminateJobObject(jobHandle, 0);
                _ = CloseHandle(jobHandle);
            }

            if (threadHandle != IntPtr.Zero) { _ = CloseHandle(threadHandle); }
            if (procHandle != IntPtr.Zero)
            {
                _ = WaitForSingleObject(procHandle, 2000);
                _ = CloseHandle(procHandle);
            }

            if (hiddenDesktop != IntPtr.Zero)
            {
                _ = CloseDesktop(hiddenDesktop);
            }
        }
    }

    private static IntPtr CreateLimitedJob(ulong memoryBytes)
    {
        var job = CreateJobObjectW(IntPtr.Zero, null);
        if (job == IntPtr.Zero)
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateJobObjectW failed.");
        }

        var info = new JobObjectExtendedLimitInformation
        {
            BasicLimitInformation = new JobObjectBasicLimitInformation
            {
                LimitFlags = JobLimitKillOnJobClose | JobLimitProcessMemory,
            },
            ProcessMemoryLimit = (UIntPtr)memoryBytes,
        };

        var size = Marshal.SizeOf<JobObjectExtendedLimitInformation>();
        var ptr = Marshal.AllocHGlobal(size);
        try
        {
            Marshal.StructureToPtr(info, ptr, false);
            if (!SetInformationJobObject(job, JobObjectExtendedLimitInfoClass, ptr, (uint)size))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "SetInformationJobObject failed.");
            }
        }
        finally
        {
            Marshal.FreeHGlobal(ptr);
        }

        return job;
    }

    private static string BuildCommandLine(string exe, string[] args)
    {
        var sb = new StringBuilder();
        sb.Append(QuoteArg(exe));
        foreach (var a in args)
        {
            sb.Append(' ').Append(QuoteArg(a));
        }

        return sb.ToString();
    }

    private static string QuoteArg(string arg)
    {
        if (arg.Length > 0 && arg.IndexOfAny(new[] { ' ', '\t', '"' }) < 0)
        {
            return arg;
        }

        var sb = new StringBuilder("\"");
        var slashes = 0;
        foreach (var ch in arg)
        {
            if (ch == '\\')
            {
                slashes++;
                continue;
            }

            if (ch == '"')
            {
                sb.Append('\\', (slashes * 2) + 1).Append('"');
            }
            else
            {
                if (slashes > 0) { sb.Append('\\', slashes); }
                sb.Append(ch);
            }

            slashes = 0;
        }

        if (slashes > 0) { sb.Append('\\', slashes * 2); }
        sb.Append('"');
        return sb.ToString();
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct StartupInfoW
    {
        public int Cb;
        public string? LpReserved;
        public string? LpDesktop;
        public string? LpTitle;
        public int DwX;
        public int DwY;
        public int DwXSize;
        public int DwYSize;
        public int DwXCountChars;
        public int DwYCountChars;
        public int DwFillAttribute;
        public uint DwFlags;
        public short WShowWindow;
        public short CbReserved2;
        public IntPtr LpReserved2;
        public IntPtr HStdInput;
        public IntPtr HStdOutput;
        public IntPtr HStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInformation
    {
        public IntPtr HProcess;
        public IntPtr HThread;
        public uint DwProcessId;
        public uint DwThreadId;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct IoCounters
    {
        public ulong ReadOperationCount;
        public ulong WriteOperationCount;
        public ulong OtherOperationCount;
        public ulong ReadTransferCount;
        public ulong WriteTransferCount;
        public ulong OtherTransferCount;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct JobObjectBasicLimitInformation
    {
        public long PerProcessUserTimeLimit;
        public long PerJobUserTimeLimit;
        public uint LimitFlags;
        public UIntPtr MinimumWorkingSetSize;
        public UIntPtr MaximumWorkingSetSize;
        public uint ActiveProcessLimit;
        public UIntPtr Affinity;
        public uint PriorityClass;
        public uint SchedulingClass;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct JobObjectExtendedLimitInformation
    {
        public JobObjectBasicLimitInformation BasicLimitInformation;
        public IoCounters IoInfo;
        public UIntPtr ProcessMemoryLimit;
        public UIntPtr JobMemoryLimit;
        public UIntPtr PeakProcessMemoryUsed;
        public UIntPtr PeakJobMemoryUsed;
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateDesktopW(
        string lpszDesktop,
        IntPtr lpszDevice,
        IntPtr pDevmode,
        uint dwFlags,
        uint dwDesiredAccess,
        IntPtr lpsa);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CloseDesktop(IntPtr hDesktop);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetThreadDesktop(IntPtr hDesktop);

    [DllImport("user32.dll")]
    private static extern IntPtr GetForegroundWindow();

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CreateProcessW(
        string? lpApplicationName,
        StringBuilder lpCommandLine,
        IntPtr lpProcessAttributes,
        IntPtr lpThreadAttributes,
        [MarshalAs(UnmanagedType.Bool)] bool bInheritHandles,
        uint dwCreationFlags,
        IntPtr lpEnvironment,
        string? lpCurrentDirectory,
        ref StartupInfoW lpStartupInfo,
        out ProcessInformation lpProcessInformation);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint ResumeThread(IntPtr hThread);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetExitCodeProcess(IntPtr hProcess, out uint lpExitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(IntPtr hHandle, uint dwMilliseconds);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CloseHandle(IntPtr hObject);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateJobObjectW(IntPtr lpJobAttributes, string? lpName);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetInformationJobObject(
        IntPtr hJob,
        uint jobObjectInfoClass,
        IntPtr lpJobObjectInfo,
        uint cbJobObjectInfoLength);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool TerminateJobObject(IntPtr hJob, uint uExitCode);
}
