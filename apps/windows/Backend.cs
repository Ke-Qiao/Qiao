using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Encodings.Web;

namespace Qiao;

internal sealed record WorkerStandbyEvent(
    string Kind,
    string DeviceId = "",
    string Name = "",
    string Os = "",
    string Arch = "",
    int OfferPort = 0,
    string LanIp = "",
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
    string Message = "");

internal sealed class Backend(Preferences settings, string executable)
{
    public string FileName => executable;
    public Dictionary<string, string> Tools { get; private set; } = [];
    public string Version { get; private set; } = "";
    public string Error { get; private set; } = "";
    public string Preferred => Tools.ContainsKey(settings.Planner) ? settings.Planner :
        Text.Agents.FirstOrDefault(Tools.ContainsKey) ?? "codex";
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

    public async Task Refresh()
    {
        try
        {
            using var stop = new CancellationTokenSource(TimeSpan.FromSeconds(12));
            var inventory = await Request(new { op = "inventory" }, stop.Token);
            Tools = inventory.GetProperty("agents").EnumerateArray()
                .Where(a => a.Prop("executable") != "").ToDictionary(a => a.Prop("id"), a => a.Prop("executable"));
            Version = inventory.Prop("version");
            Error = "";
        }
        catch (Exception ex) { Tools.Clear(); Version = ""; Error = ex.Message; }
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
            git = BundledTool("OpenAI.CodexPrimaryRuntime_3k8sg7r9htsxt", @"dependencies\native\git\cmd\git.exe");
        if (!string.IsNullOrEmpty(git) && File.Exists(git))
            info.Environment["PATH"] = Path.GetDirectoryName(git) + ";" + info.Environment["PATH"];
        foreach (var agent in Text.Agents)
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

    public async Task<JsonElement> Request(object data, CancellationToken token, Action<JsonElement>? activity = null)
    {
        token.ThrowIfCancellationRequested();
        using var process = Process.Start(Start("desktop")) ?? throw new IOException("无法启动 qiao.exe");
        var errors = process.StandardError.ReadToEndAsync();
        using var cancel = token.Register(() => Stop(process));
        try
        {
            await process.StandardInput.WriteLineAsync(JsonSerializer.Serialize(data, Json));
            JsonElement? result = null;
            while (await process.StandardOutput.ReadLineAsync() is { } line)
            {
                using var doc = JsonDocument.Parse(line);
                var row = doc.RootElement;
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

    public async Task Serve(CancellationToken token, Action<string> status)
    {
        // Use the actual Worker transport and only display connection status, never job payloads.
        using var probe = Process.Start(Start("worker", "connect", "--once"))!;
        using var stop = token.Register(() => Stop(probe));
        var read = probe.StandardOutput.ReadToEndAsync();
        var error = probe.StandardError.ReadToEndAsync();
        await probe.WaitForExitAsync();
        token.ThrowIfCancellationRequested();
        await read;
        if (probe.ExitCode != 0) throw new IOException(Text.Short(await error, 300));
        using var worker = Process.Start(Start("worker", "connect"))!;
        using var end = token.Register(() => Stop(worker));
        status("已连接，等待任务");
        worker.OutputDataReceived += (_,_) => { };
        worker.ErrorDataReceived += (_,_) => { };
        worker.BeginOutputReadLine();
        worker.BeginErrorReadLine();
        await worker.WaitForExitAsync();
        token.ThrowIfCancellationRequested();
        throw new IOException("Worker 已退出，请检查配对和网络。");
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
                    DirectAssistCode: OptString(row, "direct_assist_code") ?? "",
                    AssistCode: NonEmpty(OptString(row, "assist_code")),
                    Passcode: NonEmpty(OptString(row, "passcode")),
                    RelayAddr: NonEmpty(OptString(row, "relay_addr")),
                    AlreadyPaired: OptBool(row, "already_paired")),
                "offer_pending" => new WorkerStandbyEvent(
                    Kind: "offer_pending",
                    OfferId: OptString(row, "offer_id") ?? "",
                    Mode: OptString(row, "mode") ?? "lan",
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
                "error" => new WorkerStandbyEvent(
                    Kind: "error",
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
        CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        var args = new List<string> { "worker", "up", "--json-events" };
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
                onEvent(ev);
                if (ev.Kind == "offer_pending")
                {
                    bool approved = false;
                    string? reason = "declined by operator";
                    try
                    {
                        (approved, reason) = await approveOffer(ev.OfferId, ev.Mode, ev.HubName, ev.HubAddr, ev.SasCode);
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
                    catch (Exception ex)
                    {
                        approved = false;
                        reason = Text.Short(ex.Message, 200);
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
        finally { Stop(process); }
    }
}
