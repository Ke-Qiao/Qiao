using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Encodings.Web;
using Microsoft.Win32;

namespace Qiao;

internal sealed record WorkerStandbyEvent(
    string Kind,
    string DeviceId = "",
    string Name = "",
    string Os = "",
    string Arch = "",
    int OfferPort = 0,
    string LanIp = "",
    bool LanDiscovery = true,
    string DirectAssistCode = "",
    string? AssistCode = null,
    string? Passcode = null,
    string? RelayAddr = null,
    bool AlreadyPaired = false,
    string OfferId = "",
    string Mode = "",
    string HubName = "",
    string HubAddr = "",
    string SasCode = "",
    string NodeId = "",
    bool Online = false,
    int? RttMs = null,
    bool Relayed = false,
    int ActiveJobs = 0,
    bool? FinishedOk = null,
    bool RelayUnavailable = false,
    string Message = "");

internal sealed record DesktopHost(bool Ready, bool Sidecar, bool Mcp, bool Waiting, bool Events, string Error);

internal sealed class Backend(Preferences settings, string executable)
{
    public string FileName => executable;
    public Dictionary<string, string> Tools { get; private set; } = [];
    public Dictionary<string, DesktopHost> Hosts { get; } = [];
    public string Version { get; private set; } = "";
    public string Error { get; private set; } = "";
    public bool WorkerPaired { get; private set; }
    public string Preferred => Text.IsDesktop(settings.Planner) || Tools.ContainsKey(settings.Planner) ? settings.Planner :
        Text.CliAgents.FirstOrDefault(Tools.ContainsKey) ?? "codex";
    static readonly UTF8Encoding Utf8 = new(false);
    static readonly JsonSerializerOptions Json = new() { Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping };

    // The installed Codex desktop app may have a bundled CLI but no PATH entry in Explorer.
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    static extern int GetPackagesByPackageFamily(string family, ref uint count, IntPtr packages, ref uint length, IntPtr data);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    static extern int GetPackagePathByFullName(string name, ref uint length, StringBuilder path);
    static string? BundledTool(string family, string relative)
    {
        uint count = 0, n = 0;
        if (GetPackagesByPackageFamily(family, ref count, 0, ref n, 0) != 122 || count > 64 || n > 65536) return null;
        var ptr = Marshal.AllocHGlobal((int)count * IntPtr.Size);
        var buf = Marshal.AllocHGlobal((int)n * 2);
        try
        {
            if (GetPackagesByPackageFamily(family, ref count, ptr, ref n, buf) != 0) return null;
            for (int i = 0; i < count; i++)
            {
                var name = Marshal.PtrToStringUni(Marshal.ReadIntPtr(ptr, i * IntPtr.Size));
                uint length = 1024;
                var path = new StringBuilder((int)length);
                if (name == null || GetPackagePathByFullName(name, ref length, path) != 0) continue;
                var exe = Path.Combine(path.ToString(), relative);
                if (File.Exists(exe)) return exe;
            }
        }
        finally { Marshal.FreeHGlobal(ptr); Marshal.FreeHGlobal(buf); }
        return null;
    }

    // Codex runtime versions are separate MSIX families. Resolve the package with
    // Windows rather than trusting an install path stored in a user-writable key.
    static string? FindGit()
    {
        foreach (var dir in new[] {
            Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),"Git"),
            Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"Programs","Git")
        })
        {
            var candidate=Path.Combine(dir,"cmd","git.exe");
            if (File.Exists(candidate)) return candidate;
        }
        const string publisher = "3k8sg7r9htsxt";
        const string relative = @"dependencies\native\git\cmd\git.exe";
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(
                @"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages");
            var versions=(key?.GetSubKeyNames() ?? [])
                .Where(p=>p.StartsWith("OpenAI.CodexPrimaryRuntime.",StringComparison.OrdinalIgnoreCase)
                    && p.EndsWith("_"+publisher,StringComparison.OrdinalIgnoreCase))
                .Select(p=>p.Split('_'))
                .Where(parts=>parts.Length==5 && VersionNumber(parts[1])!=null)
                .OrderByDescending(parts=>VersionNumber(parts[1]));
            foreach(var parts in versions)
                if(BundledTool(parts[0]+"_"+publisher,relative) is string exe) return exe;
        }
        catch(Exception e) when(e is UnauthorizedAccessException or System.Security.SecurityException or IOException) { }
        return BundledTool("OpenAI.CodexPrimaryRuntime_"+publisher,relative);

        static System.Version? VersionNumber(string raw) => System.Version.TryParse(raw,out var version) ? version : null;
    }

    public async Task Refresh()
    {
        try
        {
            using var stop = new CancellationTokenSource(TimeSpan.FromSeconds(12));
            var inventory = await Request(new { op = "inventory" }, stop.Token);
            Tools = inventory.GetProperty("agents").EnumerateArray()
                .Where(a => a.Prop("executable") != "").ToDictionary(a => a.Prop("id"), a => a.Prop("executable"));
            Hosts.Clear();
            if (inventory.TryGetProperty("desktop_agents", out var hosts))
                foreach (var row in hosts.EnumerateArray())
                {
                    var id = row.Prop("id");
                    if (!Text.IsDesktop(id)) continue;
                    var host = new DesktopHost(OptBool(row,"ready"), OptBool(row,"sidecar"),
                        OptBool(row,"mcp"), OptBool(row,"waiting"), OptBool(row,"events"), row.Prop("error"));
                    Hosts[id] = host;
                    // A scheduled MCP client can be between polls. AGY must have a live sidecar.
                    if (host.Ready || (id!="agy-app" && host.Error=="" && settings.DesktopHosts.Contains(id)))
                        Tools[id] = host.Ready ? "已连接" : "等待定时接单";
                }
            Version = inventory.Prop("version");
            WorkerPaired = OptBool(inventory,"worker_paired");
            Error = "";
        }
        catch (Exception ex) { Tools.Clear(); Hosts.Clear(); Version = ""; WorkerPaired=false; Error = ex.Message; }
    }

    ProcessStartInfo Start(params string[] args)
    {
        var info = new ProcessStartInfo(executable) {
            UseShellExecute = false, CreateNoWindow = true, WorkingDirectory = Path.GetDirectoryName(executable)!,
            RedirectStandardInput = true, RedirectStandardError = true, RedirectStandardOutput = true,
            StandardInputEncoding = Utf8, StandardOutputEncoding = Utf8, StandardErrorEncoding = Utf8
        };
        foreach (var item in args) info.ArgumentList.Add(item);
        var git = settings.Binaries.GetValueOrDefault("git");
        if (string.IsNullOrEmpty(git) && !PathDirs().Any(d => File.Exists(Path.Combine(d, "git.exe"))))
            git = FindGit();
        if (!string.IsNullOrEmpty(git) && File.Exists(git))
            info.Environment["PATH"] = Path.GetDirectoryName(git) + ";" + info.Environment["PATH"];
        foreach (var agent in Text.CliAgents)
        {
            var key = "QIAO_" + agent.Split('-')[0].ToUpperInvariant() + "_BIN";
            if (settings.Binaries.TryGetValue(agent, out var bin) && Path.IsPathFullyQualified(bin))
                info.Environment[key] = bin;
            else if (agent == "codex" && !info.Environment.ContainsKey(key) &&
                     !PathDirs().Any(dir => File.Exists(Path.Combine(dir, "codex.exe")) || File.Exists(Path.Combine(dir, "codex.cmd"))) &&
                     BundledTool("OpenAI.Codex_2p2nqsd0c76g0", @"app\resources\codex.exe") is string found) info.Environment[key] = found;
        }
        return info;
    }

    static IEnumerable<string> PathDirs() => (Environment.GetEnvironmentVariable("PATH") ?? "")
        .Split(';').Select(x => x.Trim('"')).Where(Path.IsPathFullyQualified);

    public async Task<JsonElement> Request(object data, CancellationToken token, Action<JsonElement>? activity = null,
        bool graceful = false)
    {
        token.ThrowIfCancellationRequested();
        using var process = Process.Start(Start("desktop")) ?? throw new IOException("无法启动 qiao.exe");
        var errors = process.StandardError.ReadToEndAsync();
        using var immediate = graceful ? default : token.Register(() => Stop(process));
        try
        {
            await process.StandardInput.WriteLineAsync(JsonSerializer.Serialize(data, Json));
            using var cancel = !graceful ? default : token.Register(() => {
                // Let the dispatcher revoke and erase the request before exiting.
                try { process.StandardInput.Close(); }
                catch (Exception ex) when (ex is IOException or InvalidOperationException) { Stop(process); }
                _ = Task.Delay(3000).ContinueWith(_ => Stop(process), TaskScheduler.Default);
            });
            JsonElement? result = null;
            while (await process.StandardOutput.ReadLineAsync() is { } line)
            {
                using var doc = JsonDocument.Parse(line);
                var row = doc.RootElement;
                if (token.IsCancellationRequested && graceful) continue;
                if (row.TryGetProperty("activity", out var e)) activity?.Invoke(e);
                if (row.TryGetProperty("error", out var err)) throw new InvalidOperationException(err.ToString());
                if (row.TryGetProperty("result", out var value)) result = value.Clone();
            }
            await process.WaitForExitAsync();
            var error = (await errors).Trim();
            token.ThrowIfCancellationRequested();
            if (process.ExitCode != 0 || result is null)
                throw new IOException(error == "" ? "后端未返回结果，请检查 qiao.exe 版本。" : Text.Short(error, 800));
            return result.Value;
        }
        finally { Stop(process); }
    }

    internal static void Stop(Process process)
    {
        try { if (!process.HasExited) process.Kill(true); }
        catch (Exception ex) when (ex is InvalidOperationException or System.ComponentModel.Win32Exception) { }
    }

    static string? OptString(JsonElement row, string key) =>
        row.TryGetProperty(key, out var value) && value.ValueKind == JsonValueKind.String ? value.GetString() : null;

    static string? NonEmpty(string? value) =>
        string.IsNullOrWhiteSpace(value) ? null : value;

    static bool OptBool(JsonElement row, string key) =>
        row.TryGetProperty(key, out var value) && value.ValueKind is JsonValueKind.True or JsonValueKind.False && value.GetBoolean();

    static int? OptInt(JsonElement row, string key) =>
        row.TryGetProperty(key, out var value) && value.ValueKind == JsonValueKind.Number && value.TryGetInt32(out var n) ? n : null;

    internal static string FormatCombinedAssistCode(string assistCode, string passcode)
    {
        var digits = new string(assistCode.Where(char.IsAsciiDigit).ToArray());
        return $"QIAO-{digits}-{passcode.Trim().ToUpperInvariant()}";
    }

    internal static string SerializeOfferDecision(string offerId, bool approve, string? reason) =>
        JsonSerializer.Serialize(new
        {
            offer_id = offerId,
            approve,
            reason = approve ? null : (string.IsNullOrWhiteSpace(reason) ? "declined by operator" : reason),
        }, Json);

    internal static bool CanConfirmOffer(WorkerStandbyEvent ev) =>
        ev.Kind=="offer_pending" && ev.Mode=="lan" &&
        !string.IsNullOrWhiteSpace(ev.OfferId) && !string.IsNullOrWhiteSpace(ev.HubAddr) &&
        ev.SasCode.Length==7 && ev.SasCode[3]==' ' && ev.SasCode.Count(char.IsAsciiDigit)==6;

    internal static WorkerStandbyEvent? ParseWorkerEvent(string line)
    {
        if (string.IsNullOrWhiteSpace(line)) return null;
        try
        {
            using var doc = JsonDocument.Parse(line);
            var row = doc.RootElement;
            if (row.ValueKind != JsonValueKind.Object) return null;
            var kind = OptString(row, "event");
            if (string.IsNullOrEmpty(kind)) return null;
            return kind switch
            {
                "ready" => new WorkerStandbyEvent(
                    Kind: "ready",
                    DeviceId: OptString(row, "device_id") ?? "",
                    Name: OptString(row, "name") ?? "",
                    Os: OptString(row, "os") ?? "",
                    Arch: OptString(row, "arch") ?? "",
                    OfferPort: OptInt(row, "offer_port") ?? 0,
                    LanIp: OptString(row, "lan_ip") ?? "",
                    LanDiscovery: !row.TryGetProperty("lan_discovery",out _) || OptBool(row,"lan_discovery"),
                    DirectAssistCode: OptString(row, "direct_assist_code") ?? "",
                    AssistCode: NonEmpty(OptString(row, "assist_code")),
                    Passcode: NonEmpty(OptString(row, "passcode")),
                    RelayAddr: NonEmpty(OptString(row, "relay_addr")),
                    AlreadyPaired: OptBool(row, "already_paired")),
                "offer_pending" => new WorkerStandbyEvent(
                    Kind: "offer_pending",
                    OfferId: OptString(row, "offer_id") ?? "",
                    Mode: OptString(row, "mode") ?? "",
                    HubName: OptString(row, "hub_name") ?? "",
                    HubAddr: OptString(row, "hub_addr") ?? "",
                    SasCode: OptString(row, "sas_code") ?? ""),
                "paired" => new WorkerStandbyEvent(
                    Kind: "paired",
                    NodeId: OptString(row, "node_id") ?? "",
                    HubAddr: OptString(row, "hub_addr") ?? "",
                    Mode: OptString(row, "mode") ?? "",
                    SasCode: OptString(row, "sas_code") ?? ""),
                "connected" => new WorkerStandbyEvent(
                    Kind: "connected",
                    NodeId: OptString(row, "node_id") ?? "",
                    Online: OptBool(row, "online"),
                    RttMs: OptInt(row, "rtt_ms"),
                    Relayed: OptBool(row, "relayed")),
                "jobs" when OptInt(row,"active") is int active && active >= 0 => new WorkerStandbyEvent(
                    Kind: "jobs",
                    ActiveJobs: active,
                    FinishedOk: row.TryGetProperty("finished_ok",out var ok) && ok.ValueKind is JsonValueKind.True or JsonValueKind.False
                        ? ok.GetBoolean() : null),
                "error" => new WorkerStandbyEvent(
                    Kind: "error",
                    RelayUnavailable: OptBool(row, "relay_unavailable"),
                    Message: OptString(row, "message") ?? ""),
                _ => null,
            };
        }
        catch (JsonException) { return null; }
    }

    public async Task RunWorkerUp(
        string? name,
        string? relayAddr,
        bool rePair,
        Action<WorkerStandbyEvent> onEvent,
        Func<string, string, string, string, string, Task<(bool approve, string? reason)>> approveOffer,
        CancellationToken token,
        string? localStandbyDirectory = null)
    {
        token.ThrowIfCancellationRequested();
        var args = new List<string> { "worker", "up", "--json-events" };
        if (localStandbyDirectory != null)
        {
            args.AddRange(["--local-offers-only","--state-dir",Path.GetFullPath(localStandbyDirectory)]);
        }
        if (!string.IsNullOrWhiteSpace(name))
        {
            args.Add("--name");
            args.Add(name.Trim());
        }
        if (!string.IsNullOrWhiteSpace(relayAddr))
        {
            args.Add("--relay");
            args.Add(relayAddr.Trim());
        }
        if (rePair) args.Add("--re-pair");

        using var process = Process.Start(Start(args.ToArray())) ?? throw new IOException("无法启动 qiao.exe");
        using var stop = token.Register(() => Stop(process));
        static async Task<string> ReadStderrSafe(Process p)
        {
            try { return await p.StandardError.ReadToEndAsync(); }
            catch { return ""; }
        }
        var errors = ReadStderrSafe(process);
        try
        {
            while (await process.StandardOutput.ReadLineAsync(token) is { } line)
            {
                var ev = ParseWorkerEvent(line);
                if (ev is null) continue;
                if (ev.Kind != "offer_pending") onEvent(ev);
                else
                {
                    bool approved = false;
                    string? reason = "declined by operator";
                    try
                    {
                        if (CanConfirmOffer(ev))
                        {
                            onEvent(ev);
                            (approved, reason) = await approveOffer(ev.OfferId, ev.Mode, ev.HubName, ev.HubAddr, ev.SasCode);
                        }
                        else reason="invalid approval request";
                        if (token.IsCancellationRequested)
                        {
                            approved = false;
                            reason = "cancelled by operator";
                        }
                    }
                    catch (OperationCanceledException)
                    {
                        approved = false;
                        reason = "cancelled by operator";
                    }
                    catch (Exception)
                    {
                        approved = false;
                        reason = "confirmation unavailable";
                    }
                    var reply = SerializeOfferDecision(ev.OfferId, approved, reason);
                    try
                    {
                        await process.StandardInput.WriteLineAsync(reply);
                        await process.StandardInput.FlushAsync();
                    }
                    catch (Exception ex) when (ex is IOException or ObjectDisposedException or InvalidOperationException) { }
                    token.ThrowIfCancellationRequested();
                }
            }
            await process.WaitForExitAsync(token);
            var error = (await errors).Trim();
            token.ThrowIfCancellationRequested();
            throw new IOException(error == "" ? "Worker 协作进程已退出，请检查配对和网络。" : Text.Short(error, 400));
        }
        finally
        {
            Stop(process);
            await process.WaitForExitAsync();
        }
    }
}
