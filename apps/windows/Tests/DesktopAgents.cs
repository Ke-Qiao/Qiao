using System.Diagnostics;
using System.IO;
using System.Net.Http;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;
using Qiao;

internal static partial class Program
{
    // Only the vendor endpoint is replaced. The real sidecar launches this exe
    // with its normal argument vector. The Windows App may return the
    // conversation ID only through the sidecar's own event file.
    static int FakeAgentApi(string[] args)
    {
        var path=Environment.GetEnvironmentVariable("QIAO_TEST_WAKE");
        if (path==null || !File.Exists(Path.Combine(path,"fixture")) || args.Length is <2 or >3) return 63;
        var match=Regex.Match(args[^1],@"ticket ([0-9a-f]{32})\.");
        if (!match.Success || args[^1].Contains("DESKTOP-PRIVATE")) return 64;
        var ticket=match.Groups[1].Value;
        var id=args[0]=="send-message"?args[1]:"thread-"+ticket;
        File.WriteAllText(Path.Combine(path,ticket+".tmp"),JsonSerializer.Serialize(new { ticket, id, command=args[0] }));
        var fail=File.Exists(Path.Combine(path,"fail"));
        var events=Path.Combine(path,"qiao-desktop","events");
        if(!fail && args[0]=="new-conversation" && Directory.Exists(events))
        {
            var record=new {error="",payload=new {newConversation=new {prompt=args[^1],conversationId=id}}};
            File.WriteAllText(Path.Combine(events,ticket+".json"),JsonSerializer.Serialize(record));
            Console.WriteLine("""{"ok":true}""");
        }
        else if(!fail) Console.WriteLine(JsonSerializer.Serialize(new { conversationId=id }));
        File.Move(Path.Combine(path,ticket+".tmp"),Path.Combine(path,ticket+".wake"));
        return fail?17:0;
    }

    sealed class Mcp(Process process, CancellationToken ct)
    {
        int id;
        public async Task<JsonElement> Read()
        {
            var line=await process.StandardOutput.ReadLineAsync(ct)
                ?? throw new IOException("MCP host exited: "+await process.StandardError.ReadToEndAsync(ct));
            using var doc=JsonDocument.Parse(line);
            return doc.RootElement.Clone();
        }
        public async Task<JsonElement> Rpc(string method,object args)
        {
            await process.StandardInput.WriteLineAsync(JsonSerializer.Serialize(new {jsonrpc="2.0",id=++id,method,@params=args}));
            var reply=await Read();
            if(reply.Prop("id")!=id.ToString() || !reply.TryGetProperty("result",out var result))
                throw new Exception("MCP failed: "+method+" "+reply.Prop("error"));
            return result;
        }
        public async Task<JsonElement> Call(string name,object arguments,bool error=false)
        {
            var result=await Rpc("tools/call",new {name,arguments});
            var failed=result.TryGetProperty("isError",out var problem)&&problem.GetBoolean();
            if (failed!=error) throw new Exception("Unexpected tool status: "+name+" "+(failed?result.Prop("content"):""));
            return error?default:result.GetProperty("structuredContent");
        }
        public async Task Init(bool wait=false, bool channel=false)
        {
            var hello=await Rpc("initialize",new { protocolVersion="2025-06-18",capabilities=new {},
                clientInfo=new {name="Qiao desktop test",version="1"} });
            if(channel)
                Check(hello.GetProperty("capabilities").GetProperty("experimental").TryGetProperty("claude/channel",out _),
                    "Claude channel handshake");
            await process.StandardInput.WriteLineAsync("""{"jsonrpc":"2.0","method":"notifications/initialized"}""");
            var names=(await Rpc("tools/list",new {})).GetProperty("tools").EnumerateArray().Select(t=>t.Prop("name")).ToHashSet();
            Check(names.SetEquals(wait?["wait_for_job","claim_job","finish_job","job_status"]:["claim_job","finish_job","job_status"]),
                "desktop MCP exposes only host-scoped job tools");
        }
    }

    static async Task CheckDesktopApps(string root,Backend backend,Store store,bool headless=false)
    {
        using var timeout=new CancellationTokenSource(TimeSpan.FromSeconds(120));
        var ct=timeout.Token;
        var state=Path.Combine(root,"app state");
        var wake=Directory.CreateDirectory(Path.Combine(root,"模拟 app")).FullName;
        File.WriteAllText(Path.Combine(wake,"fixture"),"");
        Directory.CreateDirectory(Path.Combine(wake,"qiao-desktop","events"));
        var agentData=Directory.CreateDirectory(Path.Combine(wake,"qiao-desktop","data")).FullName;
        foreach (var name in new[]{"Qiao.Tests.exe","Qiao.Tests.dll","Qiao.Tests.deps.json","Qiao.Tests.runtimeconfig.json","Qiao.Desktop.dll"})
            File.Copy(Path.Combine(AppContext.BaseDirectory,name),Path.Combine(wake,name.EndsWith(".exe")?"fixture-api.exe":name));
        // Match the Windows launcher shipped by Antigravity App. The real
        // batch file forwards its arguments to the vendor binary the same way.
        File.WriteAllText(Path.Combine(wake,"agentapi.bat"),"@echo off\r\n\"%~dp0fixture-api.exe\" %*\r\n",Encoding.ASCII);
        var old=Environment.GetEnvironmentVariable("QIAO_APP_HOME");
        Environment.SetEnvironmentVariable("QIAO_APP_HOME",state);
        var processes=new List<Process>();
        Process Start(string host,params string[] args) => Launch(wake,new[]{"app","--host",host}.Concat(args),false);
        Process Launch(string cwd,IEnumerable<string> args,bool registered,string? home=null)
        {
            var info=new ProcessStartInfo(backend.FileName) {
                UseShellExecute=false, CreateNoWindow=true, WorkingDirectory=cwd,
                RedirectStandardInput=true,RedirectStandardOutput=true,RedirectStandardError=true,
                StandardInputEncoding=new UTF8Encoding(false),StandardOutputEncoding=Encoding.UTF8
            };
            // No vendor executables are searched in this test.
            info.Environment["PATH"]=wake;
            info.Environment["TEMP"]=info.Environment["TMP"]=root;
            info.Environment["QIAO_TEST_WAKE"]=wake;
            info.Environment["ANTIGRAVITY_EXECUTABLE_DATA_DIR"]=agentData;
            if(home!=null)info.Environment["USERPROFILE"]=home;
            if(registered) info.Environment.Remove("QIAO_APP_HOME");
            foreach (var arg in args) info.ArgumentList.Add(arg);
            var p=Process.Start(info)!; processes.Add(p);
            return p;
        }
        Process Registered(string cwd, JsonElement entry,string mode)
        {
            var args=entry.GetProperty("args").EnumerateArray().Select(v=>v.GetString()!).ToArray();
            if(!string.Equals(entry.Prop("command"),backend.FileName,StringComparison.OrdinalIgnoreCase) ||
                !args.SequenceEqual(["app","--host","agy","--state-dir",state,mode]))
                throw new InvalidOperationException("unexpected registration in the temporary host");
            return Launch(cwd,args,true);
        }
        var testHome=Path.Combine(root,"临时 AGY 配置");
        var profile=Path.Combine(testHome,".gemini","config");
        const string selected="36b4e90e-c175-4096-b9bd-166d1fb66961";
        const string dedicated="8405c00c-e61a-4f93-858d-dd0277fae92b";
        async Task<JsonElement> Access(bool grant=false,bool revoke=false)
        {
            var proc=Launch(wake,["desktop"],false,testHome);
            await proc.StandardInput.WriteLineAsync(JsonSerializer.Serialize(new {
                op="app_access",project_id=selected,grant,revoke
            }));
            proc.StandardInput.Close();
            var output=await proc.StandardOutput.ReadToEndAsync(ct);
            await proc.WaitForExitAsync(ct);
            if(proc.ExitCode!=0)throw new InvalidOperationException(await proc.StandardError.ReadToEndAsync(ct));
            using var doc=JsonDocument.Parse(output);
            if(doc.RootElement.TryGetProperty("error",out var error))throw new InvalidOperationException(error.GetString());
            return doc.RootElement.GetProperty("result").Clone();
        }
        async Task<JsonElement> Setup(params string[] flags)
        {
            var proc=Start("agy",new[]{"setup","--config-dir",profile}.Concat(flags).ToArray());
            var output=await proc.StandardOutput.ReadToEndAsync(ct);
            await proc.WaitForExitAsync(ct);
            if(proc.ExitCode!=0)throw new InvalidOperationException(await proc.StandardError.ReadToEndAsync(ct));
            return JsonSerializer.Deserialize<JsonElement>(output);
        }
        async Task<JsonElement> Next()
        {
            while (true)
            {
                var file=Directory.GetFiles(wake,"*.wake").FirstOrDefault();
                if (file!=null)
                {
                    using var doc=JsonDocument.Parse(File.ReadAllText(file));
                    File.Delete(file);
                    return doc.RootElement.Clone();
                }
                await Task.Delay(40,ct);
            }
        }
        async Task<JsonElement> Claim(Mcp client,string ticket)
        {
            var claim=await client.Call("claim_job",new {ticket});
            await client.Call("claim_job",new {ticket},true);
            var status=await client.Call("job_status",new {ticket,token=claim.Prop("token")});
            if(status.Prop("status")!="claimed")throw new Exception("missing claim");
            return claim;
        }
        async Task Finish(Mcp client,JsonElement claim,string result,string? evidence=null)
        {
            var receipt=new { ticket=claim.Prop("ticket"),token=claim.Prop("token"),result,browser_evidence=evidence };
            var answer=await client.Call("finish_job",receipt);
            if(answer.Prop("status")!="received")throw new Exception("missing receipt");
            await client.Call("finish_job",receipt);
        }
        try
        {
            var preview=await Setup("--project-id",selected);
            Check(preview.GetProperty("preview").GetBoolean() && !Directory.Exists(profile),
                "AGY setup preview does not create a profile");
            Directory.CreateDirectory(profile);
            File.WriteAllBytes(Path.Combine(profile,"mcp_config.json"),[]);
            var applied=await Setup("--project-id",selected,"--write");
            var repeated=await Setup("--project-id",selected,"--write");
            var manifest=Path.Combine(profile,"sidecars","qiao-desktop","sidecar.json");
            var activation=JsonSerializer.Deserialize<JsonElement>(File.ReadAllText(Path.Combine(profile,"config.json")))
                .GetProperty("sidecars").GetProperty("qiao-desktop");
            var mcpEntry=JsonSerializer.Deserialize<JsonElement>(File.ReadAllText(Path.Combine(profile,"mcp_config.json")))
                .GetProperty("mcpServers").GetProperty("qiao_desktop");
            var sideEntry=JsonSerializer.Deserialize<JsonElement>(File.ReadAllText(manifest));
            var direct=mcpEntry.GetProperty("tools");
            Check(direct.EnumerateObject().Count()==2 && new[]{"claim_job","finish_job"}.All(name=>
                direct.GetProperty(name).GetProperty("eager").GetBoolean()
                && direct.GetProperty(name).EnumerateObject().Count()==1),
                "AGY registers only the pickup and receipt schemas eagerly without granting permissions");
            Check(applied.GetProperty("changed").GetArrayLength()==3 && repeated.GetProperty("changed").GetArrayLength()==0
                && activation.GetProperty("enabled").GetBoolean() && activation.Prop("projectId")==selected,
                "AGY profile registration is scoped, enabled and idempotent");
            var projectDir=Directory.CreateDirectory(Path.Combine(profile,"projects")).FullName;
            var userFile=Path.Combine(projectDir,selected+".json");
            var serviceFile=Path.Combine(projectDir,dedicated+".json");
            var globalFile=Path.Combine(profile,"config.json");
            var resources=new {resources=new[]{new {folderUri="file:///isolated"}}};
            var sourceJson=JsonSerializer.Serialize(new {id=selected,name="Demo",projectResources=resources,
                permissionGrants=new {v2Migrated=true}});
            var serviceJson=JsonSerializer.Serialize(new {id=dedicated,name="qiao-desktop",projectResources=resources,
                sidecar=new {sidecarId="qiao-desktop"},permissionGrants=new {v2Migrated=true,permissionGrants=new {}}});
            var globalJson=JsonSerializer.Serialize(new {sidecars=new Dictionary<string,object> {
                ["qiao-desktop"]=new {schemaVersion=1,enabled=true,projectId=dedicated}}});
            File.WriteAllText(userFile,sourceJson);
            File.WriteAllText(serviceFile,serviceJson);
            File.WriteAllText(globalFile,globalJson);
            var prior=await Access();
            Check(prior.GetProperty("preview").GetBoolean() && !prior.GetProperty("configured").GetBoolean()
                && File.ReadAllText(serviceFile)==serviceJson,"AGY permission preview keeps the service project intact");
            var permissions=await Access(grant:true);
            var configured=JsonSerializer.Deserialize<JsonElement>(File.ReadAllText(serviceFile));
            Check(permissions.GetProperty("configured").GetBoolean()
                && configured.GetProperty("permissionGrants").GetProperty("permissionGrants").GetProperty("allow")
                    .EnumerateArray().Select(r=>r.GetString()).SequenceEqual(["mcp(qiao_desktop/claim_job)","mcp(qiao_desktop/finish_job)"])
                && (await Setup("--project-id",selected,"--write")).GetProperty("changed").GetArrayLength()==0
                && !(await Access(grant:true)).GetProperty("changed").GetBoolean()
                && File.ReadAllText(userFile)==sourceJson && File.ReadAllText(globalFile)==globalJson,
                "AGY explicit grants affect only the dedicated project and survive registration");
            Check((await Access(revoke:true)).GetProperty("changed").GetBoolean()
                && !(await Access()).GetProperty("configured").GetBoolean()
                && File.ReadAllText(userFile)==sourceJson && File.ReadAllText(globalFile)==globalJson,
                "AGY revoke is independent of registration and original project permissions");
            var side=Registered(Path.GetDirectoryName(manifest)!,sideEntry,"sidecar");
            var transport=Registered(profile,mcpEntry,"mcp");
            var client=new Mcp(transport,ct);
            await client.Init();
            for (int n=0;n<30;n++){
                await backend.Refresh();
                if(backend.Hosts.GetValueOrDefault("agy-app") is {Ready:true,Mcp:true,Sidecar:true}) break;
                if(side.HasExited)throw new Exception(await side.StandardError.ReadToEndAsync(ct));
                await Task.Delay(75,ct);
            }
            Check(backend.Hosts["agy-app"] is {Ready:true,Mcp:true,Sidecar:true} && backend.Preferred=="codex",
                "sidecar + MCP inventory does not override CLI selection");
            var second=Registered(Path.GetDirectoryName(manifest)!,sideEntry,"sidecar");
            await second.WaitForExitAsync(ct);
            Check(second.ExitCode!=0,"only one live sidecar");
            var project=Directory.CreateDirectory(Path.Combine(root,"桌面 自动接单")).FullName;
            var source=Path.Combine(project,"page.txt");
            File.WriteAllText(source,"initial\n");
            var engine=new Engine(store,backend);
            Run run=new() { Mode="单项任务", Goal="DESKTOP-PRIVATE",Planner="agy-app", Project=project,
                Steps=[new() {Stage=1,Agent="agy-app",Role="编码"}],
                BrowserAgent="agy-app",BrowserTask="read page after edit" };
            string? conversation=null;
            for (var attempt=0;attempt<2;attempt++)
            {
                if(attempt==1) run=Engine.Revision(run,run.Steps[0],"REVISION-FEEDBACK");
                store.Runs.Add(run);
                var execution=engine.Execute(run,()=>{},ct);
                var notice=await Next();
                var claim=await Claim(client,notice.Prop("ticket"));
                var task=claim.GetProperty("task");
                var copy=Path.Combine(task.Prop("cwd"),"page.txt");
                if(attempt==0)
                {
                    conversation=notice.Prop("id");
                    // Check what actually survived the Windows batch wrapper.
                    var captured=Path.Combine(wake,"qiao-desktop","events",notice.Prop("ticket")+".json");
                    using var wakeEvent=JsonDocument.Parse(File.ReadAllText(captured));
                    var prompt=wakeEvent.RootElement.GetProperty("payload").GetProperty("newConversation").Prop("prompt");
                    Check(direct.EnumerateObject().All(tool=>prompt.Contains("mcp_qiao_desktop_"+tool.Name))
                        && prompt.Contains("call_mcp_tool") && prompt.Contains("ServerName qiao_desktop")
                        && !prompt.Contains(task.Prop("cwd")) && !prompt.Contains(claim.Prop("token")),
                        "AGY wake names the registered MCP tools and fallback without exposing the workspace or token");
                }
                Check(notice.Prop("id")==conversation && notice.Prop("command")==(attempt==0?"new-conversation":"send-message")
                    && task.GetProperty("edit").GetBoolean() && task.Prop("instruction").Contains("DESKTOP-PRIVATE")
                    && Path.GetFullPath(copy).StartsWith(store.Folder(run)+Path.DirectorySeparatorChar)
                    && (attempt==0?File.ReadAllText(copy)=="initial\n":
                        File.ReadAllText(copy)=="edit\n" && task.Prop("instruction").Contains("REVISION-FEEDBACK")),
                    attempt==0?"wake without prompt, exact ticket claim in copy":"event-only conversation ID keeps rework, patch and feedback in the original conversation");
                var updated=attempt==0?"edit\n":"revised\n";
                File.WriteAllText(copy,updated);
                await Finish(client,claim,"done");
                var review=await Next();
                var check=await Claim(client,review.Prop("ticket"));
                var read=check.GetProperty("task");
                Check(review.Prop("command")=="new-conversation" && read.GetProperty("require_browser").GetBoolean()
                    && !read.GetProperty("edit").GetBoolean() && File.ReadAllText(Path.Combine(read.Prop("cwd"),"page.txt"))==updated,
                    "browser step sees integrated copy");
                await client.Call("finish_job",new {ticket=review.Prop("ticket"),token=check.Prop("token"),result="no evidence"},true);
                await Finish(client,check,"checked","fixture browser observation");
                await execution;
                Check(run.Status=="待保存" && run.Changes.Count==1 && File.ReadAllText(source)=="initial\n" &&
                    run.Events.Any(r=>r.Message.Contains("已领取")) && run.Steps.Last(s=>s.Role=="浏览器验收").Answer.Contains("fixture browser"),
                    "delivery gated on evidence and original unchanged "+run.Error);
                await Finish(client,claim,"done");
                await client.Call("finish_job",new{ ticket=notice.Prop("ticket"),token=claim.Prop("token"),result="different" },true);
                if(File.ReadAllText(Path.Combine(store.Folder(run),"run.json")).Contains(claim.Prop("token")))
                    throw new Exception("receipt persisted in run");
            }
            // Exercise the normal auto-plan path, including simultaneous offers.
            var auto=new Run { Goal="DESKTOP-PRIVATE parallel", Project=project, Planner="agy-app",
                Agents=["agy-app"], Limit=2, BrowserAgent="agy-app", BrowserTask="verify merged candidate" };
            store.Runs.Add(auto);
            var automatic=engine.Execute(auto,()=>{},ct);
            var planner=await Claim(client,(await Next()).Prop("ticket"));
            var planTask=planner.GetProperty("task");
            Check(!planTask.GetProperty("edit").GetBoolean() && planTask.Prop("instruction").Contains("agy-app")
                && !planTask.Prop("instruction").Contains("agy-cli"),"automatic planning uses only the desktop pool");
            await Finish(client,planner,"""{"tasks":[{"agent":"agy-app","title":"A","instruction":"part-A"},{"agent":"agy-app","title":"B","instruction":"part-B"}]}""");
            var workers=new[]{await Claim(client,(await Next()).Prop("ticket")),await Claim(client,(await Next()).Prop("ticket"))};
            var dirs=new HashSet<string>();
            foreach(var worker in workers.Reverse())
            {
                var task=worker.GetProperty("task");
                if(!task.GetProperty("edit").GetBoolean() || !dirs.Add(task.Prop("cwd")))
                    throw new Exception("expected separate writable worktrees");
                var name=task.Prop("cwd")==workers[0].GetProperty("task").Prop("cwd")?"first":"second";
                File.WriteAllText(Path.Combine(task.Prop("cwd"),name+".txt"),name+"\n");
                await Finish(client,worker,"done "+name);
            }
            var verify=await Claim(client,(await Next()).Prop("ticket"));
            var merged=verify.GetProperty("task");
            Check(merged.GetProperty("require_browser").GetBoolean() && !merged.GetProperty("edit").GetBoolean()
                && !dirs.Contains(merged.Prop("cwd")) && new[]{"first","second"}.All(name=>
                    File.ReadAllText(Path.Combine(merged.Prop("cwd"),name+".txt"))==name+"\n"),
                "parallel desktop changes merge before browser verification");
            await Finish(client,verify,"candidate verified","fixture merged observation");
            var report=await Claim(client,(await Next()).Prop("ticket"));
            Check(report.GetProperty("task").Prop("instruction").Contains("fixture merged observation"),
                "browser results reach the desktop reporter");
            await Finish(client,report,"all steps completed");
            await automatic;
            Check(auto.Status=="待保存" && auto.Changes.Count==2 && auto.Steps.Count==6
                && auto.Steps.All(step=>step.Status=="已完成" && step.Agent is "agy-app" or "check")
                && Directory.GetFiles(project).Length==1 && File.ReadAllText(source)=="initial\n",
                "desktop-only auto run preserves the original project");

            var readonlyRun=new Run { Mode="自定义编排", Project=project, Goal="read only",
                Steps=[new Step { Stage=1, Role="汇报", Agent="agy-app", RequireComputerUse=!headless }] };
            store.Runs.Add(readonlyRun);
            var forbidden=engine.Execute(readonlyRun,()=>{},ct);
            var reader=await Claim(client,(await Next()).Prop("ticket"));
            File.WriteAllText(Path.Combine(reader.GetProperty("task").Prop("cwd"),"page.txt"),"unexpected");
            if(headless) await Finish(client,reader,"done");
            else await client.Call("finish_job",new { ticket=reader.Prop("ticket"),token=reader.Prop("token"),
                result="done",computer_evidence="fixture control" });
            await forbidden;
            Check(readonlyRun.Status=="失败" && File.ReadAllText(source)=="initial\n","read-only desktop writes cannot reach delivery");
            var probe=backend.Request(new{op="app_probe",agent="agy-app",browser=true},ct);
            var browser=await Claim(client,(await Next()).Prop("ticket"));
            var text=browser.GetProperty("task").Prop("instruction");
            var url=Regex.Match(text,@"http://127\.0\.0\.1:\d+/[a-f0-9]{32}").Value;
            using var http=new HttpClient(new HttpClientHandler {UseProxy=false,AllowAutoRedirect=false});
            var html=await http.GetStringAsync(url,ct);
            using var response=await http.PostAsync(url+"/reveal",null,ct);
            var code=Regex.Match(await response.Content.ReadAsStringAsync(ct),"<code>([a-f0-9]+)</code>").Groups[1].Value;
            await Finish(client,browser,code,"local HTTP fixture");
            Check(html.Contains("显示验收码") && !html.Contains(code) && (await probe).GetProperty("ok").GetBoolean(),
                "loopback HTTP fixture verifies form submission and returned challenge");
            var replay=backend.Request(new {op="app_probe",agent="agy-app",browser=true},ct);
            var otherBrowser=await Claim(client,(await Next()).Prop("ticket"));
            var otherUrl=Regex.Match(otherBrowser.GetProperty("task").Prop("instruction"),
                @"http://127\.0\.0\.1:\d+/[a-f0-9]{32}").Value;
            using var otherResponse=await http.PostAsync(otherUrl+"/reveal",null,ct);
            otherResponse.EnsureSuccessStatusCode();
            await Finish(client,otherBrowser,code,"replayed test value");
            try { await replay; throw new Exception("replayed browser code was accepted"); }
            catch(InvalidOperationException e) {
                Check(e.Message.Contains("验收码不匹配"),"old challenge rejected despite a fresh HTTP submission");
            }
            if (!headless)
            {
                using var desktopStop=CancellationTokenSource.CreateLinkedTokenSource(ct);
                var window=new ControlProbe { ShowInTaskbar=false,ShowActivated=false,Left=-24000,Top=-24000,
                    WindowStartupLocation=System.Windows.WindowStartupLocation.Manual };
                window.Show();
                try {
                    var interaction=window.Test(backend,"agy-app",desktopStop,_=>{});
                    var task=await Claim(client,(await Next()).Prop("ticket"));
                    Check(task.GetProperty("task").GetProperty("require_computer_use").GetBoolean(),
                        "desktop control request is explicit");
                    window.UpdateLayout();
                    var button=Find<System.Windows.Controls.Button>(window).Single();
                    button.RaiseEvent(new System.Windows.RoutedEventArgs(System.Windows.Controls.Button.ClickEvent));
                    var controlCode=Find<System.Windows.Controls.TextBlock>(window).Single(t=>Regex.IsMatch(t.Text,"^[0-9A-F]{12}$")).Text;
                    var ticket=task.Prop("ticket");
                    var token=task.Prop("token");
                    await client.Call("finish_job",new {ticket,token,result=controlCode,browser_evidence="browser only"},true);
                    await client.Call("finish_job",new {ticket,token,result=controlCode,computer_evidence="WPF fixture action"});
                    Check((await interaction).Contains("交互和回传成功") && !task.ToString().Contains(controlCode),
                        "native window challenge appears only after click and requires computer evidence");
                }
                finally {if(window.IsVisible)window.Close();}
            }
            foreach(var beforeClaim in new[]{true,false})
            {
                // Kill only our disposable qiao probe and keep the same MCP client.
                var owner=Start("agy","probe","--timeout-secs","20");
                var ticket=(await Next()).Prop("ticket");
                var token=beforeClaim ? "" : (await Claim(client,ticket)).Prop("token");
                owner.Kill();
                await owner.WaitForExitAsync(ct);
                if(beforeClaim)await client.Call("claim_job",new {ticket},true);
                else await client.Call("finish_job",new {ticket,token,result="late"},true);
                Check(owner.ExitCode!=0,beforeClaim?"dead dispatcher blocks a delayed claim":"dead dispatcher blocks a late result");
            }
            var updates=new List<string>();
            var resumed=backend.Request(new { op="app_probe",agent="agy-app",browser=false },ct,
                e=>updates.Add(e.Prop("detail")),graceful:true);
            var original=await Claim(client,(await Next()).Prop("ticket"));
            Check(Directory.GetFiles(Path.Combine(state,"agy"),"*.request").Length==1,
                "new dispatch reclaims both orphan requests");
            Backend.Stop(transport);
            await transport.WaitForExitAsync(ct);
            while(!updates.Any(s=>s.Contains("结果尚未确认")))await Task.Delay(50,ct);
            client=new Mcp(Registered(profile,mcpEntry,"mcp"),ct);
            await client.Init();
            while(!updates.Any(s=>s.Contains("连接已恢复")))await Task.Delay(50,ct);
            var challenge=Regex.Match(original.GetProperty("task").Prop("instruction"),"exactly ([a-f0-9]+) ").Groups[1].Value;
            await Finish(client,original,challenge);
            Check((await resumed).GetProperty("ok").GetBoolean() && Directory.GetFiles(wake,"*.wake").Length==0,
                "MCP disconnect is visible and original ticket survives reconnect without re-wake");
            using var cancel=CancellationTokenSource.CreateLinkedTokenSource(ct);
            var pending=backend.Request(new { op="app_probe",agent="agy-app",browser=false },cancel.Token,graceful:true);
            var held=await Claim(client,(await Next()).Prop("ticket"));
            cancel.Cancel();
            try {await pending;throw new Exception("expected cancellation");}catch(OperationCanceledException){}
            await client.Call("finish_job",new {ticket=held.Prop("ticket"),token=held.Prop("token"),result="too late"},true);
            Check(!Directory.EnumerateFiles(Path.Combine(state,"agy"),"*.request").Any(),
                "cancelled owner drops private request and rejects late result");
            File.WriteAllText(Path.Combine(wake,"fail"),"");
            var rejected=backend.Request(new { op="app_probe",agent="agy-app",browser=false },ct);
            await Next();
            try{await rejected; throw new Exception("false positive agentapi launch");}
            catch(InvalidOperationException e){ Check(e.Message.Contains("未自动重发"),"uncertain AGY wake is not retried"); }
            foreach (var host in new[]{"codex","claude"})
            {
                var channel=host=="claude";
                var receiver=new Mcp(channel?Start(host,"mcp","--channel"):Start(host,"mcp"),ct);
                await receiver.Init(!channel,channel);
                var notices=channel?null:Start(host,"events");
                if (!channel)
                    Check((await receiver.Call("wait_for_job",new{wait_seconds=0})).Prop("ticket")=="","empty non-blocking poll");
                var test=backend.Request(new {op="app_probe",agent=host+"-app",browser=false},ct);
                string? notice=null;
                if(notices!=null)
                {
                    using var line=JsonDocument.Parse((await notices.StandardOutput.ReadLineAsync(ct))!);
                    notice=line.RootElement.Prop("notice_id");
                    Check(line.RootElement.EnumerateObject().Count()==2 && notice.Length==64 &&
                        line.RootElement.TryGetProperty("created_ms",out _),"Codex events omit ticket, workspace and prompt");
                    var unrelated=await receiver.Call("wait_for_job",new {notice_id=new string('0',64)});
                    Check(unrelated.Prop("ticket")=="","old notification cannot select another job");
                }
                var eventRow=channel?await receiver.Read():await receiver.Call("wait_for_job",new{wait_seconds=10,notice_id=notice});
                if(channel)Check(eventRow.Prop("method")=="notifications/claude/channel","Claude push notification");
                var ticket=channel?eventRow.GetProperty("params").GetProperty("meta").Prop("ticket"):eventRow.Prop("ticket");
                await client.Call("claim_job",new{ticket},true);
                var job=await Claim(receiver,ticket);
                var code2=Regex.Match(job.GetProperty("task").Prop("instruction"),"exactly ([a-f0-9]+) ").Groups[1].Value;
                await Finish(receiver,job,code2);
                Check((await test).GetProperty("ok").GetBoolean(),host+" host-specific receipt round trip");
                if(notices!=null)
                {
                    notices.StandardInput.Close();
                    await notices.WaitForExitAsync(ct);
                    Check(notices.ExitCode==0,"closing event publisher stops the notification process");
                }
            }
            Check(!Directory.EnumerateFiles(wake,"*.wake").Any(),"no duplicate wakes");
            Backend.Stop(side);await side.WaitForExitAsync(ct);
            await backend.Refresh();
            Check(!backend.Tools.ContainsKey("agy-app"),"no silent CLI fallback after disconnect");
            var removed=await Setup("--remove");
            Check(removed.GetProperty("changed").GetArrayLength()==3 && !File.Exists(manifest)
                && (await Setup("--remove")).GetProperty("changed").GetArrayLength()==0,
                "AGY profile uninstall is idempotent after a complete test run");
        }
        finally
        {
            foreach(var p in processes) { Backend.Stop(p);await p.WaitForExitAsync();p.Dispose(); }
            Environment.SetEnvironmentVariable("QIAO_APP_HOME",old);
        }
    }
}
