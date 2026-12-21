using MonitorBridge.Core.Uac;

namespace MonitorBridge.Core.Tests;

public class PromptGateTests
{
    [Theory]
    [InlineData("Winlogon", true, true, true)]
    [InlineData("Winlogon", true, false, false)] // locked or Ctrl+Alt+Del while a prompt still runs
    [InlineData("Winlogon", false, false, false)] // lock screen, sign-in screen
    [InlineData("Default", true, true, true)]
    [InlineData("Default", true, false, false)]
    [InlineData("Screen-saver", true, true, false)]
    [InlineData(null, true, true, false)]
    public void Decides(string? desktop, bool running, bool front, bool expected) =>
        Assert.Equal(expected, PromptGate.IsActive(desktop, () => running, () => front));

    [Fact]
    public void DoesNotListProcessesOnTheNormalDesktop() =>
        Assert.False(PromptGate.IsActive("Default", () => throw new Exception("consentRunning"), () => false));
}
