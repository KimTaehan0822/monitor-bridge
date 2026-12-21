using System.ServiceProcess;

namespace MonitorBridge.UacHelper;

static class Program
{
    public const string ServiceName = "MonitorBridgeUac";
    public const string PipeName = "MonitorBridge.Uac";

    static int Main(string[] args)
    {
        if (args.Length == 1 && args[0] == "--service") { ServiceBase.Run(new HelperService()); return 0; }
        if (args.Length == 1 && args[0] == "--agent") return Agent.Run();
        return 1;
    }
}
