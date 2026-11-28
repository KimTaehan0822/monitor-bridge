using MonitorBridge.Receiver;

namespace MonitorBridge.Core.Tests;

public class InputInjectorTests
{
    [Fact]
    public void RightShift_ReportedAsExtended_IsSentPlain()
    {
        // The game PC's hook flags right Shift as extended; E0 36 maps to no key at all.
        Assert.Equal(((ushort)0x36, false), InputInjector.Normalize(0x36, true));
    }

    [Theory]
    [InlineData(0x1D, true)]  // right Ctrl
    [InlineData(0x38, true)]  // right Alt
    [InlineData(0x2A, false)] // left Shift
    [InlineData(0x36, false)] // right Shift, already plain
    public void OtherKeys_Unchanged(int scan, bool ext) =>
        Assert.Equal(((ushort)scan, ext), InputInjector.Normalize((ushort)scan, ext));

    [Fact]
    public void KeyHook_SkipsOnlyOurOwnInjectedKeys()
    {
        const uint injected = 0x10;
        Assert.True(Host.LowLevelHooks.ShouldHandleKey(0, IntPtr.Zero));                    // a real key press
        Assert.True(Host.LowLevelHooks.ShouldHandleKey(injected, IntPtr.Zero));             // Stream Deck, macro tools
        Assert.False(Host.LowLevelHooks.ShouldHandleKey(injected, InputInjector.Tag));      // our own key-ups
    }
}
