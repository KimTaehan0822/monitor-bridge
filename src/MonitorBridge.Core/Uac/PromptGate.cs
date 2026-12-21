namespace MonitorBridge.Core.Uac;

/// <summary>Is a UAC consent prompt the thing taking input right now?</summary>
public static class PromptGate
{
    /// <param name="desktop">Name of the current input desktop.</param>
    /// <param name="consentRunning">consent.exe from System32 runs in this session (checked only on the secure desktop).</param>
    /// <param name="consentInFront">The foreground window belongs to System32\consent.exe.</param>
    public static bool IsActive(string? desktop, Func<bool> consentRunning, Func<bool> consentInFront)
    {
        // Winlogon alone is also the lock and sign-in screen; consent.exe tells the prompt apart.
        if (string.Equals(desktop, "Winlogon", StringComparison.OrdinalIgnoreCase)) return consentRunning();
        if (string.Equals(desktop, "Default", StringComparison.OrdinalIgnoreCase)) return consentInFront();
        return false;
    }
}
