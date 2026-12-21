using System.IO.Pipes;
using System.Security.Principal;
using System.Threading.Channels;
using MonitorBridge.Core.Protocol;
using MonitorBridge.Core.Uac;
using MonitorBridge.Shared;

namespace MonitorBridge.Receiver;

/// <summary>
/// Pipe to the SYSTEM helper that types into UAC prompts. Never blocks the caller: commands go through a small
/// queue, and a helper that stops reading is dropped. Starts the helper again a few times when it goes away.
/// </summary>
internal sealed class UacLink : IInputSink, IDisposable
{
    public const string DefaultName = "MonitorBridge.Uac";
    const int QueueSize = 1024, MaxRetries = 3;
    static readonly TimeSpan ConnectTimeout = TimeSpan.FromSeconds(5);

    readonly string _pipeName;
    readonly Func<bool> _startHelper;
    readonly SecurityIdentifier _trustedOwner;
    readonly Action<string> _notify;
    readonly TimeSpan _retryDelay;
    readonly CancellationTokenSource _cts = new();
    volatile Channel<UacCommand>? _queue; // set only while a trusted helper is connected
    CancellationTokenSource? _session;

    /// <summary>Raised on a background thread. A lost connection always reports false.</summary>
    public event Action<bool>? PromptChanged;

    /// <param name="startHelper">Starts the helper service; true when it started.</param>
    /// <param name="trustedOwner">The only pipe owner accepted (SYSTEM in real use).</param>
    public UacLink(string pipeName, Func<bool> startHelper, SecurityIdentifier trustedOwner, Action<string> notify, TimeSpan retryDelay)
    {
        _pipeName = pipeName;
        _startHelper = startHelper;
        _trustedOwner = trustedOwner;
        _notify = notify;
        _retryDelay = retryDelay;
    }

    public void Start() => _ = Task.Run(() => Loop(_cts.Token));

    async Task Loop(CancellationToken ct)
    {
        int retries = 0;
        while (!ct.IsCancellationRequested)
        {
            bool heard = false;
            try { if (_startHelper()) heard = await Session(ct); }
            catch (OperationCanceledException) when (ct.IsCancellationRequested) { return; }
            catch (Exception e) { Log.Error(e); }
            if (heard) retries = 0;
            else if (++retries > MaxRetries)
            {
                Log.Info("UAC helper: giving up");
                _notify("사용자 계정 컨트롤 창 조작 도우미가 실행되지 않아요. 설정에서 껐다가 다시 켜 보세요.");
                return;
            }
            try { await Task.Delay(_retryDelay, ct); } catch (OperationCanceledException) { return; }
        }
    }

    /// <summary>One connection to the helper. True if the helper sent its status at least once.</summary>
    async Task<bool> Session(CancellationToken ct)
    {
        using var pipe = new NamedPipeClientStream(".", _pipeName, PipeDirection.InOut, PipeOptions.Asynchronous);
        await pipe.ConnectAsync(ConnectTimeout, ct);
        // Anyone could have made a pipe with this name first; only SYSTEM's gets our keystrokes.
        var owner = pipe.GetAccessControl().GetOwner(typeof(SecurityIdentifier));
        if (!_trustedOwner.Equals(owner))
        {
            Log.Info($"UAC helper: pipe owner {owner} is not trusted");
            return false;
        }

        using var session = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var queue = Channel.CreateBounded<UacCommand>(new BoundedChannelOptions(QueueSize) { SingleReader = true, FullMode = BoundedChannelFullMode.Wait });
        _session = session;
        _queue = queue;
        var writer = Task.Run(() => Write(pipe, queue.Reader, session.Token));
        bool heard = false;
        try
        {
            var status = new byte[1];
            while (await pipe.ReadAsync(status, session.Token) == 1)
            {
                heard = true;
                PromptChanged?.Invoke(status[0] == 1);
            }
        }
        catch (OperationCanceledException) { }
        catch (IOException) { }
        finally
        {
            _queue = null;
            session.Cancel();
            try { await writer; } catch { }
            PromptChanged?.Invoke(false);
        }
        return heard;
    }

    static async Task Write(Stream pipe, ChannelReader<UacCommand> queue, CancellationToken ct)
    {
        await foreach (var c in queue.ReadAllAsync(ct))
            await pipe.WriteAsync(c.ToBytes(), ct);
    }

    void Send(UacCommand c)
    {
        if (_queue is not { } q || q.Writer.TryWrite(c)) return;
        // Queue full: the helper stopped reading. Drop it; input goes back to the direct path.
        Log.Info("UAC helper: not reading, dropping it");
        try { _session?.Cancel(); } catch (ObjectDisposedException) { }
    }

    public void MoveTo(int osX, int osY) => Send(UacCommand.Move(osX, osY));
    public void Button(MouseButtonKind b, bool down) => Send(UacCommand.Button(b, down));
    public void Wheel(bool horizontal, int delta) => Send(UacCommand.Wheel(horizontal, delta));
    public void Key(ushort scan, bool extended, bool down, ushort vk = 0) => Send(UacCommand.Key(scan, extended, down, vk));
    public void ReleaseAll() => Send(UacCommand.ReleaseAll());

    /// <summary>Closes the pipe; the helper ends by itself when it does.</summary>
    public void Dispose() => _cts.Cancel();
}
