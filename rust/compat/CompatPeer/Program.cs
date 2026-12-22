using MonitorBridge.Core.Config;
using MonitorBridge.Core.Layout;
using MonitorBridge.Core.Protocol;

// Test helper for the Rust rewrite: runs the real C# code so Rust tests can compare against it.
return args switch
{
    ["encode-samples"] => EncodeSamples(),
    ["config-read", var path] => ConfigRead(path),
    _ => Usage(),
};

static int Usage()
{
    Console.Error.WriteLine("usage: CompatPeer encode-samples | config-read <path>");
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
