using System.Collections.Concurrent;
using System.Diagnostics;
using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Principal;
using MonitorBridge.Core.Protocol;
using MonitorBridge.Core.Uac;
using MonitorBridge.Receiver;

namespace MonitorBridge.UacHelper;

/// <summary>Runs as SYSTEM in the user's session: takes input from Monitor Bridge's pipe and types it into the consent prompt.</summary>
static class Agent
{
    const int CheckEveryMs = 100, ConnectTimeoutMs = 15000;

    public static int Run()
    {
        NamedPipeServerStream pipe;
        try
        {
            // maxInstances 1: if anyone already made a pipe with this name, creating ours fails and we leave.
            pipe = new NamedPipeServerStream(Program.PipeName, PipeDirection.InOut, 1, PipeTransmissionMode.Byte,
                PipeOptions.Asynchronous, 256, 16, MakeSecurity());
        }
        catch (Exception e) when (e is IOException || e is UnauthorizedAccessException) { return 2; }

        using (pipe)
        {
            if (!pipe.WaitForConnectionAsync().Wait(ConnectTimeoutMs)) return 3;
            Serve(pipe);
        }
        return 0;
    }

    static PipeSecurity MakeSecurity()
    {
        var system = new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null);
        var sec = new PipeSecurity();
        sec.AddAccessRule(new PipeAccessRule(system, PipeAccessRights.FullControl, AccessControlType.Allow));
        sec.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null), PipeAccessRights.ReadWrite, AccessControlType.Allow));
        sec.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.NetworkSid, null), PipeAccessRights.FullControl, AccessControlType.Deny));
        // A SYSTEM-made object may default to Administrators as owner; Monitor Bridge trusts only a SYSTEM owner.
        sec.SetOwner(system);
        return sec;
    }

    static void Serve(NamedPipeServerStream pipe)
    {
        var queue = new BlockingCollection<UacCommand>(4096);
        new Thread(() => Read(pipe, queue)) { IsBackground = true }.Start();

        var injector = new InputInjector();
        var watch = new PromptWatch();
        bool active = false, reported = false;
        var clock = Stopwatch.StartNew();
        long nextCheck = 0;
        try
        {
            while (true)
            {
                // Timed by the clock, so a stream of mouse moves cannot push the prompt check back.
                if (clock.ElapsedMilliseconds >= nextCheck)
                {
                    nextCheck = clock.ElapsedMilliseconds + CheckEveryMs;
                    bool now = watch.PromptActive();
                    if (now != active) { if (!now) injector.ReleaseAll(); active = now; reported = false; }
                    if (!reported)
                    {
                        pipe.Write(new[] { active ? (byte)1 : (byte)0 }, 0, 1);
                        pipe.Flush();
                        reported = true;
                    }
                }
                int wait = (int)Math.Max(0, nextCheck - clock.ElapsedMilliseconds);
                if (queue.TryTake(out var c, wait)) { if (active) Apply(injector, c); }
                else if (queue.IsCompleted) break;
            }
        }
        catch (IOException) { } // Monitor Bridge went away
        finally
        {
            injector.ReleaseAll();
            watch.Dispose();
        }
    }

    static void Read(Stream pipe, BlockingCollection<UacCommand> queue)
    {
        var frame = new byte[UacCommand.Size];
        try
        {
            while (ReadFrame(pipe, frame))
            {
                if (!UacCommand.TryRead(frame, out var c)) break; // anything malformed ends the session
                queue.Add(c);
            }
        }
        catch (IOException) { }
        catch (ObjectDisposedException) { }
        queue.CompleteAdding();
    }

    static bool ReadFrame(Stream s, byte[] buf)
    {
        for (int got = 0; got < buf.Length;)
        {
            int n = s.Read(buf, got, buf.Length - got);
            if (n == 0) return false;
            got += n;
        }
        return true;
    }

    static void Apply(InputInjector injector, UacCommand c)
    {
        switch (c.Op)
        {
            case UacOp.Move: injector.MoveTo(c.X, c.Y); break;
            case UacOp.Button: injector.Button((MouseButtonKind)c.X, c.Flag1); break;
            case UacOp.Wheel: injector.Wheel(c.Flag1, c.X); break;
            case UacOp.Key: injector.Key((ushort)c.X, c.Flag1, c.Flag2, (ushort)c.Y); break;
            case UacOp.ReleaseAll: injector.ReleaseAll(); break;
        }
    }

    /// <summary>Follows the input desktop (this thread must own no windows) and tells whether a consent prompt is up.</summary>
    sealed class PromptWatch : IDisposable
    {
        readonly string _consent = Path.Combine(Environment.SystemDirectory, "consent.exe");
        readonly int _session = Process.GetCurrentProcess().SessionId;
        IntPtr _desktop;
        string? _name;

        public bool PromptActive()
        {
            var d = HelperNative.OpenInput(out var name);
            if (d == IntPtr.Zero) return false;
            if (name != _name && HelperNative.SetThreadDesktop(d))
            {
                if (_desktop != IntPtr.Zero) HelperNative.CloseDesktop(_desktop);
                _desktop = d; _name = name;
            }
            else HelperNative.CloseDesktop(d);
            return PromptGate.IsActive(_name, ConsentRunning, ConsentInFront);
        }

        bool ConsentRunning()
        {
            foreach (var p in Process.GetProcessesByName("consent"))
                using (p) if (IsConsent(p.Id)) return true;
            return false;
        }

        bool ConsentInFront()
        {
            var w = HelperNative.GetForegroundWindow();
            if (w == IntPtr.Zero) return false;
            HelperNative.GetWindowThreadProcessId(w, out var pid);
            return pid != 0 && IsConsent(pid);
        }

        bool IsConsent(int pid) =>
            HelperNative.SessionOf(pid) == _session &&
            string.Equals(HelperNative.ImagePath(pid), _consent, StringComparison.OrdinalIgnoreCase);

        public void Dispose() { if (_desktop != IntPtr.Zero) HelperNative.CloseDesktop(_desktop); }
    }
}
