global using System.IO;
global using System.Text;
global using System.Text.Json;
global using System.Text.Json.Serialization;
using System.Diagnostics;

namespace Qiao;

internal sealed class Preferences
{
    public string Appearance { get; set; } = "跟随系统";
    public bool Discover { get; set; } = true;
    public bool OpenLast { get; set; }
    public string Planner { get; set; } = "";
    public string AgyProjectId { get; set; } = "";
    public List<string> DesktopHosts { get; set; } = [];
    public string RelayAddr { get; set; } = "";
    public string WorkerName { get; set; } = "";
    public Dictionary<string, string> Binaries { get; set; } = [];
    public Dictionary<string, string> Models { get; set; } = [];
    public List<string> Projects { get; set; } = [];
}

internal sealed class Step
{
    public int Stage { get; set; }
    public string Role { get; set; } = "编码";
    public string Title { get; set; } = "编码";
    public string Agent { get; set; } = "codex";
    public string Instruction { get; set; } = "";
    public string Model { get; set; } = "";
    public string ConversationKey { get; set; } = "";
    public bool RequireBrowser { get; set; }
    public bool RequireComputerUse { get; set; }
    public string Status { get; set; } = "等待中";
    public string Answer { get; set; } = "";
    public long Tokens { get; set; }
    public Step Draft() => new() { Stage = Stage, Role = Role, Title = Title,
        Agent = Agent, Instruction = Instruction, Model = Model, RequireBrowser = RequireBrowser,
        RequireComputerUse = RequireComputerUse };
}

internal sealed record Entry(DateTime At, string Message);
internal sealed record Change(string File, string? Before, string? After);
internal sealed class Run
{
    public string Id { get; set; } = Guid.NewGuid().ToString("N");
    public DateTime Created { get; set; } = DateTime.Now;
    public string Goal { get; set; } = "";
    public string Project { get; set; } = "";
    public string Mode { get; set; } = "自主编排";
    public string Planner { get; set; } = "";
    public List<string> Agents { get; set; } = [];
    public int Limit { get; set; } = 3;
    public string Check { get; set; } = "";
    public string BrowserAgent { get; set; } = "";
    public string BrowserTask { get; set; } = "";
    public string RevisionOf { get; set; } = "";
    public string Status { get; set; } = "等待中";
    public bool Archived { get; set; }
    public bool Pinned { get; set; }
    public List<Step> Steps { get; set; } = [];
    public List<Entry> Events { get; set; } = [];
    public List<Change> Changes { get; set; } = [];
    public string Error { get; set; } = "";
    public string Diff { get; set; } = "";
    public string PatchHash { get; set; } = "";
    [JsonIgnore] public string Title => Text.Short(Goal, 46);
    [JsonIgnore] public string Group => Project == "" ? "独立收件箱" : Path.GetFileName(Project);
    [JsonIgnore] public bool Active => Status is "运行中" or "等待中";
}

internal static class Text
{
    public static readonly string[] CliAgents = ["agy-cli", "claude", "codex"];
    public static readonly string[] DesktopAgents = ["agy-app", "codex-app", "claude-app"];
    public static readonly string[] Agents = [..CliAgents, ..DesktopAgents];
    public static bool IsDesktop(string id) => DesktopAgents.Contains(id);
    public static string Name(string id) => id switch
    {
        "codex" => "Codex", "agy-cli" => "AGY CLI", "claude" => "Claude",
        "agy-app" => "AGY 桌面", "codex-app" => "Codex 桌面", "claude-app" => "Claude 桌面",
        "git" => "Git", "check" => "集成检查", _ => id
    };
    public static string Short(string s, int n)
    {
        var single = s.Replace('\r', ' ').Replace('\n', ' ').Trim();
        return single.Length <= n ? single : single[..(char.IsHighSurrogate(single[n-1]) ? n-1 : n)] + "…";
    }
    public static string Prop(this JsonElement obj, string key) =>
        obj.ValueKind == JsonValueKind.Object && obj.TryGetProperty(key, out var value) ? value.ToString() : "";
    public static void ShowFolder(string dir)
    {
        if (Directory.Exists(dir))
            Process.Start(new ProcessStartInfo(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows),
                "explorer.exe")) { ArgumentList = { dir }, UseShellExecute = false });
    }
}

internal sealed class Store
{
    public string Root { get; }
    public Preferences Settings { get; }
    public List<Run> Runs { get; } = [];
    public int Unreadable { get; private set; }
    public Store(string root)
    {
        Root = root;
        Directory.CreateDirectory(root);
        Settings = Read<Preferences>(Path.Combine(root, "settings.json")) ?? new();
        foreach (var path in Directory.EnumerateDirectories(root))
        {
            if (!Guid.TryParseExact(Path.GetFileName(path), "N", out _)) continue;
            var run = Read<Run>(Path.Combine(path, "run.json"));
            if (run == null || run.Id != Path.GetFileName(path)) continue;
            if (run.Active) { run.Status = "已中断"; run.Error = "上次运行未正常结束，副本仍保存在运行目录。"; }
            Runs.Add(run);
        }
        Runs.Sort((a,b) => b.Created.CompareTo(a.Created));
    }

    T? Read<T>(string file) where T : class
    {
        if (!File.Exists(file)) return null;
        try { return JsonSerializer.Deserialize<T>(File.ReadAllBytes(file)); }
        catch (Exception ex) when (ex is JsonException or IOException or UnauthorizedAccessException)
        { Unreadable++; return null; }
    }

    public string Folder(Run r) => Path.Combine(Root, r.Id);
    static void Write<T>(string dir, string name, T value)
    {
        Directory.CreateDirectory(dir);
        var path = Path.Combine(dir, name);
        File.WriteAllBytes(path + ".tmp", JsonSerializer.SerializeToUtf8Bytes(value));
        File.Move(path + ".tmp", path, true);
    }
    public void Save(Run run) => Write(Folder(run), "run.json", run);
    public void Save() => Write(Root, "settings.json", Settings);
}
