namespace MonitorBridge.Core.Uac;

/// <summary>Is a UAC consent prompt the thing taking input right now?</summary>
public static class PromptGate
{
    /// <param name="desktop">Name of the current input desktop.</param>
    /// <param name="consentRunning">consent.exe from System32 runs in this session (checked only on the secure desktop).</param>
    /// <param name="consentInFront">The foreground window belongs to System32\consent.exe (checked on both desktops).</param>
    public static bool IsActive(string? desktop, Func<bool> consentRunning, Func<bool> consentInFront)
    {
        // Winlogon is also the lock, sign-in and Ctrl+Alt+Del screen, even while a prompt still runs: the prompt must be in front.
        if (string.Equals(desktop, "Winlogon", StringComparison.OrdinalIgnoreCase)) return consentRunning() && consentInFront();
        if (string.Equals(desktop, "Default", StringComparison.OrdinalIgnoreCase)) return consentInFront();
        return false;
    }
}
