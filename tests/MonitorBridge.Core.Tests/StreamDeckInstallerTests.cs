using System.IO.Compression;
using System.Text;
using MonitorBridge.Shared;

namespace MonitorBridge.Core.Tests;

public class StreamDeckInstallerTests : IDisposable
{
    readonly string _root = Directory.CreateTempSubdirectory("mb-sd").FullName;
    string Plugins => Path.Combine(_root, "StreamDeck", "Plugins");
    string Ours => Path.Combine(Plugins, StreamDeckInstaller.Uuid + ".sdPlugin");
    public void Dispose() => Directory.Delete(_root, true);

    static Func<Stream> Package(string version, params string[] extraEntries) => () =>
    {
        var ms = new MemoryStream();
        using (var zip = new ZipArchive(ms, ZipArchiveMode.Create, leaveOpen: true))
        {
            void Add(string name, string text)
            {
                using var w = new StreamWriter(zip.CreateEntry(name).Open(), Encoding.UTF8);
                w.Write(text);
            }
            var dir = StreamDeckInstaller.Uuid + ".sdPlugin/";
            Add(dir + "manifest.json", $"{{\"UUID\":\"{StreamDeckInstaller.Uuid}\",\"Version\":\"{version}\"}}");
            Add(dir + "bin/plugin.js", "// plugin");
            foreach (var e in extraEntries) Add(e, "x");
        }
        ms.Position = 0;
        return ms;
    };

    StreamDeckInstaller Installer(string version = "0.5.0.0", params string[] extra)
    {
        Directory.CreateDirectory(Plugins);
        return new StreamDeckInstaller(Plugins, Package(version, extra));
    }

    [Fact]
    public void InstallExtractsPluginFolder()
    {
        var i = Installer();
        i.Install();
        Assert.True(File.Exists(Path.Combine(Ours, "manifest.json")));
        Assert.True(File.Exists(Path.Combine(Ours, "bin", "plugin.js")));
        Assert.Equal("0.5.0.0", i.InstalledVersion());
        Assert.Equal(i.PackagedVersion(), i.InstalledVersion());
    }

    [Fact]
    public void InstallReplacesOldFiles()
    {
        var i = Installer();
        Directory.CreateDirectory(Ours);
        File.WriteAllText(Path.Combine(Ours, "old.txt"), "old");
        i.Install();
        Assert.False(File.Exists(Path.Combine(Ours, "old.txt")));
    }

    [Fact]
    public void UninstallRemovesOnlyOurFolder()
    {
        var i = Installer();
        var other = Path.Combine(Plugins, "com.other.sdPlugin");
        Directory.CreateDirectory(other);
        i.Install();
        i.Uninstall();
        Assert.False(Directory.Exists(Ours));
        Assert.True(Directory.Exists(other));
        i.Uninstall(); // nothing there: no error
    }

    [Fact]
    public void EnsureCurrent()
    {
        Assert.True(Installer("0.5.0.0").EnsureCurrent()); // turned on but missing (a failed first install): install
        Assert.True(Directory.Exists(Ours));
        Assert.False(Installer("0.5.0.0").EnsureCurrent());
        var newer = Installer("0.5.1.0");
        Assert.True(newer.EnsureCurrent());
        Assert.Equal("0.5.1.0", newer.InstalledVersion());
    }

    [Fact]
    public void UninstallWaitsForFilesStillInUse()
    {
        // The Stream Deck plugin's node process can still hold its log file for a moment after the app is closed.
        var i = Installer();
        i.Install();
        var held = new FileStream(Path.Combine(Ours, "bin", "plugin.js"), FileMode.Open, FileAccess.Read, FileShare.None);
        _ = Task.Delay(700).ContinueWith(_ => held.Dispose());
        i.Uninstall();
        Assert.False(Directory.Exists(Ours));
    }

    [Fact]
    public void RejectsEntriesOutsideFolder()
    {
        var i = Installer("0.5.0.0", StreamDeckInstaller.Uuid + ".sdPlugin/../evil.txt");
        Assert.Throws<InvalidDataException>(i.Install);
        Assert.False(File.Exists(Path.Combine(Plugins, "evil.txt")));
    }

    [Fact]
    public void StreamDeckPresentFollowsParentFolder()
    {
        var i = new StreamDeckInstaller(Plugins, Package("0.5.0.0"));
        Assert.False(i.StreamDeckPresent);
        Directory.CreateDirectory(Path.Combine(_root, "StreamDeck"));
        Assert.True(i.StreamDeckPresent);
    }

    [Fact]
    public void EmbeddedPluginMatchesAppVersion()
    {
        var i = new StreamDeckInstaller(Plugins, StreamDeckInstaller.Embedded);
        var v = typeof(StreamDeckInstaller).Assembly.GetName().Version!;
        Assert.Equal($"{v.Major}.{v.Minor}.{v.Build}.0", i.PackagedVersion());
    }
}
