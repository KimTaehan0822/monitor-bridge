using System.Text.Json;

namespace MonitorBridge.Core.StreamDeck;

/// <summary>What the Stream Deck buttons show: link up, cursor locked on either PC, cursor on the stream PC.</summary>
public sealed record BridgeState(bool Connected, bool Locked, bool Remote)
{
    public static readonly BridgeState Offline = new(false, false, false);

    /// <summary>One JSON line for the plugin: {"connected":…,"locked":…,"active":"game"|"stream"}.</summary>
    public string ToJsonLine() =>
        JsonSerializer.Serialize(new { connected = Connected, locked = Locked, active = Remote ? "stream" : "game" }) + "\n";
}

/// <summary>Reads the plugin's {"press":"lock"|"quick"} lines.</summary>
public static class PressParser
{
    /// <summary>true for quick switch, false for lock, null for anything else (never throws).</summary>
    public static bool? ParseQuick(string line)
    {
        try
        {
            using var doc = JsonDocument.Parse(line);
            if (doc.RootElement.ValueKind != JsonValueKind.Object
                || !doc.RootElement.TryGetProperty("press", out var p) || p.ValueKind != JsonValueKind.String) return null;
            return p.GetString() switch { "quick" => true, "lock" => false, _ => null };
        }
        catch (JsonException) { return null; }
    }
}
