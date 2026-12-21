using System.Net;
using System.Net.Sockets;
using MonitorBridge.Core.Config;
using MonitorBridge.Host;
using MonitorBridge.Receiver;
using MonitorBridge.Shared;

namespace MonitorBridge.UI;

/// <summary>Tray icon, menu and the lifetime of the running service.</summary>
internal sealed class TrayContext : ApplicationContext
{
    readonly SynchronizationContext _ui = new WindowsFormsSynchronizationContext();
    readonly NotifyIcon _icon = new();
    readonly Icon _connected = Icons.Make(ColorTranslator.FromHtml("#1F8A84"));
    readonly Icon _disconnected = Icons.Make(Color.Gray);
    readonly Icon _locked = Icons.Make(ColorTranslator.FromHtml("#C98A00"), locked: true);
    AppConfig _cfg;
    HostService? _host;
    ReceiverService? _receiver;
    SettingsForm? _settings;
    ClipboardSync? _clipboard;
    // One for the app's lifetime, so the Stream Deck plugin stays connected when settings restart the services.
    readonly StreamDeckPipe _pipe = new(StreamDeckPipe.DefaultName);
    // Lives as long as the app, like the Stream Deck pipe: saving settings does not restart the helper.
    UacLink? _uac;
    readonly Lazy<UacHelperSetup> _uacSetup = new(UacHelperSetup.ForThisPc);
    readonly System.Windows.Forms.Timer _tick = new() { Interval = 1000 };
    string _statusText = "Monitor Bridge";
    Core.Net.PeerConnection? _lastConn;
    long _finishedAt;
    string? _clickPath; // what clicking the current balloon opens
    bool _clickRestart; // clicking the current balloon restarts as admin
    bool _adminNotified; // the not-admin balloon is shown once per run
    bool _started; // services ran once: later restarts (settings saved) keep the lock off
    IDisposable? _pasteChannel;
    bool _asking; // one paste question at a time (several selected folders launch several requests)
    string? _peerBuild;     // what the other PC runs, once it told us on this connection
    bool _buildWarned;      // the mismatch notice is shown once per connection
    string PeerName => _cfg.Role == Role.Host ? "송출컴" : "게임컴";

    public TrayContext(AppConfig cfg)
    {
        _cfg = cfg;
        _pipe.Pressed += q => { if (_host is { } h) h.PressFromStreamDeck(q); else _receiver?.PressFromStreamDeck(q); };
        _pipe.Start();
        if (cfg.StreamDeckPlugin) UpdateStreamDeck(); // a new Monitor Bridge brings a new plugin
        _icon.Icon = _disconnected;
        _icon.Text = "Monitor Bridge";
        _icon.ContextMenuStrip = new ContextMenuStrip();
        var limit = new ToolStripMenuItem { Enabled = false };
        var speed = new ToolStripMenuItem { Enabled = false };
        var version = new ToolStripMenuItem { Enabled = false };
        _icon.ContextMenuStrip.Opening += (_, _) => version.Text = _peerBuild is null || _peerBuild == BuildInfo.Build
            ? $"버전: {BuildInfo.Build}"
            : $"버전: 이 PC {BuildInfo.Build} · 상대 PC {_peerBuild} (서로 달라요)";
        _icon.ContextMenuStrip.Items.Add(version);
        // Only shown without admin rights: say so and offer the fix right there.
        var adminLine = new ToolStripMenuItem(AdminNotice.TrayLine) { Enabled = false };
        var adminRestart = new ToolStripMenuItem(AdminNotice.RestartText, null, (_, _) => RestartElevated());
        _icon.ContextMenuStrip.Opening += (_, _) => adminLine.Visible = adminRestart.Visible = !AutoStart.IsAdmin();
        _icon.ContextMenuStrip.Items.Add(adminLine);
        _icon.ContextMenuStrip.Items.Add(adminRestart);
        _icon.ContextMenuStrip.Items.Add(limit);
        _icon.ContextMenuStrip.Items.Add(speed);
        _icon.ContextMenuStrip.Items.Add(new ToolStripSeparator());
        // Read on every open: the limit changes when settings are saved.
        _icon.ContextMenuStrip.Opening += (_, _) => limit.Text = _clipboard?.PeerLimitMB is { } peer
            ? $"파일 복사 한도: 이 PC {_cfg.FileSizeLimitMB:N0}MB · 상대 PC {peer:N0}MB (최대 {SettingsForm.MaxFileLimitMB:N0}MB)"
            : $"파일 복사 한도: {_cfg.FileSizeLimitMB:N0}MB (최대 {SettingsForm.MaxFileLimitMB:N0}MB)";
        _icon.ContextMenuStrip.Opening += (_, _) =>
        {
            int own = _cfg.FileSpeedLimitMBps;
            speed.Text = _clipboard?.PeerSpeedMBps is { } peer && peer != own
                ? $"파일 전송 속도: 이 PC {Core.Files.TransferProgress.SpeedText(own)} · 상대 PC {Core.Files.TransferProgress.SpeedText(peer)} → {Core.Files.TransferProgress.SpeedText(Core.Files.TransferProgress.EffectiveSpeed(own, peer))}"
                : $"파일 전송 속도: {Core.Files.TransferProgress.SpeedText(own)}";
        };
        var cancelItem = new ToolStripMenuItem("파일 전송 취소", null, (_, _) => CancelTransfer());
        _icon.ContextMenuStrip.Opening += (_, _) => cancelItem.Enabled = _clipboard?.Progress?.State == Core.Files.TransferState.Running;
        _icon.ContextMenuStrip.Items.Add("파일 전송 보기", null, (_, _) => ShowTransfer());
        _icon.ContextMenuStrip.Items.Add(cancelItem);
        _icon.ContextMenuStrip.Items.Add(new ToolStripSeparator());
        _icon.ContextMenuStrip.Items.Add("설정", null, (_, _) => ShowSettings());
        _icon.ContextMenuStrip.Items.Add("종료", null, (_, _) => Exit());
        _icon.DoubleClick += (_, _) => ShowSettings();
        // One click shows the transfer window, but only while there is a transfer to look at.
        _icon.MouseClick += (_, e) => { if (e.Button == MouseButtons.Left && VisibleProgress() is not null) ShowTransfer(); };
        _icon.BalloonTipClicked += (_, _) =>
        {
            if (_clickRestart) { RestartElevated(); return; }
            if (_clickPath is null) { if (VisibleProgress() is not null) ShowTransfer(); return; }
            try { System.Diagnostics.Process.Start("explorer.exe", $"/select,\"{_clickPath}\""); }
            catch (Exception e) { Log.Error(e); }
        };
        try { ShellMenu.Register(Environment.ProcessPath!); }
        catch (Exception e) { Log.Error(e); } // the right-click item is a convenience; never block startup
        _pasteChannel = PasteChannel.Start(PasteChannel.DefaultDir, folder => OnUi(() => OnPaste(folder)));
        _icon.Visible = true;
        _tick.Tick += (_, _) => OnTick();
        _tick.Start();
        if (cfg.PasswordUnreadable)
            Notify("저장된 비밀번호를 이 PC에서 열 수 없어요(다른 PC나 다른 윈도우 계정에서 옮겨 온 설정). 비밀번호를 다시 입력해 주세요.");
        FixAutoStartPath();
        if (string.IsNullOrEmpty(cfg.Password) || (cfg.EnhancedSecurity && cfg.Password.Length < AppConfig.EnhancedMinPassword))
            _ui.Post(_ => ShowSettings(), null);
        else StartServices();
    }

    /// <summary>A new version unzipped into another folder: point Windows' logon start at this exe, not the old one.</summary>
    void FixAutoStartPath()
    {
        if (!AutoStart.IsEnabled() || AutoStart.PointsHere()) return;
        if (AutoStart.IsAdmin() && AutoStart.ApplyElevated(true)) { Log.Info("autostart now runs this exe"); return; }
        Notify("윈도우가 켜질 때 예전 폴더의 Monitor Bridge가 실행돼요. 설정 창에서 저장을 누르면 지금 이 프로그램으로 바꿔요.");
    }

    /// <summary>Restart as admin; this instance exits once the new one is starting.</summary>
    void RestartElevated()
    {
        if (AutoStart.RestartElevated()) Exit();
        else Notify("관리자 권한으로 다시 켜지 않았어요.");
    }

    void StartServices()
    {
        try
        {
            _clipboard = new ClipboardSync(() => (_host?.Connection ?? _receiver?.Connection), () => (long)_cfg.FileSizeLimitMB * 1024 * 1024,
                () => _cfg.FileSpeedLimitMBps, PeerName, Notify);
            _clipboard.PeerBuild += b => OnUi(() => OnPeerBuild(b));
            _clipboard.Saved += (paths, dest) =>
            {
                if (paths.Count == 0) return;
                var name = Path.GetFileName(paths[0]) + (paths.Count > 1 ? $" 외 {paths.Count - 1}개" : "");
                _clickPath = paths[0];
                _clickRestart = false;
                _icon.ShowBalloonTip(5000, "Monitor Bridge", $"다 받았어요: {name} → {dest}. 누르면 폴더를 열어요.", ToolTipIcon.Info);
            };
            if (_cfg.Role == Role.Host)
            {
                CloseUacLink(); // turned into the game PC: its prompts take its own mouse
                _host = new HostService(_cfg, Notify);
                _host.StatusChanged += s => OnUi(() => SetStatus(s));
                _host.BridgeStateChanged += _pipe.Publish;
                _host.MessageReceived += _clipboard.OnMessage;
                _host.Ripple += (x, y) => OnUi(() => RippleWindow.Play(x, y));
                _host.Start(_cfg.StartLocked && !_started);
            }
            else
            {
                SyncUacLink();
                _receiver = new ReceiverService(_cfg, Notify, _uac);
                _receiver.ConnectedChanged += c => OnUi(() => SetStatus(c ? HostStatus.Connected : HostStatus.Disconnected));
                _receiver.BridgeStateChanged += _pipe.Publish;
                _receiver.MessageReceived += _clipboard.OnMessage;
                // The game PC already moved the cursor here with CursorEnter.
                _receiver.MessageReceived += m => { if (m is Core.Protocol.Highlight) OnUi(() => { Native.Win32.GetCursorPos(out var p); RippleWindow.Play(p.X, p.Y); }); };
                _receiver.Start();
                SetStatus(HostStatus.Disconnected);
            }
            _started = true;
            if (!AutoStart.IsAdmin() && !_adminNotified)
            {
                _adminNotified = true;
                Log.Info("not elevated: admin windows (games, installers) will not see our input");
                OnUi(() =>
                {
                    _clickPath = null;
                    _clickRestart = true;
                    _icon.ShowBalloonTip(10000, "Monitor Bridge", AdminNotice.Balloon(_cfg.Role), ToolTipIcon.Warning);
                });
            }
        }
        catch (SocketException e)
        {
            Log.Error(e);
            Notify($"포트 {_cfg.Port}을(를) 열지 못했어요. 다른 프로그램이 쓰고 있는지 확인하거나 설정에서 포트를 바꿔 주세요.");
        }
    }

    /// <summary>The UAC helper link exists only on an elevated stream PC with the setting on.</summary>
    void SyncUacLink()
    {
        bool want = _cfg.Role == Role.Receiver && AutoStart.IsAdmin() && _uacSetup.Value.IsInstalled();
        if (want && _uac is null)
        {
            int session = System.Diagnostics.Process.GetCurrentProcess().SessionId;
            _uac = new UacLink(UacLink.DefaultName, () => _uacSetup.Value.UpdateAndStart(session),
                new System.Security.Principal.SecurityIdentifier(System.Security.Principal.WellKnownSidType.LocalSystemSid, null),
                Notify, TimeSpan.FromSeconds(5));
            _uac.Start();
        }
        else if (!want) CloseUacLink();
    }

    void CloseUacLink()
    {
        _uac?.Dispose();
        _uac = null;
    }

    void StopServices()
    {
        _host?.Dispose();
        _receiver?.Dispose();
        _clipboard?.Dispose();
        _clipboard = null;
        _host = null;
        _receiver = null;
        _pipe.Publish(Core.StreamDeck.BridgeState.Offline);
    }

    void SetStatus(HostStatus s)
    {
        var role = _cfg.Role == Role.Host ? "게임컴" : "송출컴";
        (_icon.Icon, _statusText) = s switch
        {
            HostStatus.Connected => (_connected, $"Monitor Bridge ({role}) - 연결됨"),
            HostStatus.Locked => (_locked, $"Monitor Bridge ({role}) - 커서 가둠"),
            _ => (_disconnected, $"Monitor Bridge ({role}) - 연결 기다리는 중"),
        };
        _icon.Text = Core.Files.TransferProgress.Tooltip(_statusText, VisibleProgress()?.Describe());
    }

    /// <summary>Every second: notice connection changes and refresh the transfer line in the tray tooltip.</summary>
    void OnTick()
    {
        var conn = _host?.Connection ?? _receiver?.Connection;
        if (conn is { IsClosed: true }) conn = null;
        // Compare the connection object, not a flag: a drop and reconnect inside one second is still a new link.
        if (!ReferenceEquals(conn, _lastConn))
        {
            if (_lastConn is not null) _clipboard?.OnDisconnected();
            _peerBuild = null;
            _buildWarned = false;
            _lastConn = conn;
            if (conn is not null) _clipboard?.SendSettings();
        }
        _icon.Text = Core.Files.TransferProgress.Tooltip(_statusText, VisibleProgress()?.Describe());
    }

    /// <summary>The running transfer, or a finished one for a minute so people can see how it ended.</summary>
    Core.Files.TransferProgress? VisibleProgress()
    {
        var p = _clipboard?.Progress;
        if (p is null || p.State == Core.Files.TransferState.Running) { _finishedAt = 0; return p; }
        long now = Environment.TickCount64;
        if (_finishedAt == 0) _finishedAt = now;
        return now - _finishedAt < 60_000 ? p : null;
    }

    /// <summary>Different builds keep working for mouse and keyboard (unknown messages are skipped); say so once.</summary>
    void OnPeerBuild(string build)
    {
        _peerBuild = build;
        if (build != BuildInfo.Build) Log.Info($"peer runs {build}, this PC runs {BuildInfo.Build}");
        if (build == BuildInfo.Build || _buildWarned) return;
        _buildWarned = true;
        Notify($"두 PC의 Monitor Bridge 버전이 달라요. 이 PC: {BuildInfo.Build}, 상대 PC: {build}. 키보드·마우스는 그대로 쓸 수 있지만 일부 기능이 동작하지 않을 수 있어요. 두 PC를 같은 버전으로 맞춰 주세요.");
    }

    void ShowTransfer() =>
        TransferWindow.ShowOrFocus(() => _clipboard?.Progress, () => _clipboard?.CancelAll() ?? false);

    void CancelTransfer() => _clipboard?.CancelAll();

    /// <summary>Right-click "붙여넣기" in Explorer landed here with the folder it was used on.</summary>
    void OnPaste(string folder)
    {
        if (_asking) return;
        if (!Directory.Exists(folder))
        {
            // Quick access, libraries and similar views pass a virtual location, not a folder.
            Notify("이 위치에는 붙여넣을 수 없어요. 일반 폴더나 바탕화면에서 우클릭해 주세요.");
            return;
        }
        if (_clipboard?.Pending is not { } offer)
        {
            Notify("상대 PC에서 복사한 파일이 없어요. 상대 PC에서 파일을 먼저 복사(Ctrl+C)해 주세요.");
            return;
        }
        bool yes;
        _asking = true;
        try { yes = PasteConfirm.Ask(PeerName, offer, folder); }
        finally { _asking = false; }
        if (!yes || _clipboard is null) return;
        switch (_clipboard.Request(folder, offer.Id))
        {
            case RequestResult.Changed: Notify("그 사이에 상대 PC에서 다른 파일을 복사했어요. 다시 우클릭해서 가져와 주세요."); break;
            case RequestResult.NotConnected: Notify($"{PeerName}과 연결되어 있지 않아서 가져올 수 없어요. 연결된 뒤에 다시 가져와 주세요."); break;
            case RequestResult.Busy: Notify("이미 파일을 주고받는 중이에요. 끝나거나 취소한 뒤에 다시 가져와 주세요."); break;
            case RequestResult.TooBig: Notify("파일이 복사 한도보다 커서 가져올 수 없어요. 두 PC 설정의 파일 복사 한도를 확인해 주세요."); break;
            case RequestResult.NothingOffered: Notify("상대 PC에서 복사한 파일이 없어요. 상대 PC에서 파일을 먼저 복사(Ctrl+C)해 주세요."); break;
        }
    }

    StreamDeckInstaller StreamDeck() => new(StreamDeckInstaller.DefaultPluginsRoot, StreamDeckInstaller.Embedded);

    // Plugin installs, updates and removals run one at a time (a quick on-off-on in settings queues up).
    Task _streamDeckWork = Task.CompletedTask;
    readonly object _streamDeckGate = new();

    void QueueStreamDeck(Action work, string failure)
    {
        lock (_streamDeckGate)
            _streamDeckWork = _streamDeckWork.ContinueWith(_ =>
            {
                try { work(); }
                catch (Exception e) { Log.Error(e); Notify(failure + e.Message); }
            }, TaskScheduler.Default);
    }

    /// <summary>Setting on: a new Monitor Bridge (or a failed first install) brings the plugin up to date.</summary>
    void UpdateStreamDeck() => QueueStreamDeck(() =>
    {
        var sd = StreamDeck();
        if (sd.InstalledVersion() != sd.PackagedVersion()) StreamDeckInstaller.WithStreamDeckClosed(() => sd.EnsureCurrent());
    }, "스트림덱 플러그인을 설치하지 못했어요: ");

    /// <summary>The settings checkbox changed: install or remove the plugin with the Stream Deck app closed.</summary>
    void SetStreamDeck(bool on) => QueueStreamDeck(
        () => StreamDeckInstaller.WithStreamDeckClosed(on ? StreamDeck().Install : StreamDeck().Uninstall),
        on ? "스트림덱 플러그인을 설치하지 못했어요: " : "스트림덱 플러그인을 지우지 못했어요: ");

    void Notify(string text) => OnUi(() => { _clickPath = null; _clickRestart = false; _icon.ShowBalloonTip(5000, "Monitor Bridge", text, ToolTipIcon.Info); });

    void OnUi(Action a) => _ui.Post(_ => a(), null);

    void ShowSettings()
    {
        if (_settings is not null) { _settings.Activate(); return; }
        var layout = _host?.Layout ?? (_cfg.Role == Role.Host || _receiver is null
            ? new Core.Layout.VirtualLayout(MonitorEnumerator.GetMonitors(), _cfg.Placements)
            : null);
        _settings = new SettingsForm(_cfg, layout, MonitorEnumerator.PcId, _host?.Connection is not null,
            () => _clipboard?.PeerLimitMB, VisibleProgress, () => _clipboard?.PeerSpeedMBps);
        _settings.CapturingKeys += on => _host?.SuspendHotkeys(on);
        if (_cfg.Role == Role.Receiver || string.IsNullOrEmpty(_cfg.Password)) _settings.ShowLocalAddresses($"이 PC의 IP: {string.Join(", ", LocalAddresses())}  (게임컴 설정의 '송출컴 IP'에 넣으세요)");
        try
        {
            var answer = _settings.ShowDialog();
            if (_settings.RestartRequested) { RestartElevated(); return; } // nothing saved
            if (answer != DialogResult.OK || _settings.Result is null) return;
            var next = _settings.Result;
            if (!AutoStart.Set(next.AutoStart)) // also moves an existing logon start to this exe
            {
                next.AutoStart = AutoStart.IsEnabled();
                Notify("자동 실행 설정을 바꾸지 못했어요. 관리자 권한 확인 창에서 '예'를 눌러야 해요.");
            }
            if (next.StreamDeckPlugin != _cfg.StreamDeckPlugin) SetStreamDeck(next.StreamDeckPlugin);
            bool uacChanged = next.Role == Role.Receiver && _settings.UacHelper != _uacSetup.Value.IsInstalled();
            if (uacChanged)
            {
                if (!_settings.UacHelper) CloseUacLink(); // the helper ends with its pipe; then its files can go
                if (!_uacSetup.Value.Set(_settings.UacHelper))
                    Notify("사용자 계정 컨트롤 창 설정을 바꾸지 못했어요. 관리자 권한 확인 창에서 '예'를 눌러야 해요.");
            }
            if (_clipboard is not null && SameConnection(_cfg, next) && !uacChanged)
            {
                // Nothing the link depends on changed: apply in place and keep the connection.
                // The services hold this same _cfg object, so update it rather than replacing it.
                _cfg.FileSizeLimitMB = next.FileSizeLimitMB;
                _cfg.FileSpeedLimitMBps = next.FileSpeedLimitMBps;
                _cfg.AutoStart = next.AutoStart;
                _cfg.HideReceiverCursor = next.HideReceiverCursor;
                _cfg.StreamDeckPlugin = next.StreamDeckPlugin;
                _cfg.StartLocked = next.StartLocked;
                if (!next.HideReceiverCursor) CursorHider.Restore(); // turned off while hidden: show it now
                if (_host is not null) _host.ApplyLayout(next.Placements);
                else _cfg.Placements = next.Placements;
                _cfg.Save(AppConfig.DefaultPath);
                _clipboard.SendSettings();
                return;
            }
            next.Save(AppConfig.DefaultPath);
            StopServices();
            _cfg = next;
            StartServices();
        }
        catch (Exception e)
        {
            Log.Error(e);
            Notify("설정을 저장하지 못했어요: " + e.Message);
        }
        finally
        {
            _host?.SuspendHotkeys(false); // never leave hotkeys paused, however the window closed
            _settings.Dispose();
            _settings = null;
        }
    }

    static bool SameConnection(AppConfig a, AppConfig b) =>
        a.Role == b.Role && a.ReceiverAddress == b.ReceiverAddress && a.Port == b.Port && a.Password == b.Password
        && a.EnhancedSecurity == b.EnhancedSecurity
        && a.LockHotkey == b.LockHotkey && a.QuickSwitchHotkey == b.QuickSwitchHotkey;

    static IEnumerable<string> LocalAddresses()
    {
        try
        {
            return Dns.GetHostAddresses(Dns.GetHostName())
                .Where(a => a.AddressFamily == AddressFamily.InterNetwork && !IPAddress.IsLoopback(a))
                .Select(a => a.ToString());
        }
        catch (SocketException) { return new[] { "알 수 없음" }; }
    }

    void Exit()
    {
        _tick.Stop();
        _pasteChannel?.Dispose();
        StopServices();
        CloseUacLink();
        _pipe.Dispose();
        CursorHider.Restore();
        _icon.Visible = false;
        ExitThread();
    }
}

internal static class Icons
{
    /// <summary>Sizes in the exe icon (Explorer, taskbar, Alt+Tab at any display scale).</summary>
    public static readonly int[] IcoSizes = { 16, 20, 24, 32, 40, 48, 64, 256 };

    // Drawn on a 32x32 grid: a mouse cursor crossing between two monitors.
    static readonly PointF[] Cursor =
        { new(13, 9), new(13, 24), new(16.6f, 20.6f), new(19.3f, 26.4f), new(21.6f, 25.3f), new(18.9f, 19.6f), new(23.6f, 19.4f) };

    /// <summary>Tray icon; a padlock badge when the cursor is locked.</summary>
    public static Icon Make(Color c, bool locked = false)
    {
        using var bmp = Render(32, c, locked);
        return Icon.FromHandle(bmp.GetHicon());
    }

    public static Bitmap Render(int size, Color c, bool locked = false)
    {
        var bmp = new Bitmap(size, size);
        using var g = Graphics.FromImage(bmp);
        g.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
        g.ScaleTransform(size / 32f, size / 32f);
        using var b = new SolidBrush(c);
        using var screen = new Pen(c, 2.4f) { LineJoin = System.Drawing.Drawing2D.LineJoin.Round };
        foreach (float x in new[] { 1.5f, 18.5f })
        {
            using var r = RoundRect(x, 8, 12, 11, 1.8f);
            g.DrawPath(screen, r);
            g.FillRectangle(b, x + 4, 21, 4, 3);
        }
        using var outline = new Pen(Color.White, 1.2f) { LineJoin = System.Drawing.Drawing2D.LineJoin.Round };
        g.FillPolygon(b, Cursor);
        g.DrawPolygon(outline, Cursor);
        if (locked)
        {
            using var ring = new Pen(Color.White, 1.5f);
            using var shackle = new Pen(Color.White, 1.2f);
            g.FillEllipse(b, 18.5f, 18.5f, 13, 13);
            g.DrawEllipse(ring, 18.5f, 18.5f, 13, 13);
            g.FillRectangle(Brushes.White, 22, 24, 6, 4.5f);
            g.DrawArc(shackle, 23.3f, 21.2f, 3.4f, 3.4f, 180, 180);
            g.DrawLine(shackle, 23.3f, 22.9f, 23.3f, 24);
            g.DrawLine(shackle, 26.7f, 22.9f, 26.7f, 24);
        }
        return bmp;
    }

    static System.Drawing.Drawing2D.GraphicsPath RoundRect(float x, float y, float w, float h, float r)
    {
        var p = new System.Drawing.Drawing2D.GraphicsPath();
        p.AddArc(x, y, 2 * r, 2 * r, 180, 90);
        p.AddArc(x + w - 2 * r, y, 2 * r, 2 * r, 270, 90);
        p.AddArc(x + w - 2 * r, y + h - 2 * r, 2 * r, 2 * r, 0, 90);
        p.AddArc(x, y + h - 2 * r, 2 * r, 2 * r, 90, 90);
        p.CloseFigure();
        return p;
    }

    /// <summary>Writes a multi-size .ico: 256 as PNG, smaller sizes as 32-bit bitmaps (what every reader understands).</summary>
    public static void WriteIco(string path, Color c)
    {
        var pngs = IcoSizes.Select(s =>
        {
            using var bmp = Render(s, c);
            using var ms = new MemoryStream();
            if (s >= 256) bmp.Save(ms, System.Drawing.Imaging.ImageFormat.Png);
            else WriteDib(new BinaryWriter(ms), bmp);
            return ms.ToArray();
        }).ToArray();
        using var w = new BinaryWriter(File.Create(path));
        w.Write((ushort)0); w.Write((ushort)1); w.Write((ushort)pngs.Length);
        int offset = 6 + 16 * pngs.Length;
        for (int i = 0; i < pngs.Length; i++)
        {
            byte dim = (byte)(IcoSizes[i] >= 256 ? 0 : IcoSizes[i]); // 0 means 256
            w.Write(dim); w.Write(dim); w.Write((byte)0); w.Write((byte)0);
            w.Write((ushort)1); w.Write((ushort)32); w.Write(pngs[i].Length); w.Write(offset);
            offset += pngs[i].Length;
        }
        foreach (var p in pngs) w.Write(p);
    }

    /// <summary>Icon bitmap: header with doubled height, BGRA rows bottom-up, then an all-clear AND mask (alpha does the work).</summary>
    static void WriteDib(BinaryWriter w, Bitmap bmp)
    {
        int s = bmp.Width, maskRow = (s + 31) / 32 * 4;
        w.Write(40); w.Write(s); w.Write(s * 2); w.Write((ushort)1); w.Write((ushort)32);
        w.Write(0); w.Write(s * s * 4 + maskRow * s); w.Write(0); w.Write(0); w.Write(0); w.Write(0);
        for (int y = s - 1; y >= 0; y--)
            for (int x = 0; x < s; x++)
            {
                var p = bmp.GetPixel(x, y);
                w.Write(p.B); w.Write(p.G); w.Write(p.R); w.Write(p.A);
            }
        w.Write(new byte[maskRow * s]);
        w.Flush();
    }
}
