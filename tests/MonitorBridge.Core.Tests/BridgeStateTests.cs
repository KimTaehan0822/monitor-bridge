using MonitorBridge.Core.StreamDeck;

namespace MonitorBridge.Core.Tests;

public class BridgeStateTests
{
    [Fact]
    public void ToJsonLine_Game() =>
        Assert.Equal("{\"connected\":true,\"locked\":false,\"active\":\"game\"}\n", new BridgeState(true, false, false).ToJsonLine());

    [Fact]
    public void ToJsonLine_StreamLocked() =>
        Assert.Equal("{\"connected\":true,\"locked\":true,\"active\":\"stream\"}\n", new BridgeState(true, true, true).ToJsonLine());

    [Fact]
    public void Offline_IsAllFalse() => Assert.Equal(new BridgeState(false, false, false), BridgeState.Offline);

    [Theory]
    [InlineData("{\"press\":\"quick\"}", true)]
    [InlineData("{\"press\":\"lock\"}", false)]
    [InlineData("{\"press\":\"x\"}", null)]
    [InlineData("not json", null)]
    [InlineData("", null)]
    [InlineData("{\"other\":1}", null)]
    [InlineData("{\"press\":1}", null)]
    [InlineData("[1]", null)]
    public void Parse(string line, bool? expected) => Assert.Equal(expected, PressParser.ParseQuick(line));
}
