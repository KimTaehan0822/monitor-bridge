using MonitorBridge.UI;

namespace MonitorBridge.Core.Tests;

public class AutoStartPathTests
{
    const string Xml = """
        <?xml version="1.0" encoding="UTF-16"?>
        <Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
          <Actions Context="Author"><Exec><Command>C:\Users\a\Downloads\Monitor-Bridge-v0.5.1\MonitorBridge.exe</Command></Exec></Actions>
        </Task>
        """;

    [Fact]
    public void ReadsTheExeTheTaskRuns() =>
        Assert.Equal(@"C:\Users\a\Downloads\Monitor-Bridge-v0.5.1\MonitorBridge.exe", AutoStart.CommandFromXml(Xml));

    [Fact]
    public void UnreadableTask_GivesNull() => Assert.Null(AutoStart.CommandFromXml("not xml"));

    [Theory]
    [InlineData(@"C:\a\MonitorBridge.exe", @"C:\a\MonitorBridge.exe", true)]
    [InlineData(@"""C:\A\monitorbridge.EXE""", @"C:\a\MonitorBridge.exe", true)] // quoted, other case
    [InlineData(@"C:\Users\a\Downloads\Monitor-Bridge-v0.5.1\MonitorBridge.exe", @"C:\Users\a\Downloads\Monitor-Bridge-v0.6.0\MonitorBridge.exe", false)]
    [InlineData(null, @"C:\a\MonitorBridge.exe", false)]
    public void SamePath(string? command, string exe, bool same) => Assert.Equal(same, AutoStart.SamePath(command, exe));
}
