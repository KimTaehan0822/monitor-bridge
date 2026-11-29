using System.Diagnostics;
using System.IO.Compression;
using System.Text.Json;

namespace MonitorBridge.Shared;

/// <summary>Puts the Stream Deck plugin packed inside this exe into the Stream Deck app's plugin folder, or removes it.</summary>
internal sealed class StreamDeckInstaller
{
    public const string Uuid = "com.haeunga0822.monitor-bridge";

    public static string DefaultPluginsRoot =>
        Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "Elgato", "StreamDeck", "Plugins");

    /// <summary>The packed plugin (a .streamDeckPlugin zip) embedded by MonitorBridge.csproj.</summary>
    public static Stream Embedded() =>
        typeof(StreamDeckInstaller).Assembly.GetManifestResourceStream("StreamDeckPlugin")
        ?? throw new InvalidOperationException("the Stream Deck plugin is not embedded in this build");

    readonly string _root;
    readonly Func<Stream> _package;
    string Folder => Path.Combine(_root, Uuid + ".sdPlugin");

    public StreamDeckInstaller(string pluginsRoot, Func<Stream> package)
    {
        _root = pluginsRoot;
        _package = package;
    }

    /// <summary>The Stream Deck app keeps its data next to the plugin folder: no such folder, no app.</summary>
    public bool StreamDeckPresent => Directory.Exists(Path.GetDirectoryName(Path.TrimEndingDirectorySeparator(_root)));

    public string? InstalledVersion()
    {
        var path = Path.Combine(Folder, "manifest.json");
        return File.Exists(path) ? VersionOf(File.ReadAllText(path)) : null;
    }

    public string PackagedVersion()
    {
        using var zip = new ZipArchive(_package(), ZipArchiveMode.Read);
        var entry = zip.GetEntry(Uuid + ".sdPlugin/manifest.json") ?? throw new InvalidDataException("no manifest.json in the plugin package");
        using var r = new StreamReader(entry.Open());
        return VersionOf(r.ReadToEnd()) ?? throw new InvalidDataException("no Version in the plugin manifest");
    }

    static string? VersionOf(string manifest)
    {
        using var doc = JsonDocument.Parse(manifest);
        return doc.RootElement.TryGetProperty("Version", out var v) ? v.GetString() : null;
    }

    public void Install()
    {
        var target = Path.GetFullPath(Folder) + Path.DirectorySeparatorChar;
        var prefix = Uuid + ".sdPlugin/";
        using var zip = new ZipArchive(_package(), ZipArchiveMode.Read);
        // Check every path before touching the old copy, so a bad package leaves the installed plugin alone.
        var entries = zip.Entries.Where(e => e.FullName.StartsWith(prefix, StringComparison.Ordinal) && e.FullName.Length > prefix.Length)
            .Select(e => (Entry: e, Path: Path.GetFullPath(Path.Combine(target, e.FullName[prefix.Length..]))))
            .ToList();
        if (entries.Any(e => !e.Path.StartsWith(target, StringComparison.OrdinalIgnoreCase)))
            throw new InvalidDataException("the plugin package has a path outside its folder");
        Uninstall();
        foreach (var (entry, path) in entries)
        {
            if (entry.FullName.EndsWith('/')) { Directory.CreateDirectory(path); continue; }
            Directory.CreateDirectory(Path.GetDirectoryName(path)!);
            entry.ExtractToFile(path, overwrite: true);
        }
        Log.Info($"Stream Deck plugin {PackagedVersion()} installed");
    }

    public void Uninstall()
    {
        if (Directory.Exists(Folder)) Directory.Delete(Folder, recursive: true);
    }

    /// <summary>Installed but from another Monitor Bridge version: install this one. True when it did.</summary>
    public bool EnsureCurrent()
    {
        var installed = InstalledVersion();
        if (installed is null || installed == PackagedVersion()) return false;
        Install();
        return true;
    }

    /// <summary>
    /// Restarts the Stream Deck app so it loads the change, only if it was running. This process runs elevated;
    /// starting it through explorer.exe gives it the user's normal rights.
    /// </summary>
    public static void RestartStreamDeck()
    {
        var running = Process.GetProcessesByName("StreamDeck");
        if (running.Length == 0) return;
        string? exe = null;
        foreach (var p in running)
        {
            try { exe ??= p.MainModule?.FileName; } catch (Exception e) { Log.Error(e); }
            try { p.Kill(); p.WaitForExit(5000); } catch (Exception e) { Log.Error(e); }
            p.Dispose();
        }
        exe ??= Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "Elgato", "StreamDeck", "StreamDeck.exe");
        Process.Start(new ProcessStartInfo("explorer.exe", $"\"{exe}\"") { UseShellExecute = false });
        Log.Info("Stream Deck restarted");
    }
}
