using System.IO.Pipes;
using MonitorBridge.Core.StreamDeck;
using MonitorBridge.Shared;

namespace MonitorBridge.Core.Tests;

public class StreamDeckPipeTests
{
    static readonly TimeSpan Wait = TimeSpan.FromSeconds(5);

    static (StreamDeckPipe, string) Server()
    {
        var name = "mb-test-" + Guid.NewGuid().ToString("N");
        var p = new StreamDeckPipe(name);
        p.Start();
        return (p, name);
    }

    static async Task<(NamedPipeClientStream, StreamReader)> Connect(string name)
    {
        var c = new NamedPipeClientStream(".", name, PipeDirection.InOut, PipeOptions.Asynchronous);
        await c.ConnectAsync(5000);
        return (c, new StreamReader(c));
    }

    static async Task<string> Line(StreamReader r) => (await r.ReadLineAsync().WaitAsync(Wait))!;

    [Fact]
    public async Task SendsLastStateOnConnect()
    {
        var (p, name) = Server();
        using var _ = p;
        p.Publish(new BridgeState(true, true, true));
        var (c, r) = await Connect(name);
        using var __ = c;
        var line = await Line(r);
        Assert.Contains("\"locked\":true", line);
        Assert.Contains("\"active\":\"stream\"", line);
    }

    [Fact]
    public async Task SendsOfflineBeforeAnyPublish()
    {
        var (p, name) = Server();
        using var _ = p;
        var (c, r) = await Connect(name);
        using var __ = c;
        Assert.Contains("\"connected\":false", await Line(r));
    }

    [Fact]
    public async Task TwoClientsBothGetUpdates()
    {
        var (p, name) = Server();
        using var _ = p;
        var (c1, r1) = await Connect(name);
        var (c2, r2) = await Connect(name);
        using var __ = c1;
        using var ___ = c2;
        await Line(r1);
        await Line(r2);
        p.Publish(new BridgeState(true, false, true));
        Assert.Contains("\"active\":\"stream\"", await Line(r1));
        Assert.Contains("\"active\":\"stream\"", await Line(r2));
    }

    [Fact]
    public async Task PressRaisesEvent()
    {
        var (p, name) = Server();
        using var _ = p;
        var got = new TaskCompletionSource<bool>();
        p.Pressed += q => got.TrySetResult(q);
        var (c, r) = await Connect(name);
        using var __ = c;
        await Line(r);
        var w = new StreamWriter(c) { AutoFlush = true };
        await w.WriteAsync("not json\n{\"press\":\"quick\"}\n");
        Assert.True(await got.Task.WaitAsync(Wait));
    }

    [Fact]
    public async Task ThrowingHandlerKeepsTheClient()
    {
        var (p, name) = Server();
        using var _ = p;
        int calls = 0;
        p.Pressed += _ => { if (Interlocked.Increment(ref calls) == 1) throw new InvalidOperationException("services restarting"); };
        var (c, r) = await Connect(name);
        using var __ = c;
        await Line(r);
        var w = new StreamWriter(c) { AutoFlush = true };
        await w.WriteAsync("{\"press\":\"lock\"}\n");
        await Task.Delay(200);
        await w.WriteAsync("{\"press\":\"lock\"}\n");
        for (int i = 0; i < 50 && Volatile.Read(ref calls) < 2; i++) await Task.Delay(50);
        Assert.Equal(2, calls);
        p.Publish(new BridgeState(true, true, false));
        Assert.Contains("\"locked\":true", await Line(r));
    }

    [Fact]
    public async Task ClosedClientDoesNotBreakPublish()
    {
        var (p, name) = Server();
        using var _ = p;
        var (c1, r1) = await Connect(name);
        await Line(r1);
        c1.Dispose();
        p.Publish(new BridgeState(true, false, false));
        p.Publish(new BridgeState(true, true, false));
        var (c2, r2) = await Connect(name);
        using var __ = c2;
        Assert.Contains("\"locked\":true", await Line(r2));
    }
}
