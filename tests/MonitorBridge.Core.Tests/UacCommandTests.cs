using MonitorBridge.Core.Protocol;
using MonitorBridge.Core.Uac;

namespace MonitorBridge.Core.Tests;

public class UacCommandTests
{
    static UacCommand RoundTrip(UacCommand c)
    {
        var bytes = c.ToBytes();
        Assert.Equal(UacCommand.Size, bytes.Length);
        Assert.True(UacCommand.TryRead(bytes, out var r));
        return r;
    }

    [Fact]
    public void KeyRoundTrips()
    {
        var c = RoundTrip(UacCommand.Key(0x1E, true, false, 0x41));
        Assert.Equal((UacOp.Key, true, false, 0x1E, 0x41), (c.Op, c.Flag1, c.Flag2, c.X, c.Y));
    }

    [Fact]
    public void MoveKeepsNegativeCoordinates()
    {
        var c = RoundTrip(UacCommand.Move(-1920, -5));
        Assert.Equal((UacOp.Move, -1920, -5), (c.Op, c.X, c.Y));
    }

    [Fact]
    public void ButtonRoundTrips()
    {
        var c = RoundTrip(UacCommand.Button(MouseButtonKind.X2, true));
        Assert.Equal((UacOp.Button, (int)MouseButtonKind.X2, true), (c.Op, c.X, c.Flag1));
    }

    [Fact]
    public void WheelRoundTrips()
    {
        var c = RoundTrip(UacCommand.Wheel(true, -120));
        Assert.Equal((UacOp.Wheel, true, -120), (c.Op, c.Flag1, c.X));
    }

    [Fact]
    public void ReleaseAllRoundTrips() => Assert.Equal(UacOp.ReleaseAll, RoundTrip(UacCommand.ReleaseAll()).Op);

    [Theory] // unknown op, missing button, key out of range, flag not 0/1, short frame
    [InlineData(new byte[] { 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0 })]
    [InlineData(new byte[] { 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0 })]
    [InlineData(new byte[] { 2, 1, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0 })]
    [InlineData(new byte[] { 4, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0 })]
    [InlineData(new byte[] { 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0 })]
    [InlineData(new byte[] { 1, 0, 0 })]
    public void RejectsBadFrames(byte[] f) => Assert.False(UacCommand.TryRead(f, out _));
}
