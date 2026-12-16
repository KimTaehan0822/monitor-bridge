using System.Runtime.InteropServices;

namespace MonitorBridge.Shared;

/// <summary>
/// Windows draws no cursor while no mouse is plugged in, even when we move it. Mouse Keys (accessibility) makes it
/// draw one, so this turns it on while no mouse is present and turns it off again when it was ours.
/// </summary>
internal sealed class MouseKeysGuard
{
    public const int On = 0x1, Available = 0x2, ReplaceNumbers = 0x80;
    readonly Func<bool> _mousePresent;
    readonly Func<int> _getFlags;
    readonly Action<int> _setFlags;
    readonly object _gate = new();
    bool _ours;
    int _before; // the user's flags, put back when we are done

    public MouseKeysGuard(Func<bool> mousePresent, Func<int> getFlags, Action<int> setFlags)
    {
        _mousePresent = mousePresent;
        _getFlags = getFlags;
        _setFlags = setFlags;
    }

    public static MouseKeysGuard ForThisPc() => new(() => GetSystemMetrics(SM_MOUSEPRESENT) != 0, () => Read().Flags, SetFlags);

    /// <summary>Cheap; call whenever the cursor arrives here, since a mouse can be unplugged at any time.</summary>
    public void Update()
    {
        lock (_gate)
        {
            bool mouse = _mousePresent();
            if (!mouse && !_ours && ((_before = _getFlags()) & On) == 0)
            {
                // Without ReplaceNumbers the numpad only moves the cursor while Num Lock is off.
                _setFlags((_before | On | Available) & ~ReplaceNumbers); // keep the user's other choices
                _ours = true;
                Log.Info("no mouse connected: turned Mouse Keys on so the cursor shows");
            }
            else if (mouse && _ours) ReleaseLocked();
        }
    }

    public void Release()
    {
        lock (_gate) if (_ours) ReleaseLocked();
    }

    void ReleaseLocked()
    {
        _setFlags(_before);
        _ours = false;
        Log.Info("turned Mouse Keys back off");
    }

    // ---- Win32 ----
    const int SM_MOUSEPRESENT = 19;
    const uint SPI_GETMOUSEKEYS = 0x36, SPI_SETMOUSEKEYS = 0x37;

    [StructLayout(LayoutKind.Sequential)]
    struct MOUSEKEYS
    {
        public uint Size;
        public int Flags, MaxSpeed, TimeToMaxSpeed, CtrlSpeed, Reserved1, Reserved2;
    }

    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll", SetLastError = true)] static extern bool SystemParametersInfo(uint action, uint param, ref MOUSEKEYS v, uint winIni);

    static MOUSEKEYS Read()
    {
        var mk = new MOUSEKEYS { Size = (uint)Marshal.SizeOf<MOUSEKEYS>() };
        SystemParametersInfo(SPI_GETMOUSEKEYS, mk.Size, ref mk, 0);
        return mk;
    }

    static void SetFlags(int flags)
    {
        var mk = Read();
        mk.Flags = flags;
        if (mk.MaxSpeed == 0) { mk.MaxSpeed = 80; mk.TimeToMaxSpeed = 3000; } // Windows' own defaults
        // Not saved to the profile: a crash or reboot leaves the user's setting as it was.
        if (!SystemParametersInfo(SPI_SETMOUSEKEYS, mk.Size, ref mk, 0))
            Log.Info($"Mouse Keys change failed: {Marshal.GetLastWin32Error()}");
    }
}
