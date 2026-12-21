using System.ComponentModel;
using System.Diagnostics;
using System.ServiceProcess;

namespace MonitorBridge.UacHelper;

/// <summary>A service has no desktop of its own: it only starts the agent, as SYSTEM, in Monitor Bridge's session.</summary>
sealed class HelperService : ServiceBase
{
    IntPtr _agent;

    public HelperService() { ServiceName = Program.ServiceName; CanStop = true; }

    /// <param name="args">One argument: the session id Monitor Bridge runs in.</param>
    protected override void OnStart(string[] args)
    {
        if (args.Length != 1 || !int.TryParse(args[0], out var session) || session <= 0)
            throw new ArgumentException("Expected one session id.");
        var exe = Process.GetCurrentProcess().MainModule!.FileName;
        _agent = HelperNative.StartAsSystemInSession(session, $"\"{exe}\" --agent", Path.GetDirectoryName(exe)!);
        new Thread(() =>
        {
            HelperNative.WaitForSingleObject(_agent, uint.MaxValue);
            Stop();
        }) { IsBackground = true }.Start();
    }

    protected override void OnStop()
    {
        if (_agent == IntPtr.Zero) return;
        HelperNative.TerminateProcess(_agent, 0);
        HelperNative.CloseHandle(_agent);
        _agent = IntPtr.Zero;
    }
}
