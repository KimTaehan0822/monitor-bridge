using MonitorBridge.Core.Protocol;
using MonitorBridge.Receiver;

namespace MonitorBridge.Core.Tests;

public class InputRouteTests
{
    sealed class FakeSink : IInputSink
    {
        public readonly List<string> Calls = new();
        public void MoveTo(int x, int y) => Calls.Add($"move {x},{y}");
        public void Button(MouseButtonKind b, bool down) => Calls.Add($"{(down ? "down" : "up")} {b}");
        public void Wheel(bool h, int d) => Calls.Add($"wheel {h} {d}");
        public void Key(ushort scan, bool ext, bool down, ushort vk = 0) => Calls.Add($"key {scan} {down}");
        public void ReleaseAll() => Calls.Add("releaseall");
    }

    readonly FakeSink _direct = new(), _helper = new();
    readonly InputRoute _route;
    public InputRouteTests() => _route = new InputRoute(_direct, _helper);

    [Fact]
    public void GoesDirectWithoutPrompt()
    {
        _route.MoveTo(1, 2);
        Assert.Equal(new[] { "move 1,2" }, _direct.Calls);
        Assert.Empty(_helper.Calls);
    }

    [Fact]
    public void PromptSendsToHelper()
    {
        _route.MoveTo(5, 6);
        _route.SetPrompt(true);
        _route.Button(MouseButtonKind.Left, true);
        Assert.Equal(new[] { "move 5,6", "down Left" }, _helper.Calls);
        Assert.Equal(new[] { "move 5,6" }, _direct.Calls);
    }

    [Fact]
    public void ReturningReleasesWhatDirectHeld()
    {
        _route.MoveTo(7, 8);
        _route.Button(MouseButtonKind.Left, true);
        _route.SetPrompt(true);
        _route.Button(MouseButtonKind.Left, false);
        _route.SetPrompt(false);
        Assert.Equal(new[] { "move 7,8", "down Left", "releaseall", "move 7,8" }, _direct.Calls);
    }

    [Fact]
    public void ReleaseAllReachesBoth()
    {
        _route.SetPrompt(true);
        _route.ReleaseAll();
        Assert.Contains("releaseall", _direct.Calls);
        Assert.Contains("releaseall", _helper.Calls);
    }

    [Fact]
    public void SameStateTwiceDoesNothing()
    {
        _route.MoveTo(1, 1);
        _route.SetPrompt(true);
        _route.SetPrompt(true);
        Assert.Single(_helper.Calls, c => c.StartsWith("move"));
    }

    [Fact]
    public void NoMoveBeforeFirstPosition()
    {
        _route.SetPrompt(true);
        Assert.Empty(_helper.Calls);
    }
}
