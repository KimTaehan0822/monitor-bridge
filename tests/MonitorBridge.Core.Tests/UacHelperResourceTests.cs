namespace MonitorBridge.Core.Tests;

public class UacHelperResourceTests
{
    [Fact]
    public void HelperIsEmbeddedAsAnExe()
    {
        using var s = typeof(MonitorBridge.Receiver.InputRoute).Assembly.GetManifestResourceStream("UacHelper");
        Assert.NotNull(s);
        Assert.Equal((byte)'M', s!.ReadByte());
        Assert.Equal((byte)'Z', s.ReadByte());
    }
}
