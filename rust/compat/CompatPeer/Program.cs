using System.Collections.Concurrent;
using System.Net;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Text;
using MonitorBridge.Core.Config;
using MonitorBridge.Core.Layout;
using MonitorBridge.Core.Net;
using MonitorBridge.Core.Protocol;

// Test helper for the Rust rewrite: runs the real C# code so Rust tests can compare against it.
return args switch
{
    ["encode-samples"] => EncodeSamples(),
    ["config-read", var path] => ConfigRead(path),
    ["serve", var port, var pw, .. var rest] => await Serve(int.Parse(port), pw, rest.Contains("--enhanced"), rest.Contains("--raw")),
    ["connect", var host, var port, var pw, .. var rest] => await Connect(host, int.Parse(port), pw, rest.Contains("--enhanced"), rest.Contains("--raw")),
    _ => Usage(),
};

static int Usage()
{
    Console.Error.WriteLine("usage: CompatPeer encode-samples | config-read <path>");
    Console.Error.WriteLine("       CompatPeer serve <port> <password> [--enhanced] [--raw]");
    Console.Error.WriteLine("       CompatPeer connect <host> <port> <password> [--enhanced] [--raw]");
    return 2;
}

static int EncodeSamples()
{
    var id = Guid.Parse("11111111-2222-3333-4444-555555555555");
    var a = new MonitorInfo("stream", @"\\.\DISPLAY1", 1920, 1080, 0, 0, 1.0);
    var b = new MonitorInfo("game", @"\\.\DISPLAY1", 2560, 1440, 0, 0, 1.25);
    var samples = new (string, Message)[]
    {
        ("monitor_list", new MonitorList(new[] { a, b })),
        ("monitor_list_empty", new MonitorList(Array.Empty<MonitorInfo>())),
        ("cursor_enter", new CursorEnter(-5, 1079)),
        ("cursor_move", new CursorMove(1920, 7)),
        ("cursor_leave", new CursorLeave()),
        ("mouse_button", new MouseButton(MouseButtonKind.X2, true)),
        ("mouse_wheel", new MouseWheel(true, -120)),
        ("key_ext", new Key(0x1D, true, false)),
        ("key_vk", new Key(0x72, false, true, 0x15)),
        ("release_all", new ReleaseAll()),
        ("clipboard_text_korean", new ClipboardText("한글 text 😀")),
        ("clipboard_text_127", new ClipboardText(new string('a', 127))),
        ("clipboard_text_128", new ClipboardText(new string('a', 128))),
        ("clipboard_text_16384", new ClipboardText(new string('a', 16384))),
        ("clipboard_image", new ClipboardImage(new byte[] { 0x89, 0x50, 0x4E, 0x47 })),
        ("file_offer_start", new FileOfferStart(id, 123_456_789_012, 3)),
        ("file_entry", new FileEntry(id, "녹화 2026.mkv", false, 42)),
        ("file_chunk", new FileChunk(id, new byte[] { 1, 2, 3 })),
        ("file_offer_end", new FileOfferEnd(id)),
        ("file_cancel", new FileCancel(id)),
        ("ping", new Ping()),
        ("highlight", new Highlight()),
        ("peer_settings", new PeerSettings(500)),
        ("file_list_offer", new FileListOffer(id, 3, 74_732_929_434, "녹화 2026.mkv")),
        ("file_request", new FileRequest(id)),
        ("hello", new Hello("0.1.0+202611140030")),
        ("peer_speed", new PeerSpeed(30)),
        ("hotkey_config", new HotkeyConfig("Scroll", "Ctrl+Alt+Oem3")),
        ("hotkey_request", new HotkeyRequest(true)),
        ("peer_state", new PeerState(true, false)),
        ("unknown", new UnknownMessage(200)),
    };
    foreach (var (name, m) in samples)
        Console.WriteLine($"{name} {Convert.ToHexString(MessageCodec.Encode(m)).ToLowerInvariant()}");
    return 0;
}

static int ConfigRead(string path)
{
    var c = AppConfig.Load(path);
    Console.WriteLine($"Role={c.Role}");
    Console.WriteLine($"Password={c.Password}");
    Console.WriteLine($"ReceiverAddress={c.ReceiverAddress}");
    Console.WriteLine($"Port={c.Port}");
    Console.WriteLine($"LockHotkey={c.LockHotkey}");
    Console.WriteLine($"QuickSwitchHotkey={c.QuickSwitchHotkey}");
    Console.WriteLine($"FileSizeLimitMB={c.FileSizeLimitMB}");
    Console.WriteLine($"FileSpeedLimitMBps={c.FileSpeedLimitMBps}");
    Console.WriteLine($"AutoStart={c.AutoStart}");
    Console.WriteLine($"Placements={string.Join("|", c.Placements.Select(p => $"{p.Key},{p.X},{p.Y}"))}");
    Console.WriteLine($"HideReceiverCursor={c.HideReceiverCursor}");
    Console.WriteLine($"StreamDeckPlugin={c.StreamDeckPlugin}");
    Console.WriteLine($"StartLocked={c.StartLocked}");
    Console.WriteLine($"EnhancedSecurity={c.EnhancedSecurity}");
    Console.WriteLine($"PasswordUnreadable={c.PasswordUnreadable}");
    return 0;
}

// Protocol for the Rust tests, one line each on stdout:
//   serve prints "READY <port>" once listening (port 0 = any free port).
//   both print "AUTH_OK", "MODE_MISMATCH peer_enhanced=<true|false>" or "AUTH_FAIL <message>" after the handshake.
//   connect reads hex lines on stdin, sends each, and prints the hex of each reply.
// --raw uses SecureChannel frames only (plaintext = the bytes); otherwise PeerConnection carries encoded messages.
static async Task<SecureChannel?> Handshake(Func<CancellationToken, Task<SecureChannel>> handshake)
{
    Console.OutputEncoding = new UTF8Encoding(false);
    try
    {
        var ch = await handshake(new CancellationTokenSource(TimeSpan.FromSeconds(10)).Token);
        Console.WriteLine("AUTH_OK");
        return ch;
    }
    catch (SecurityModeMismatchException e) { Console.WriteLine($"MODE_MISMATCH peer_enhanced={(e.PeerEnhanced ? "true" : "false")}"); }
    catch (AuthenticationException e) { Console.WriteLine($"AUTH_FAIL {e.Message}"); }
    return null;
}

static string Hex(byte[] b) => Convert.ToHexString(b).ToLowerInvariant();

static async Task<int> Serve(int port, string password, bool enhanced, bool raw)
{
    var l = new TcpListener(IPAddress.Loopback, port);
    l.Start();
    Console.WriteLine($"READY {((IPEndPoint)l.LocalEndpoint).Port}");
    using var client = await l.AcceptTcpClientAsync();
    l.Stop();
    var ch = await Handshake(ct => SecureChannel.AcceptAsync(client.GetStream(), password, ct, enhanced));
    if (ch is null) return 1;
    if (raw)
    {
        try { while (true) await ch.SendAsync(await ch.ReceiveAsync(default), default); }
        catch (Exception e) when (e is IOException or EndOfStreamException) { return 0; } // the peer closed
    }
    var conn = new PeerConnection(ch);
    // Send refuses more than one fragment, so large messages go back the bulk way.
    conn.Received += m =>
    {
        if (MessageCodec.Encode(m).Length > PeerConnection.FragmentSize) _ = conn.SendBulkAsync(m, default).AsTask();
        else conn.Send(m);
    };
    await conn.RunAsync(default);
    return 0;
}

static async Task<int> Connect(string host, int port, string password, bool enhanced, bool raw)
{
    using var client = new TcpClient();
    await client.ConnectAsync(host, port);
    var ch = await Handshake(ct => SecureChannel.ConnectAsync(client.GetStream(), password, ct, enhanced));
    if (ch is null) return 1;
    if (raw)
    {
        while (Console.ReadLine() is { } line)
        {
            await ch.SendAsync(Convert.FromHexString(line), default);
            Console.WriteLine(Hex(await ch.ReceiveAsync(default)));
        }
        await ch.DisposeAsync();
        return 0;
    }
    var conn = new PeerConnection(ch);
    var got = new BlockingCollection<Message>();
    conn.Received += got.Add;
    var run = conn.RunAsync(default);
    while (Console.ReadLine() is { } line)
    {
        conn.Send(MessageCodec.Decode(Convert.FromHexString(line)));
        if (!got.TryTake(out var reply, TimeSpan.FromSeconds(10))) { Console.WriteLine("NO_REPLY"); return 1; }
        Console.WriteLine(Hex(MessageCodec.Encode(reply)));
    }
    await conn.DisposeAsync();
    await run;
    return 0;
}
