using MonitorBridge.Shared;

namespace MonitorBridge.Core.Tests;

public sealed class UacHelperSetupTests : IDisposable
{
    readonly string _root = Path.Combine(Path.GetTempPath(), "MBUacSetup." + Guid.NewGuid().ToString("N"));
    readonly string _dir;
    readonly List<string[]> _calls = new();
    readonly Dictionary<string, int> _codes = new() { ["query"] = 1060 };
    static readonly byte[] Embedded = { (byte)'M', (byte)'Z', 1, 2, 3 };

    public UacHelperSetupTests()
    {
        Directory.CreateDirectory(_root);
        _dir = Path.Combine(_root, "Monitor Bridge");
    }

    string Exe => Path.Combine(_dir, "MonitorBridge.UacHelper.exe");

    UacHelperSetup Setup() => new(_dir, Embedded, args =>
    {
        lock (_calls) _calls.Add(args);
        return _codes.TryGetValue(args[0], out var c) ? c : 0;
    });

    string[] Verbs => _calls.Select(c => c[0]).ToArray();

    [Fact]
    public void OnWritesHelperAndCreatesService()
    {
        Assert.True(Setup().ApplyElevated(true));
        Assert.Equal(Embedded, File.ReadAllBytes(Exe));
        var create = Assert.Single(_calls, c => c[0] == "create");
        Assert.Equal(new[] { "create", "MonitorBridgeUac", "binPath=", $"\"{Exe}\" --service", "start=", "demand", "obj=", "LocalSystem" }, create);
    }

    [Fact]
    public void OnFailsWhenCreateFails()
    {
        _codes["create"] = 5;
        Assert.False(Setup().ApplyElevated(true));
        Assert.False(File.Exists(Exe));
        Assert.False(Directory.Exists(_dir));
    }

    [Fact]
    public void OffRemovesOnlyOurFile()
    {
        Directory.CreateDirectory(_dir);
        File.WriteAllBytes(Exe, Embedded);
        File.WriteAllText(Path.Combine(_dir, "keep.txt"), "x");
        Assert.True(Setup().ApplyElevated(false));
        Assert.False(File.Exists(Exe));
        Assert.True(File.Exists(Path.Combine(_dir, "keep.txt")));
        Assert.Contains("delete", Verbs);
    }

    [Fact]
    public void OffRemovesEmptyFolder()
    {
        Directory.CreateDirectory(_dir);
        File.WriteAllBytes(Exe, Embedded);
        Assert.True(Setup().ApplyElevated(false));
        Assert.False(Directory.Exists(_dir));
    }

    [Fact]
    public void UpdateReplacesDifferentHelper()
    {
        Directory.CreateDirectory(_dir);
        File.WriteAllBytes(Exe, new byte[] { 9, 9 });
        Assert.True(Setup().UpdateAndStart(3));
        Assert.Equal(Embedded, File.ReadAllBytes(Exe));
        Assert.Equal(new[] { "stop", "start" }, Verbs);
    }

    [Fact]
    public void SameHelperIsNotStopped()
    {
        Directory.CreateDirectory(_dir);
        File.WriteAllBytes(Exe, Embedded);
        _codes["start"] = 1056; // already running
        Assert.True(Setup().UpdateAndStart(3));
        Assert.Equal(new[] { "start", "MonitorBridgeUac", "3" }, Assert.Single(_calls));
    }

    [Fact]
    public void UpdateWaitsForLockedFile()
    {
        Directory.CreateDirectory(_dir);
        File.WriteAllBytes(Exe, new byte[] { 9, 9 });
        var locked = new FileStream(Exe, FileMode.Open, FileAccess.Read, FileShare.None);
        var release = Task.Delay(1000).ContinueWith(_ => locked.Dispose());
        Assert.True(Setup().UpdateAndStart(3));
        release.Wait();
        Assert.Equal(Embedded, File.ReadAllBytes(Exe));
    }

    public void Dispose()
    {
        try { Directory.Delete(_root, true); } catch (IOException) { }
    }
}
