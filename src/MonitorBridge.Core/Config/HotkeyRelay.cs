using MonitorBridge.Core.Protocol;

namespace MonitorBridge.Core.Config;

/// <summary>
/// Stream PC side: watches its own key events for the game PC's lock and quick-switch keys and turns a press into a
/// request for the game PC. Configure and OnKey may run on different threads.
/// </summary>
public sealed class HotkeyRelay
{
    volatile HotkeyMatcher? _lock, _quick;

    public void Configure(HotkeyConfig c)
    {
        _lock = Hotkey.TryParse(c.Lock, out var l) ? new HotkeyMatcher(l) : null;
        _quick = Hotkey.TryParse(c.Quick, out var q) ? new HotkeyMatcher(q) : null;
    }

    /// <summary>Feed every key event; returns the request to send when a hotkey was pressed, otherwise null.</summary>
    public HotkeyRequest? OnKey(int vk, bool down)
    {
        bool lockHit = _lock?.OnKey(vk, down) == true;
        bool quickHit = _quick?.OnKey(vk, down) == true;
        return lockHit ? new HotkeyRequest(false) : quickHit ? new HotkeyRequest(true) : null;
    }
}
