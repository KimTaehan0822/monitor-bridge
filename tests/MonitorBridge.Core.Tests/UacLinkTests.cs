using System.Collections.Concurrent;
using System.Diagnostics;
using System.IO.Pipes;
using System.Security.Principal;
using MonitorBridge.Core.Protocol;
using MonitorBridge.Core.Uac;
using MonitorBridge.Receiver;

namespace MonitorBridge.Core.Tests;

public sealed class UacLinkTests : IDisposable
{
    static readonly TimeSpan Wait = TimeSpan.FromSeconds(5);
    readonly string _name = "MonitorBridge.UacTest." + Guid.NewGuid().ToString("N");
    readonly NamedPipeServerStream _helper;
    readonly BlockingCollection<bool> _prompt = new();
    UacLink? _link;

    public UacLinkTests() =>
        _helper = new NamedPipeServerStream(_name, PipeDirection.InOut, 1, PipeTransmissionMode.Byte, PipeOptions.Asynchronous);

    SecurityIdentifier HelperOwner => (SecurityIdentifier)_helper.GetAccessControl().GetOwner(typeof(SecurityIdentifier))!;

    UacLink Link(SecurityIdentifier? owner = null, Func<bool>? start = null, Action<string>? notify = null)
    {
        _link = new UacLink(_name, start ?? (() => true), owner ?? HelperOwner, notify ?? (_ => { }), TimeSpan.FromMilliseconds(10));
        _link.PromptChanged += p => _prompt.Add(p);
        _link.Start();
        return _link;
    }

    bool NextPrompt() { Assert.True(_prompt.TryTake(out var p, Wait), "no PromptChanged"); return p; }

    async Task ConnectAndSay(byte status)
    {
        await _helper.WaitForConnectionAsync().WaitAsync(Wait);
        await _helper.WriteAsync(new[] { status });
        await _helper.FlushAsync();
    }

    [Fact]
    public async Task StatusByteRaisesPromptChanged()
    {
        Link();
        await ConnectAndSay(1);
        Assert.True(NextPrompt());
    }

    [Fact]
    public async Task CommandsArriveInOrder()
    {
        var link = Link();
        await ConnectAndSay(1);
        Assert.True(NextPrompt());
        link.MoveTo(3, 4);
        link.Button(MouseButtonKind.Left, true);
        var got = new byte[24];
        for (int n = 0; n < got.Length;)
        {
            int r = await _helper.ReadAsync(got.AsMemory(n)).AsTask().WaitAsync(Wait);
            Assert.NotEqual(0, r);
            n += r;
        }
        Assert.Equal(UacCommand.Move(3, 4).ToBytes().Concat(UacCommand.Button(MouseButtonKind.Left, true).ToBytes()), got);
    }

    [Fact]
    public async Task WrongOwnerGetsNothing()
    {
        var link = Link(owner: new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null));
        // The link may hang up before our status byte goes out: a broken pipe here is the expected outcome.
        try { await ConnectAndSay(1); } catch (IOException) { }
        link.MoveTo(3, 4);
        var buf = new byte[12];
        int read;
        try { read = await _helper.ReadAsync(buf).AsTask().WaitAsync(Wait); } catch (IOException) { read = 0; }
        Assert.Equal(0, read);
        Assert.False(_prompt.TryTake(out var p, 300) && p);
    }

    [Fact]
    public async Task StuckHelperNeverBlocks()
    {
        var link = Link();
        await ConnectAndSay(1);
        Assert.True(NextPrompt());
        var clock = Stopwatch.StartNew();
        for (int i = 0; i < 100_000; i++) link.MoveTo(i, i);
        Assert.True(clock.Elapsed < TimeSpan.FromSeconds(2), $"took {clock.Elapsed}");
        Assert.False(NextPrompt());
    }

    [Fact]
    public async Task DisconnectRaisesFalse()
    {
        Link();
        await ConnectAndSay(1);
        Assert.True(NextPrompt());
        _helper.Disconnect();
        Assert.False(NextPrompt());
    }

    [Fact]
    public void GivesUpAfterThreeRetriesAndNotifiesOnce()
    {
        int starts = 0, notes = 0;
        Link(start: () => { Interlocked.Increment(ref starts); return false; }, notify: _ => Interlocked.Increment(ref notes));
        Thread.Sleep(500);
        Assert.Equal(4, starts);
        Assert.Equal(1, notes);
    }

    public void Dispose()
    {
        _link?.Dispose();
        _helper.Dispose();
    }
}
