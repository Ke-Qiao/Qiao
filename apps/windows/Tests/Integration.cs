using System.Diagnostics;
using System.IO;
using System.Text;
using System.Text.Json;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Threading;
using Qiao;

internal static partial class Program
{
    // The fixture replaces only the vendor CLI. Rust still supervises child processes,
    // reads events and forwards the result to the same WPF client shipped to users.
    static int FakeAgent(string[] args)
    {
        Console.OutputEncoding=new UTF8Encoding(false);
        Console.InputEncoding=new UTF8Encoding(false);
        if (args[0]=="mcp") {Console.WriteLine("[]");return 0;}
        if (!File.Exists(".git") || !File.Exists("../qiao-integration-fixture")) return 70;
        if (args[0]=="fixture-check")
        {
            Console.WriteLine("检查结果 · "+args[1]);
            return args[1]=="success" && File.ReadAllText("文件.txt")=="updated\n" && File.Exists("second.txt") ? 0 : 9;
        }
        var prompt=Console.In.ReadToEnd();
        Console.WriteLine("""{"type":"turn.started"}""");
        var reply="本地测试已完成";
        if (prompt.Contains("WAIT-CANCEL")) {Thread.Sleep(30000);return 10;}
        if (prompt.Contains("请只读检查项目并拆分目标"))
            reply="""{"tasks":[{"agent":"codex","title":"前端","instruction":"EDIT-A"},{"agent":"codex","title":"后端","instruction":"EDIT-B"}]}""";
        if (args.Contains("workspace-write"))
        {
            var assignment=prompt.Split("\n前序阶段输出")[0];
            if (File.Exists(".env") || Directory.Exists(".qiao")) return 71;
            if (assignment.Contains("EDIT-A"))
            {
                File.WriteAllText("文件.txt","updated\n");
                if (File.Exists("delete.txt")) File.Delete("delete.txt");
            }
            if (assignment.Contains("EDIT-B")) File.WriteAllText("second.txt","new\n");
            Console.WriteLine("""{"type":"item.started","item":{"type":"command_execution","command":"git status"}}""");
        }
        Console.WriteLine(JsonSerializer.Serialize(new { type="item.completed", item=new {type="agent_message", text=reply} }));
        Console.WriteLine("""{"type":"turn.completed","usage":{"input_tokens":11,"output_tokens":5}}""");
        return 0;
    }

    static void Check(bool ok,string name)
    {
        if(!ok) throw new InvalidOperationException(name);
        Console.WriteLine("OK  "+name);
    }

    static async Task<string> FixtureGit(string git,string dir,CancellationToken ct,params string[] args)
    {
        var info=new ProcessStartInfo(git) {
            WorkingDirectory=dir, UseShellExecute=false, CreateNoWindow=true,
            RedirectStandardOutput=true, RedirectStandardError=true, StandardOutputEncoding=Encoding.UTF8
        };
        foreach (var key in info.Environment.Keys.Where(k=>k.StartsWith("GIT_",StringComparison.OrdinalIgnoreCase)).ToArray())
            info.Environment.Remove(key);
        info.Environment["GIT_CONFIG_NOSYSTEM"]="1";
        info.Environment["GIT_CONFIG_GLOBAL"]="NUL";
        info.Environment["GIT_OPTIONAL_LOCKS"]="0";
        foreach(var arg in new[] {"-c","core.hooksPath=NUL","-c","core.autocrlf=false",
            "-c","user.name=Qiao tests","-c","user.email=tests@localhost"}.Concat(args))
            info.ArgumentList.Add(arg);
        using var proc=Process.Start(info)!;
        using var stop=ct.Register(()=>Backend.Stop(proc));
        var output=proc.StandardOutput.ReadToEndAsync();
        var error=proc.StandardError.ReadToEndAsync();
        await proc.WaitForExitAsync(ct);
        if(proc.ExitCode!=0) throw new IOException(await error);
        return await output;
    }

    static void RunIntegration(bool headless=false)
    {
        var dispatcher=Dispatcher.CurrentDispatcher;
        var frame=new DispatcherFrame();
        dispatcher.BeginInvoke(async () => {
            try { await Integration(headless); }
            catch(Exception ex){ Console.Error.WriteLine(ex); Environment.ExitCode=1; }
            finally { frame.Continue=false; }
        });
        Dispatcher.PushFrame(frame);
    }

    static async Task Integration(bool headless)
    {
        var root=Directory.CreateTempSubdirectory("Qiao-Desktop-");
        try
        {
            var store=new Store(Path.Combine(root.FullName,"测试 runs"));
            var helper=Path.Combine(AppContext.BaseDirectory,"Qiao.Tests.exe");
            var exe=Path.Combine(AppContext.BaseDirectory,"qiao.exe");
            Check(File.Exists(helper)&&File.Exists(exe),"desktop package contains native CLI");
            store.Settings.Binaries["codex"]=helper;
            store.Settings.Planner="codex";
            var backend=new Backend(store.Settings,exe);
            await backend.Refresh();
            Check(backend.Tools.GetValueOrDefault("codex")==helper && backend.Tools.ContainsKey("git"),
                "Rust inventory resolves the fixture and Git "+backend.Error);
            var project=Directory.CreateDirectory(Path.Combine(root.FullName,"普通 项目")).FullName;
            var original=Path.Combine(project,"文件.txt");
            File.WriteAllText(original,"original\n");
            File.WriteAllText(Path.Combine(project,".env"),"must not travel");
            File.WriteAllText(Path.Combine(project,"delete.txt"),"old file\n");
            var engine=new Engine(store,backend);
            using var timeout=new CancellationTokenSource(TimeSpan.FromSeconds(60));
            async Task Execute(Run r,CancellationToken token)
            {
                Directory.CreateDirectory(store.Folder(r));
                File.WriteAllText(Path.Combine(store.Folder(r),"qiao-integration-fixture"),"");
                await engine.Execute(r,()=>{},token);
                if (r.Status=="失败" && !r.Check.EndsWith("fixture-check fail")) Console.Error.WriteLine(r.Error);
            }
            var auto=new Run { Goal="双分支测试",Project=project,Planner="codex",Agents=["codex"],
                Check="\""+helper+"\" fixture-check success" };
            await Execute(auto,timeout.Token);
            Check(auto.Status=="待保存" && auto.Steps.Count==5 && auto.Steps.All(s=>s.Status=="已完成") &&
                auto.Steps.Count(s=>s.Stage==2)==2,"auto plan, two isolated edits, check and report");
            Check(auto.Events.Any(e=>e.Message.Contains("git")) && auto.Steps.Sum(s=>s.Tokens)==64,
                "normalized activity and token counts");
            Check(auto.Changes.Count==3 && File.ReadAllText(original)=="original\n" && !File.Exists(Path.Combine(project,"second.txt")),
                "no source writes before review");
            Check(new Store(store.Root).Runs.Single().PatchHash==auto.PatchHash,"persisted review can be reopened");
            var ws=new Workspace(store.Folder(auto),backend.Tools["git"]);
            File.WriteAllText(original,"manual change");
            bool blocked=false;
            try { ws.Deliver(auto); } catch(IOException) {blocked=true;}
            Check(blocked&&File.ReadAllText(original)=="manual change"&&File.Exists(Path.Combine(project,"delete.txt")),
                "concurrent edits block delivery before any write");
            File.WriteAllText(original,"original\n");
            ws.Deliver(auto);
            Check(File.ReadAllText(original)=="updated\n"&&!File.Exists(Path.Combine(project,"delete.txt"))&&
                File.ReadAllText(Path.Combine(project,"second.txt"))=="new\n" &&
                Directory.EnumerateDirectories(store.Folder(auto),"backup-*").Any(),"deliver additions, edits, deletions with backup");

            var repo=Directory.CreateDirectory(Path.Combine(root.FullName,"Git 项目")).FullName;
            Task<string> Git(params string[] args)=>FixtureGit(backend.Tools["git"],repo,timeout.Token,args);
            await Git("init","-q","-b","main");
            var tracked=Path.Combine(repo,"文件.txt");
            File.WriteAllText(tracked,"committed\n");
            File.WriteAllText(Path.Combine(repo,".gitignore"),"ignored.txt\n");
            await Git("add","--",".");
            await Git("commit","-qm","baseline");
            File.WriteAllText(tracked,"staged\n");
            await Git("add","--","文件.txt");
            File.WriteAllText(tracked,"unsaved work\n");
            File.WriteAllText(Path.Combine(repo,"keep.txt"),"untracked\n");
            File.WriteAllText(Path.Combine(repo,"ignored.txt"),"ignored\n");
            var head=await Git("rev-parse","HEAD");
            var index=Workspace.Hash(Path.Combine(repo,".git","index"));
            var edit=new Run { Mode="单项任务",Project=repo,Goal="EDIT-A",Planner="codex",
                Steps=[new() {Stage=1,Agent="codex",Role="编码"}] };
            await Execute(edit,timeout.Token);
            var copy=new Workspace(store.Folder(edit),backend.Tools["git"]);
            Check(edit.Status=="待保存" && edit.Changes.Count==1 && edit.Diff.Contains("-unsaved work") &&
                File.ReadAllText(tracked)=="unsaved work\n" && File.Exists(Path.Combine(copy.Main,"keep.txt")) &&
                !File.Exists(Path.Combine(copy.Main,"ignored.txt")),"Git project snapshots working files and respects ignored paths");
            copy.Deliver(edit);
            Check(File.ReadAllText(tracked)=="updated\n" && head==await Git("rev-parse","HEAD") &&
                index==Workspace.Hash(Path.Combine(repo,".git","index")) && await Git("show",":文件.txt")=="staged\n",
                "Git delivery preserves staged content, index and HEAD");

            var failed=new Run {Mode="自定义编排",Goal="EDIT-A",Project=project,Steps=[new() { Stage=1 }],
                Check="\""+helper+"\" fixture-check fail" };
            await Execute(failed,timeout.Token);
            Check(failed.Status=="失败"&&failed.Steps.Last().Answer.Contains("检查结果 · fail"),"failed checks block saving and retain output");

            using var cancel=new CancellationTokenSource(TimeSpan.FromSeconds(2));
            var cancelled=new Run {Mode="单项任务",Planner="codex",Goal="WAIT-CANCEL"};
            await Execute(cancelled,cancel.Token);
            Check(cancelled.Status=="已取消"&&cancelled.Steps.Any(s=>s.Status=="已取消"),"cancel running process");

            if (headless)
            {
                await CheckDesktopApps(root.FullName,backend,store,headless:true);
                return;
            }
            // Non-preview window with a transient run library. Never touch the user's accounts.
            var window=new Desktop(store) { WindowStartupLocation=WindowStartupLocation.Manual,ShowInTaskbar=false,
                ShowActivated=false, Left=-24000,Top=-24000,Width=1240,Height=820 };
            window.Show();
            try
            {
                while(!Find<System.Windows.Controls.TextBlock>(window).Any(t=>t.Text=="后端就绪"))
                    await Task.Delay(50,timeout.Token);
                window.Draft.Goal="请输出中文文本";
                var start=Find<Button>(window).First(b=>AutomationProperties.GetName(b)=="开始规划");
                start.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
                var launched=window.Current ?? throw new Exception("desktop did not launch the text run");
                File.WriteAllText(Path.Combine(store.Folder(launched),"qiao-integration-fixture"),"");
                while(launched.Active) await Task.Delay(50,timeout.Token);
                Check(launched.Status=="已完成" && launched.Steps.Single().Answer=="本地测试已完成",
                    "non-preview WPF home -> Rust -> text result "+launched.Error);
                CheckWorkerPanel(window);
            }
            finally { window.Close(); }
            await CheckWorker(backend,root.FullName,timeout.Token);
            await CheckDesktopApps(root.FullName,backend,store);
        }
        finally
        {
            var resolved=Path.GetFullPath(root.FullName);
            if (Path.GetFullPath(root.Parent!.FullName).Equals(Path.TrimEndingDirectorySeparator(Path.GetTempPath()),StringComparison.OrdinalIgnoreCase)
                && Path.GetFileName(resolved).StartsWith("Qiao-Desktop-",StringComparison.Ordinal) &&
                !root.Attributes.HasFlag(FileAttributes.ReparsePoint))
            {
                var options=new EnumerationOptions { RecurseSubdirectories=true,AttributesToSkip=FileAttributes.ReparsePoint };
                foreach (var file in Directory.EnumerateFiles(resolved,"*",options))
                    if (File.GetAttributes(file).HasFlag(FileAttributes.ReadOnly)) File.SetAttributes(file,FileAttributes.Normal);
                Directory.Delete(resolved,true);
            }
        }
    }
}
