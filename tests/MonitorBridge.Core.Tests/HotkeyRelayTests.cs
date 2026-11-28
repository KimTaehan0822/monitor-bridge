using MonitorBridge.Core.Config;
using MonitorBridge.Core.Protocol;

namespace MonitorBridge.Core.Tests;

public class HotkeyRelayTests
{
    [Fact]
    public void BeforeTheGamePcSendsItsKeys_NothingFires()
    {
        var r = new HotkeyRelay();
        Assert.Null(r.OnKey(0x91, true));
    }

    [Fact]
    public void LockKey_AsksForLock()
    {
        var r = new HotkeyRelay();
        r.Configure(new HotkeyConfig("Scroll", "Ctrl+Alt+Oem3"));
        Assert.Equal(new HotkeyRequest(false), r.OnKey(0x91, true));
        Assert.Null(r.OnKey(0x91, false));
    }

    [Fact]
    public void QuickKey_AsksForQuickSwitch_OnlyWithItsModifiers()
    {
        var r = new HotkeyRelay();
        r.Configure(new HotkeyConfig("Scroll", "Ctrl+Alt+Oem3"));
        Assert.Null(r.OnKey(0xC0, true));   // ` alone
        Assert.Null(r.OnKey(0xC0, false));
        Assert.Null(r.OnKey(0x11, true));   // Ctrl (generic, as Stream Deck sends it)
        Assert.Null(r.OnKey(0x12, true));   // Alt
        Assert.Equal(new HotkeyRequest(true), r.OnKey(0xC0, true));
    }

    [Fact]
    public void AnEmptyQuickKey_IsOff()
    {
        var r = new HotkeyRelay();
        r.Configure(new HotkeyConfig("Scroll", ""));
        Assert.Equal(new HotkeyRequest(false), r.OnKey(0x91, true));
        Assert.Null(r.OnKey(0xC0, true));
    }
}
