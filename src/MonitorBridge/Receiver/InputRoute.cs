using MonitorBridge.Core.Protocol;

namespace MonitorBridge.Receiver;

/// <summary>Sends input straight to SendInput, or to the UAC helper while a consent prompt is open.</summary>
internal sealed class InputRoute : IInputSink
{
    readonly IInputSink _direct, _helper;
    readonly object _gate = new();
    bool _prompt;
    (int X, int Y)? _pos;

    public InputRoute(IInputSink direct, IInputSink helper) { _direct = direct; _helper = helper; }

    IInputSink Active => _prompt ? _helper : _direct;

    /// <summary>May be called from another thread.</summary>
    public void SetPrompt(bool active)
    {
        lock (_gate)
        {
            if (_prompt == active) return;
            _prompt = active;
            // Buttons held before the prompt got their "up" on the other side: let go of them here.
            if (!active) _direct.ReleaseAll();
            if (_pos is { } p) Active.MoveTo(p.X, p.Y);
        }
    }

    public void MoveTo(int osX, int osY) { lock (_gate) { _pos = (osX, osY); Active.MoveTo(osX, osY); } }
    public void Button(MouseButtonKind b, bool down) { lock (_gate) Active.Button(b, down); }
    public void Wheel(bool horizontal, int delta) { lock (_gate) Active.Wheel(horizontal, delta); }
    public void Key(ushort scan, bool extended, bool down, ushort vk = 0) { lock (_gate) Active.Key(scan, extended, down, vk); }
    public void ReleaseAll() { lock (_gate) { _direct.ReleaseAll(); _helper.ReleaseAll(); } }
}
