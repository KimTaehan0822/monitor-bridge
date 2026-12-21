using System.Diagnostics;

namespace MonitorBridge.Shared;

/// <summary>
/// Installs the UAC prompt helper as the demand-start service MonitorBridgeUac, under Program Files (only admins
/// can change files there). Turning it off leaves nothing behind but folders that hold other files.
/// </summary>
internal sealed class UacHelperSetup
{
    public const string ServiceName = "MonitorBridgeUac";
    const string FileName = "MonitorBridge.UacHelper.exe";
    const int ErrAlreadyRunning = 1056, ErrNoService = 1060;
    static readonly TimeSpan LockWait = TimeSpan.FromSeconds(10), LockRetry = TimeSpan.FromMilliseconds(200);

    readonly string _dir;
    readonly byte[] _embedded;
    readonly Func<string[], int> _sc;

    /// <param name="sc">Runs sc.exe with these arguments and returns its exit code.</param>
    public UacHelperSetup(string dir, byte[] embedded, Func<string[], int> sc)
    {
        _dir = dir;
        _embedded = embedded;
        _sc = sc;
    }

    public static UacHelperSetup ForThisPc()
    {
        using var s = typeof(UacHelperSetup).Assembly.GetManifestResourceStream("UacHelper")!;
        using var m = new MemoryStream();
        s.CopyTo(m);
        return new UacHelperSetup(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "Monitor Bridge"), m.ToArray(), RunSc);
    }

    string Exe => Path.Combine(_dir, FileName);

    public bool IsInstalled() => _sc(new[] { "query", ServiceName }) == 0;

    /// <summary>Applies the setting, asking for elevation (UAC) when needed. False if it could not be applied.</summary>
    public bool Set(bool on)
    {
        if (on == IsInstalled()) return true;
        if (!UI.AutoStart.IsAdmin())
        {
            try
            {
                using var p = Process.Start(new ProcessStartInfo(Environment.ProcessPath!, $"--uac-helper {(on ? "on" : "off")}")
                    { UseShellExecute = true, Verb = "runas" });
                p?.WaitForExit();
                return p?.ExitCode == 0;
            }
            catch (System.ComponentModel.Win32Exception) { return false; } // declined
        }
        return ApplyElevated(on);
    }

    /// <summary>Runs elevated: writes the helper and registers the service, or removes both.</summary>
    public bool ApplyElevated(bool on)
    {
        if (!on)
        {
            _sc(new[] { "stop", ServiceName });
            int deleted = _sc(new[] { "delete", ServiceName });
            bool gone = TryRemoveFile();
            Log.Info($"UAC helper off: delete {deleted}, file removed {gone}");
            return (deleted == 0 || deleted == ErrNoService) && gone;
        }
        if (IsInstalled()) return UpdateFile();
        Directory.CreateDirectory(_dir);
        if (!WriteFile()) { TryRemoveFile(); return false; }
        int created = _sc(new[] { "create", ServiceName, "binPath=", $"\"{Exe}\" --service", "start=", "demand", "obj=", "LocalSystem" });
        Log.Info($"UAC helper on: create {created}");
        if (created == 0) return true;
        TryRemoveFile();
        return false;
    }

    /// <summary>At start-up: replace an old helper (a newer Monitor Bridge) and start the service in this session.</summary>
    public bool UpdateAndStart(int sessionId)
    {
        if (!UpdateFile()) return false;
        int started = _sc(new[] { "start", ServiceName, sessionId.ToString() });
        if (started != 0 && started != ErrAlreadyRunning) Log.Info($"UAC helper start -> {started}");
        return started == 0 || started == ErrAlreadyRunning;
    }

    bool UpdateFile()
    {
        if (IsCurrent()) return true;
        _sc(new[] { "stop", ServiceName });
        return WriteFile();
    }

    bool IsCurrent()
    {
        try { return File.Exists(Exe) && File.ReadAllBytes(Exe).AsSpan().SequenceEqual(_embedded); }
        catch (Exception e) when (e is IOException || e is UnauthorizedAccessException) { return false; } // locked: rewrite it
    }

    /// <summary>A stopping helper keeps its exe locked for a moment: retry for a while.</summary>
    bool WriteFile() => Retry(() => File.WriteAllBytes(Exe, _embedded));

    bool TryRemoveFile()
    {
        if (!Retry(() => { if (File.Exists(Exe)) File.Delete(Exe); })) return false;
        try { if (Directory.Exists(_dir) && !Directory.EnumerateFileSystemEntries(_dir).Any()) Directory.Delete(_dir); }
        catch (IOException) { }
        return true;
    }

    static bool Retry(Action act)
    {
        var clock = Stopwatch.StartNew();
        while (true)
        {
            try { act(); return true; }
            catch (Exception e) when (e is IOException || e is UnauthorizedAccessException)
            {
                if (clock.Elapsed > LockWait) { Log.Info($"UAC helper file: {e.Message}"); return false; }
                Thread.Sleep(LockRetry);
            }
        }
    }

    static int RunSc(string[] args)
    {
        try
        {
            var psi = new ProcessStartInfo("sc.exe") { CreateNoWindow = true, UseShellExecute = false, RedirectStandardOutput = true };
            foreach (var a in args) psi.ArgumentList.Add(a);
            using var p = Process.Start(psi)!;
            p.StandardOutput.ReadToEnd();
            p.WaitForExit();
            return p.ExitCode;
        }
        catch (Exception e) { Log.Error(e); return -1; }
    }
}
