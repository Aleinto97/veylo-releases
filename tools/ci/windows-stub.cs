// Stands in for veylo-dx.exe where the Windows update script is tried on made-up packages
// (apply-windows-test.ps1, update-e2e.ps1). What it does is the last word of the .veylo-bundle beside
// it: "good", "refuses" (does not even say its version) or "dies" (ends as soon as it is started).
using System;
using System.IO;
using System.Threading;

static class Stub
{
    static int Main(string[] args)
    {
        string here = AppDomain.CurrentDomain.BaseDirectory;
        string does = File.ReadAllText(Path.Combine(here, ".veylo-bundle"));
        if (args.Length > 0 && args[0] == "--version") return does.Contains("refuses") ? 1 : 0;
        if (does.Contains("dies")) return 1;
        if (args.Length > 1 && args[0] == "--updated") File.WriteAllText(args[1], "");
        Thread.Sleep(3000);
        return 0;
    }
}
