using MonitorBridge.Shared;

namespace MonitorBridge.Core.Tests;

public class MouseKeysGuardTests
{
    bool _mouse;
    int _flags;
    MouseKeysGuard Guard() => new(() => _mouse, () => _flags, f => _flags = f);

    [Fact]
    public void NoMouse_TurnsMouseKeysOn_WithoutTakingOverTheNumpad()
    {
        var g = Guard();
        g.Update();
        Assert.Equal(MouseKeysGuard.On | MouseKeysGuard.Available, _flags);
        Assert.Equal(0, _flags & MouseKeysGuard.ReplaceNumbers); // Num Lock on keeps typing numbers
    }

    [Fact]
    public void MouseBack_OrRelease_UndoesOnlyWhatWeTurnedOn()
    {
        var g = Guard();
        g.Update();
        _mouse = true;
        g.Update();
        Assert.Equal(0, _flags);

        _mouse = false;
        g.Update();
        g.Release();
        Assert.Equal(0, _flags);
    }

    [Fact]
    public void UserAlreadyHasMouseKeysOn_LeftAlone()
    {
        _flags = MouseKeysGuard.On | MouseKeysGuard.Available | MouseKeysGuard.ReplaceNumbers;
        var g = Guard();
        g.Update();
        _mouse = true;
        g.Update();
        g.Release();
        Assert.Equal(MouseKeysGuard.On | MouseKeysGuard.Available | MouseKeysGuard.ReplaceNumbers, _flags);
    }

    [Fact]
    public void KeepsTheUsersOtherMouseKeysChoices_AndPutsThemBack()
    {
        const int user = 0x3C | MouseKeysGuard.ReplaceNumbers; // hotkey, sound, indicator, numpad-with-Num-Lock
        _flags = user;
        var g = Guard();
        g.Update();
        Assert.Equal(0x3C | MouseKeysGuard.On | MouseKeysGuard.Available, _flags);
        g.Release();
        Assert.Equal(user, _flags);
    }

    [Fact]
    public void MousePresent_NothingChanges()
    {
        _mouse = true;
        var g = Guard();
        g.Update();
        g.Release();
        Assert.Equal(0, _flags);
    }
}
