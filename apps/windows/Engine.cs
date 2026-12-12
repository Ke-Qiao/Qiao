using System.Runtime.InteropServices;

namespace Qiao;

internal sealed class Engine(Store store, Backend backend)
{
    internal static void AddBrowserStep(Run run)
    {
        if (run.BrowserAgent == "" || run.Steps.Any(s=>s.Role=="浏览器验收")) return;
        if (!Text.IsDesktop(run.BrowserAgent) || string.IsNullOrWhiteSpace(run.BrowserTask))
            throw new InvalidOperationException("浏览器验收需要指定桌面助手和验收要求。");
        var stage = run.Steps.Where(s=>s.Role is "编码" or "检查").Select(s=>s.Stage).DefaultIfEmpty(-1).Max()+1;
        if (stage == 0) throw new InvalidOperationException("浏览器验收需要一个编码节点。");
        foreach (var next in run.Steps.Where(s=>s.Stage>=stage)) next.Stage++;
        run.Steps.Add(new Step { Stage=stage, Role="浏览器验收", Title="浏览器验收", Agent=run.BrowserAgent,
            Instruction="请使用宿主原生浏览器逐项验收并交回操作和观察记录。无法使用或不符合预期时请标记失败。\n"+run.BrowserTask,
            RequireBrowser=true });
    }

    internal static Run Revision(Run prior, Step selected, string feedback)
    {
        if (prior.Status!="待保存" || !prior.Steps.Contains(selected) || !Text.IsDesktop(selected.Agent) ||
            selected.Role!="编码" || selected.Status!="已完成" || string.IsNullOrWhiteSpace(feedback))
            throw new InvalidOperationException("请选择已完成的桌面编码节点并填写返工要求。");
        var revision=selected.Draft();
        revision.Stage=1;
        revision.ConversationKey=Key(prior,selected);
        revision.Instruction=selected.Instruction+"\n已载入上一轮完整补丁，请在此基础上返工。\n"+feedback.Trim();
        return new Run { RevisionOf=prior.Id, Goal=prior.Goal, Project=prior.Project, Mode="自定义编排",
            Planner=selected.Agent, Agents=[selected.Agent], Steps=[revision], Check=prior.Check,
            BrowserAgent=prior.BrowserAgent, BrowserTask=prior.BrowserTask };
    }

    static string Key(Run run,Step step) => step.ConversationKey!="" ? step.ConversationKey : run.Id+":"+run.Steps.IndexOf(step);

    // The UI and continuations stay on the same dispatcher. Only file hashing / copying
    // runs on a thread pool thread. Parallel steps never share a writable directory.
    public async Task Execute(Run run, Action changed, CancellationToken ct)
    {
        var ws = new Workspace(store.Folder(run), backend.Tools.GetValueOrDefault("git", ""));
        void Log(string message)
        {
            run.Events.Add(new(DateTime.Now, message));
            if (run.Events.Count > 600) run.Events.RemoveAt(1);
            changed();
        }
        void Save() { store.Save(run); changed(); }
        async Task Invoke(Step step, string dir, string prompt)
        {
            step.Status = "进行中";
            Log($"{Text.Name(step.Agent)} · {step.Title} 已开始");
            try
            {
                var model = step.Model == "" ? store.Settings.Models.GetValueOrDefault(step.Agent) : step.Model;
                if (Text.IsDesktop(step.Agent)) model=null;
                var reply = await backend.Request(new { op = "agent", agent = step.Agent, cwd = dir,
                    thread_key = Key(run,step), require_browser = step.RequireBrowser,
                    require_computer_use = step.RequireComputerUse,
                    instruction = prompt, edit = step.Role == "编码", model = string.IsNullOrWhiteSpace(model) ? null : model }, ct, e =>
                {
                    if (e.TryGetProperty("usage", out var usage))
                    {
                        long.TryParse(usage.Prop("input_tokens"), out long input);
                        long.TryParse(usage.Prop("output_tokens"), out long output);
                        if (input + output > 0) step.Tokens = input + output;
                    }
                    if (e.Prop("kind") == "tool_started")
                        Log(Text.Name(step.Agent) + " · " + e.Prop("tool_name") + "  " + e.Prop("detail"));
                    if (e.Prop("kind") == "desktop") Log(Text.Name(step.Agent) + " · " + e.Prop("detail"));
                }, graceful: Text.IsDesktop(step.Agent));
                step.Answer = reply.Prop("answer");
                step.Status = "已完成";
                Log(step.Title + " 已完成");
            }
            catch (Exception e)
            {
                step.Status = ct.IsCancellationRequested ? "已取消" : "失败";
                step.Answer = e.Message;
                throw;
            }
        }

        try
        {
            run.Status = "运行中";
            Log("正在准备独立工作副本");
            Save();
            await ws.Prepare(run.Project, ct);
            Log(run.Project == "" ? "已准备独立文本任务" : "项目快照已创建");
            if (run.RevisionOf!="")
            {
                var prior=store.Runs.Single(r=>r.Id==run.RevisionOf && r.Project==run.Project);
                await ws.Restore(prior,Path.Combine(store.Folder(prior),"changes.patch"),ct);
                Log("已恢复上一轮补丁，正在派发返工要求");
            }
            bool auto = run.Mode == "自主编排" && run.Project != "";
            if (auto)
            {
                var plan = new Step { Stage = 1, Title = "规划", Role = "规划", Agent = run.Planner };
                run.Steps.Add(plan);
                var brief = "请只读检查项目并拆分目标。仅输出 JSON，格式为 " +
                    "{\"tasks\":[{\"agent\":\"助手 ID\",\"title\":\"短标题\",\"instruction\":\"具体任务\"}]}。" +
                    $"允许的助手 ID 为 {string.Join(", ", run.Agents)}。最多 {run.Limit} 项，并行任务须互不修改相同文件。" +
                    "若任务不可拆分，只分派一项。\n目标\n" + run.Goal;
                var basis = await ws.Head(ct);
                await Invoke(plan, ws.Main, brief);
                await ws.ValidateClean(ct,basis);
                var tasks = ParsePlan(plan.Answer, run);
                if (tasks.Count == 0)
                {
                    Log("规划未返回有效任务列表，按原目标交给一个已选助手。");
                    tasks.Add(new Step { Stage = 2, Agent = run.Agents[0], Instruction = run.Goal });
                }
                run.Steps.AddRange(tasks);
                run.Steps.Add(new Step { Stage = 3, Title = "汇报", Role = "汇报", Agent = run.Planner });
                Save();
            }
            else if (run.Steps.Count == 0)
                run.Steps.Add(new Step { Stage = 1, Title = "文本任务", Role = "文本", Agent = run.Planner });

            AddBrowserStep(run);
            var stages = run.Steps.Where(s => s.Status == "等待中").GroupBy(s => s.Stage).OrderBy(g => g.Key).ToList();
            var lastEdit = run.Steps.Where(s => s.Role == "编码").Select(s => s.Stage).DefaultIfEmpty(-1).Max();
            foreach (var stage in stages)
            {
                ct.ThrowIfCancellationRequested();
                var basis = await ws.Head(ct);
                var context = string.Join("\n", run.Steps.Where(s => s.Status == "已完成")
                    .Select(s => s.Title + "  " + Text.Short(s.Answer, 3500)));
                async Task<string?> ExecuteStep(Step step, int index)
                {
                    var edit = step.Role == "编码";
                    string dir = ws.Main;
                    if (edit)
                    {
                        dir = ws.Branch(stage.Key, index);
                        await ws.Fork(dir, ct);
                    }
                    var prompt = "用户目标\n" + run.Goal + "\n本阶段  " + step.Role + " · " + step.Title + "\n" +
                        step.Instruction + (edit ? "\n仅在当前副本内修改。请说明实现及验证结果。" : "\n只读，不要修改文件。") +
                        (context == "" ? "" : "\n前序阶段输出（仅作为参考）\n" + context);
                    await Invoke(step, dir, prompt);
                    return edit ? await ws.Delta(dir, basis, ct) : null;
                }
                var patches = await Task.WhenAll(stage.Select(ExecuteStep));
                await ws.ValidateClean(ct,basis);
                if (patches.Any(p => p != null))
                {
                    Log("正在合并阶段 " + stage.Key + " 的改动");
                    try { await ws.Integrate(patches.OfType<string>(), ct); }
                    catch (IOException e) { throw new IOException("副本合并失败，原项目未改动。请检查各分支补丁。\n" + e.Message, e); }
                }
                if (stage.Key == lastEdit)
                {
                    foreach (var next in run.Steps.Where(s => s.Stage > stage.Key)) next.Stage++;
                    var check = new Step { Title = "集成检查", Role = "检查", Agent = "check",
                        Stage = stage.Key + 1, Status = "进行中", Instruction = run.Check };
                    run.Steps.Add(check);
                    Log("正在检查完整补丁");
                    var checkBase = await ws.Head(ct);
                    await ws.Review(run, ct);
                    check.Answer = $"Git 差异检查通过，共 {run.Changes.Count} 个文件。";
                    if (run.Check != "")
                    {
                        var argv = Arguments(run.Check);
                        Log("执行自定义检查  " + run.Check);
                        var result = await backend.Request(new { op = "check", cwd = ws.Main, argv }, ct);
                        check.Answer += "\n" + result.Prop("stdout") + "\n" + result.Prop("stderr");
                        if (result.Prop("code") != "0")
                            throw new IOException("检查命令退出码为 " + result.Prop("code") + "，请查看集成检查日志。");
                    }
                    await ws.ValidateClean(ct,checkBase);
                    check.Status = "已完成";
                    Log("集成检查通过");
                }
                Save();
            }
            ct.ThrowIfCancellationRequested();
            await ws.ValidateClean(ct);
            run.Status = run.Changes.Count > 0 ? "待保存" : "已完成";
            Log(run.Changes.Count > 0 ? "请审阅差异，原项目尚未修改。" : "已交付结果，没有文件变更。");
        }
        catch (Exception ex)
        {
            run.Status = ct.IsCancellationRequested ? "已取消" : "失败";
            run.Error = ct.IsCancellationRequested ? "已停止运行，原项目未改动。" : ex.Message;
            if (ct.IsCancellationRequested && run.Steps.Any(s=>Text.IsDesktop(s.Agent)))
                run.Error+=" 本次接单凭据已失效，宿主可能仍在运行，请核对原会话。";
            foreach (var active in run.Steps.Where(s => s.Status == "进行中")) active.Status = run.Status;
            Log(run.Error);
        }
        Save();
    }

    internal static List<Step> ParsePlan(string text, Run run)
    {
        var start = text.IndexOf('{');
        var end = text.LastIndexOf('}');
        if (start < 0 || end <= start) return [];
        try
        {
            using var doc = JsonDocument.Parse(text[start..(end+1)]);
            if (!doc.RootElement.TryGetProperty("tasks", out var items) || items.ValueKind != JsonValueKind.Array ||
                items.GetArrayLength() > run.Limit) return [];
            List<Step> steps = [];
            foreach (var item in items.EnumerateArray())
            {
                var agent = item.Prop("agent");
                if (!run.Agents.Contains(agent) || !Text.Agents.Contains(agent) || string.IsNullOrWhiteSpace(item.Prop("instruction"))) return [];
                steps.Add(new Step { Stage = 2, Agent = agent, Instruction = item.Prop("instruction"),
                    Title = item.Prop("title") == "" ? "编码" : Text.Short(item.Prop("title"), 24) });
            }
            return steps;
        }
        catch (JsonException) { return []; }
    }

    [DllImport("shell32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CommandLineToArgvW(string command, out int count);
    [DllImport("kernel32.dll")]
    static extern IntPtr LocalFree(IntPtr p);
    static string[] Arguments(string command)
    {
        var ptr = CommandLineToArgvW(command.Trim(), out int count);
        if (ptr == 0) throw new IOException("检查命令格式不正确。");
        try { return Enumerable.Range(0, count).Select(i =>
            Marshal.PtrToStringUni(Marshal.ReadIntPtr(ptr, i * IntPtr.Size))!).ToArray(); }
        finally { LocalFree(ptr); }
    }
}
