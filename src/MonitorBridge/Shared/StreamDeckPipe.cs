using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using System.Threading.Channels;
using MonitorBridge.Core.StreamDeck;

namespace MonitorBridge.Shared;

/// <summary>
/// Local named pipe for the Stream Deck plugin: sends the button state as JSON lines and reads button presses.
/// Only this user on this PC can open it; this process runs elevated and the plugin does not, so access is granted
/// to the user's SID explicitly (CurrentUserOnly would check the elevated token's owner and lock the plugin out).
/// </summary>
internal sealed class StreamDeckPipe : IDisposable
{
    public const string DefaultName = "MonitorBridge.StreamDeck";

    readonly string _name;
    readonly CancellationTokenSource _cts = new();
    readonly object _gate = new();
    readonly List<Channel<string>> _clients = new();
    BridgeState _last = BridgeState.Offline;

    /// <summary>A button was pressed: true for quick switch, false for lock. Raised on a pool thread.</summary>
    public event Action<bool>? Pressed;

    public StreamDeckPipe(string name) => _name = name;

    public void Start() => _ = Task.Run(() => AcceptLoop(_cts.Token));

    /// <summary>Never blocks: each client has its own write queue.</summary>
    public void Publish(BridgeState s)
    {
        var line = s.ToJsonLine();
        lock (_gate)
        {
            _last = s;
            foreach (var c in _clients) c.Writer.TryWrite(line);
        }
    }

    static PipeSecurity Security()
    {
        var sec = new PipeSecurity();
        sec.AddAccessRule(new PipeAccessRule(WindowsIdentity.GetCurrent().User!, PipeAccessRights.FullControl, AccessControlType.Allow));
        sec.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.NetworkSid, null), PipeAccessRights.FullControl, AccessControlType.Deny));
        return sec;
    }

    async Task AcceptLoop(CancellationToken ct)
    {
        var sec = Security();
        while (!ct.IsCancellationRequested)
        {
            NamedPipeServerStream pipe;
            try
            {
                pipe = NamedPipeServerStreamAcl.Create(_name, PipeDirection.InOut, NamedPipeServerStream.MaxAllowedServerInstances,
                    PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 0, 0, sec);
            }
            catch (Exception e) { Log.Error(e); try { await Task.Delay(2000, ct); } catch (OperationCanceledException) { return; } continue; }
            try { await pipe.WaitForConnectionAsync(ct); }
            catch (OperationCanceledException) { pipe.Dispose(); return; }
            catch (Exception e) { Log.Error(e); pipe.Dispose(); continue; }
            _ = Task.Run(() => Serve(pipe, ct));
        }
    }

    async Task Serve(NamedPipeServerStream pipe, CancellationToken ct)
    {
        var queue = Channel.CreateUnbounded<string>(new UnboundedChannelOptions { SingleReader = true });
        lock (_gate)
        {
            queue.Writer.TryWrite(_last.ToJsonLine()); // first, before any later Publish
            _clients.Add(queue);
        }
        using var stop = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var writer = Task.Run(async () =>
        {
            try
            {
                await foreach (var line in queue.Reader.ReadAllAsync(stop.Token))
                {
                    var bytes = Encoding.UTF8.GetBytes(line);
                    await pipe.WriteAsync(bytes, stop.Token);
                    await pipe.FlushAsync(stop.Token);
                }
            }
            catch (Exception) { } // client gone or shutting down: the reader below ends too
            finally { stop.Cancel(); }
        });
        try
        {
            using var reader = new StreamReader(pipe, Encoding.UTF8, false, 1024, leaveOpen: true);
            while (await reader.ReadLineAsync(stop.Token) is { } line)
                if (PressParser.ParseQuick(line) is { } quick)
                    try { Pressed?.Invoke(quick); } catch (Exception e) { Log.Error(e); } // keep the plugin connected
        }
        catch (OperationCanceledException) { }
        catch (IOException) { }
        catch (Exception e) { Log.Error(e); }
        finally
        {
            lock (_gate) _clients.Remove(queue);
            queue.Writer.TryComplete();
            stop.Cancel();
            try { await writer; } catch { }
            pipe.Dispose();
        }
    }

    public void Dispose() => _cts.Cancel();
}
