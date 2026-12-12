using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Encodings.Web;

namespace Qiao;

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
}
