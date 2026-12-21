using MonitorBridge.Core.Protocol;

namespace MonitorBridge.Receiver;

/// <summary>Somewhere received input can go: SendInput here, or the UAC helper.</summary>
internal interface IInputSink
{
    void MoveTo(int osX, int osY);
    void Button(MouseButtonKind b, bool down);
    void Wheel(bool horizontal, int delta);
    void Key(ushort scan, bool extended, bool down, ushort vk = 0);
    void ReleaseAll();
}
