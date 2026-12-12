using System.Windows.Threading;

namespace Qiao;

internal sealed partial class Desktop
{
    void Launch()
    {
        var r=Draft;
        if(Page=="主页") r.Mode="自主编排";
        bool hasCode=r.Project!="" && (r.Mode!="自定义编排" || r.Steps.Any(s=>s.Role=="编码"));
        string validation()
        {
            if(string.IsNullOrWhiteSpace(r.Goal))return "请先描述希望完成的事情。";
            if(!preview && !Tools.ContainsKey("git"))return "未检测到 Git，请在设置中指定 git.exe。";
            if(!preview && r.Project!="" && !Directory.Exists(r.Project))return "找不到项目文件夹，请重新选择。";
            if(r.Mode=="自定义编排")
            {
                if(r.Steps.Any(s=>s.Title.Trim()==""))return "请填写每个节点的名称。";
                if(r.Steps.Any(s=>s.Role=="编码")&&r.Project=="")return "编码节点需要项目文件夹。";
                if(r.Steps.GroupBy(s=>s.Stage).Any(g=>g.Count()>3))return "每个阶段最多 3 个并行节点。";
                if(r.Steps.Any(s=>!Tools.ContainsKey(s.Agent)))return "部分节点的助手不可用，请在节点属性中重新选择。";
            }
            else if(!Tools.ContainsKey(r.Planner))return Text.IsDesktop(r.Planner)
                ? Text.Name(r.Planner)+" 未连接，请到「设置 → 助手」检查接单服务。":"请选择已安装的助手。";
            else if(r.Mode=="自主编排"&&r.Project!=""&&(r.Agents.Count==0||r.Agents.Any(id=>!Tools.ContainsKey(id))))
                return "请在派发设置中选择已安装的编码助手。";
            if(r.Project!=""&&checkMode=="自定义命令"&&r.Check.Trim()=="")return "请填写检查命令或选择自动检查。";
            if(hasCode&&r.BrowserAgent!="")
            {
                if(!Text.IsDesktop(r.BrowserAgent)||!Tools.ContainsKey(r.BrowserAgent))return "请先连接用于浏览器验收的桌面助手。";
                if(string.IsNullOrWhiteSpace(r.BrowserTask))return "请在验证选项中填写浏览器验收要求。";
            }
            return "";
        }
        if(r.Planner=="") r.Planner=Preferred;
        launchError=validation();
        if(launchError!=""){RenderBody();return;}
        if (checkMode=="自动检查"||r.Project=="")r.Check="";
        if(!hasCode)r.BrowserAgent="";
        if(r.BrowserAgent=="")r.BrowserTask="";
        if(r.Mode=="自主编排")r.Steps.Clear();
        else if(r.Mode=="单项任务")
            r.Steps=[new Step {Stage=1,Title=r.Project==""?"文本任务":"实现",Role=r.Project==""?"文本":"编码",Agent=r.Planner}];
        else CompactStages();
        if(r.Project!="")
        {
            Pref.Projects.RemoveAll(p=>string.Equals(r.Project,p,StringComparison.OrdinalIgnoreCase));
            Pref.Projects.Insert(0,r.Project);
            Pref.Projects=Pref.Projects.Take(25).ToList();
            if(!preview)store.Save();
        }
        Draft=new() {Planner=Preferred,Agents=DefaultAgents.ToList()};
        checkMode="自动检查"; dispatchOpen=false; moreChecks=false; editing=null;
        query="";filter="全部";
        store.Runs.Insert(0,r);
        if(preview)
        {
            if(r.Steps.Count==0)
            {
                r.Steps.Add(new() { Stage=1,Agent=r.Planner,Title="规划",Role="规划" });
                if(r.Project!="")
                {
                    foreach(var id in r.Agents.Take(r.Limit))
                        r.Steps.Add(new() { Stage=2,Agent=id,Title=Text.Name(id)+" 编码" });
                    r.Steps.Add(new() { Stage=3,Agent="check",Title="集成检查",Role="检查" });
                    r.Steps.Add(new() { Stage=4,Agent=r.Planner,Title="汇报",Role="汇报" });
                }
            }
            Engine.AddBrowserStep(r);
            r.Status="预览";
            r.Events.Add(new(DateTime.Now,"流程预览 · 未执行任务，未访问项目文件。"));
            OpenRun(r); return;
        }
        _=Watch(r);
    }

    async Task Watch(Run run)
    {
        using var cts=new CancellationTokenSource();
        active[run.Id]=cts; OpenRun(run);
        var timer=new DispatcherTimer {Interval=TimeSpan.FromMilliseconds(350)};
        void Update()
        {
            timer.Stop();
            GroupList();
            if(Current==run&&Page=="运行"&&RunTab is "流程" or "活动") RenderBody();
        }
        timer.Tick+=(_,_)=>Update();
        try {await new Engine(store,backend).Execute(run,()=>timer.Start(),cts.Token);}
        catch(Exception ex){run.Status="失败";run.Error=ex.Message;}
        finally
        {
            active.Remove(run.Id);
            RefreshRecent();
            Update();
            if(Current==run && Page=="运行") RenderBody();
        }
    }

    async Task SaveToProject(Run run)
    {
        if(preview){Alert("这是示例运行，不会写入任何项目。");return;}
        if(saving||run.Status!="待保存"||!Confirm($"将 {run.Changes.Count} 项变更写入以下文件夹，其中删除 {run.Changes.Count(c=>c.After==null)} 个文件。\n\n{run.Project}\n\n确认已查看补丁并保存？")) return;
        saving=true;RenderBody();
        try
        {
            var ws=new Workspace(store.Folder(run),backend.Tools.GetValueOrDefault("git",""));
            await Task.Run(()=>ws.Deliver(run));
            run.Status="已保存";
            run.Events.Add(new(DateTime.Now,"变更已保存，备份位于运行目录。"));
            store.Save(run);
        }
        catch(Exception ex){ Alert(ex.Message); }
        finally {saving=false;Render();}
    }
}
