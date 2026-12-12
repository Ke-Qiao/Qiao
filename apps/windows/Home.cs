using Microsoft.Win32;

namespace Qiao;

internal sealed partial class Desktop
{
    string agentFilter="全部";
    Session? session;
    bool dispatchOpen, moreChecks;
    readonly HashSet<string> expanded = [];
    string launchError="";
    bool Matches(string s) => s.Contains(query.Trim(),StringComparison.OrdinalIgnoreCase);

    void GroupList()
    {
        groups.Children.Clear();
        void Label(string name) => groups.Children.Add(T(name,11.5,Sub,true).Gap(8,12,0,6));
        void AddRun(Run r)
        {
            var chosen=Page=="运行"&&r==Current;
            var row=Split(Dot(StateColor(r.Status),6).Gap(4,0,9),T(r.Title,12.5,Ink,chosen),true);
            if (r.Status is "待保存" or "失败") row=Split(row,Pill(r.Status,StateColor(r.Status)).Gap(l:4));
            var btn=ButtonOf(row,()=>OpenRun(r),chosen?Selected:Clear,8,6,8,null,true).Tip(r.Title+" · "+r.Status);
            btn.MouseRightButtonUp+=(_,_)=>RunMenu(r);
            groups.Children.Add(btn);
        }
        void Disclosure(string title, bool shown, Action click) =>
            groups.Children.Add(ButtonOf(Split(T(title,11.5,Sub,true),Glyph(shown?"\uE70D":"\uE76C",10)),click,
                null,8,7,7,null,true).Gap(t:7));
        if (filter!="全部") groups.Children.Add(Btn(filter+"  ×",()=>{filter="全部";GroupList();},plain:true).Left());
        var runs=store.Runs.Where(r=>Matches(r.Project+" "+r.Goal)&&(filter=="全部"||filter==r.Status)).ToList();
        if (runs.Any(r=>r.Pinned&&!r.Archived))
        {
            Label("置顶");
            foreach (var r in runs.Where(r=>r.Pinned&&!r.Archived)) AddRun(r);
        }
        var projects=runs.Where(r=>!r.Archived&&!r.Pinned).GroupBy(r=>r.Project).ToList();
        if (projects.Count>0) Label("项目");
        foreach (var project in projects)
        {
            groups.Children.Add(ButtonOf(Split(Glyph("\uE8B7",13).Gap(r:7), T(project.First().Group,12,Sub,true),true),
                ()=>SelectProject(project.Key),null,8,5,7,null,true).Tip(project.Key==""?"独立收件箱":project.Key));
            foreach(var r in project) AddRun(r);
        }
        var local=Sessions.Where(s=>Matches(s.Title+" "+s.Project)).GroupBy(s=>s.Project).ToList();
        if (Pref.Discover && local.Count>0 && filter=="全部")
        {
            Disclosure($"本机 Agent 会话  {local.Count}",showLocal||query!="",()=>{showLocal=!showLocal;GroupList();});
            if (showLocal||query!="")
                foreach(var group in local)
                    groups.Children.Add(ButtonOf(Split(Glyph("\uE8B7",13).Gap(r:8),T(Path.GetFileName(group.Key),12),true),
                        ()=>OpenSession(group.First()),null,8,6,7,null,true).Tip(group.Key));
        }
        if (runs.Any(r=>r.Archived))
        {
            Disclosure($"已归档  {runs.Count(r=>r.Archived)}",showArchive||query!="",()=>{showArchive=!showArchive;GroupList();});
            if (showArchive||query!="") foreach(var r in runs.Where(r=>r.Archived)) AddRun(r);
        }
        if(groups.Children.Count==0 && query!="") Label("没有匹配的项目或运行");
    }

    void RunMenu(Run r)
    {
        var options = new List<string> {r.Pinned?"取消置顶":"置顶","复用配置","打开运行目录"};
        if(!r.Active) options.Add(r.Archived?"移出归档":"归档");
        Menu(options,"",v=>{
            if (v=="打开运行目录")
            {
                if(preview) Alert("示例运行不创建工作目录。");
                else Text.ShowFolder(store.Folder(r));
            }
            else if (v=="复用配置") Reuse(r);
            else
            {
                if (v.Contains("归档")) r.Archived=!r.Archived;
                else r.Pinned=!r.Pinned;
                if(!preview) store.Save(r);
                GroupList();
            }
        });
    }

    void SelectProject(string path)
    {
        Draft.Project=path==""?"":Path.TrimEndingDirectorySeparator(Path.GetFullPath(path));
        launchError="";
        if (Page!="新建运行") Go("主页"); else RenderBody();
    }
    void ChooseProject()
    {
        var picker=new OpenFolderDialog { Title="选择项目文件夹" };
        if(Directory.Exists(Draft.Project)) picker.InitialDirectory=Draft.Project;
        if (picker.ShowDialog(this)==true) SelectProject(picker.FolderName);
    }
    FrameworkElement FolderPicker()
    {
        var folder=Draft.Project==""?"选择项目文件夹":Path.GetFileName(Draft.Project);
        var choose=ButtonOf(H(Glyph("\uE8B7",15,Ink),T(Text.Short(folder,22),12.5,Ink,true).Gap(7,0,9),Glyph("\uE70D",10)),
            ()=>{
                var recent=Pref.Projects.Concat(Sessions.Select(s=>s.Project)).Where(Directory.Exists)
                    .Distinct(StringComparer.OrdinalIgnoreCase).Take(10).ToList();
                if(recent.Count==0) ChooseProject();
                else Menu(new[]{"选择其他文件夹…","不使用项目"}.Concat(recent),Draft.Project,
                    v=>{if(v=="选择其他文件夹…") ChooseProject(); else SelectProject(v=="不使用项目"?"":v);});
            },Tile,10,5,7,Hair).Tip(Draft.Project==""?"选择文件夹  Ctrl+O":Draft.Project);
        var line=H(choose);
        if(Draft.Project!="") line.Children.Add(IconBtn("\uE711","移除项目",()=>SelectProject(""),12).Gap(l:4));
        return line;
    }

    static ScrollViewer PageScroll(UIElement content, int max=1020)
    {
        var group=Box(content,Clear,0);
        group.MaxWidth=max; group.Padding=new(36,28,36,42);
        return Scroll(group);
    }
    void GoalChanged(string s) { Draft.Goal=s; launchError=""; }
    FrameworkElement Home()
    {
        var list=V();
        var missing=Text.Agents.Append("git").Where(id=>!Tools.ContainsKey(id)).ToArray();
        if (!preview && initialized && (missing.Length>0 || backend.Error!=""))
        {
            var tips=H(Glyph("\uE7BA",14,Amber).Gap(r:8),T(backend.Error!=""?"后端暂不可用":$"{missing.Length} 项需要配置",12,Amber,true));
            foreach (var id in missing)
                tips.Children.Add(ButtonOf(H(Dot(Amber,6),T(Text.Name(id),11.5,Ink,true).Gap(l:6),T("未找到",11.5,Sub).Gap(l:5)),
                    ()=>Settings("助手"),Tile,9,4,14).Gap(l:8));
            list.Children.Add(Box(Split(tips,IconBtn("\uE72C","重新检测",()=>_=Refresh(),13)),Wash(Amber,16),12)
                .WithPad(12,6).Gap(b:24));
        }
        var hero=V(T("把一次改动交给一个团队",22,Ink,true),
            T("直接描述目标，由 Qiao 规划任务。也可以从下方选择已有的 Codex、Claude 或 AGY 项目。",12.5,Sub,false,true).Gap(t:5));
        list.Children.Add(hero.Gap(b:26));
        var goal=Field(Draft.Goal,"描述你要完成的事情，例如重构登录流程并补齐集成测试…",GoalChanged,3,true,14.5);
        var actions=H(Btn("自定义编排…",()=>Compose("自定义编排"),"\uE8D3").Gap(r:8),
            Btn(Draft.Project==""?"开始规划":"自主编排",()=>{Draft.Mode="自主编排"; Launch();},"\uE945",true));
        var content=V(goal.Shell.Gap(3,3,3,7),Rule().Gap(b:12));
        if(Draft.Project!="") content.Children.Add(Dispatch());
        else content.Children.Add(Box(Split(Glyph("\uE946",14).Gap(r:8),
            T("未选项目时仅交付文本。需要修改文件，可以拖入文件夹或从下方选择。",12,Sub,false,true),true),Well,9,12));
        if(launchError!="") content.Children.Add(T(launchError,12,Red,false,true).Gap(t:8));
        content.Children.Add(Split(FolderPicker(),actions).Gap(t:14));
        list.Children.Add(Box(content,Tile,16,16,Edge).Gap(b:28));
        list.Children.Add(Projects());
        if(store.Unreadable>0) list.Children.Add(T($"有 {store.Unreadable} 份本地记录无法读取，原文件已保留。",12,Amber).Gap(t:12));
        return PageScroll(list);
    }

    FrameworkElement Projects()
    {
        var sessions=Sessions.Where(s=>Pref.Discover&&(agentFilter=="全部"||Text.Name(s.Agent).StartsWith(agentFilter))).ToList();
        var items=sessions.Select(s=>s.Project).Concat(agentFilter=="全部"?Pref.Projects:[])
            .Distinct(StringComparer.OrdinalIgnoreCase).ToArray();
        var heading=H(T("本机已有 Agent 项目与会话",15,Ink,true),Pill($"{items.Length} 个项目 · {sessions.Count} 条会话").Gap(l:8));
        var tabs=H(Segments(["全部","AGY","Claude","Codex"],agentFilter,v=>{agentFilter=v; RenderBody();}),
            IconBtn("\uE72C","刷新会话  F5",()=>{
                if(preview){agentFilter="全部";expanded.Clear();RenderBody();}
                else _=Refresh();
            },14).Gap(l:7));
        var section=V(Split(V(heading, T("选择会话查看详情，或将项目交给团队。",11.5,Sub).Gap(t:4)),tabs).Gap(b:14));
        foreach (var project in items)
        {
            var records=sessions.Where(s=>s.Project==project).ToList();
            var title=H(Glyph("\uE8B7",15).Gap(r:8),T(Text.Short(Path.GetFileName(project),22),14,Ink,true));
            var branch=records.FirstOrDefault()?.Branch;
            if (!string.IsNullOrWhiteSpace(branch)) title.Children.Add(Box(H(Glyph("branch",12).Gap(r:4),
                T(Text.Short(branch,16),11.5,Sub)),Well,14).WithPad(8,3).Gap(l:8));
            var tools=H();
            foreach (var role in records.Select(s=>s.Agent).Distinct()) tools.Children.Add(Badge(role,21).Gap(r:5));
            tools.Children.Add(IconBtn("\uE8DE","打开文件夹",()=>{
                if(preview)Alert("预览仅显示项目名称和路径，不打开本地文件夹。");
                else Text.ShowFolder(project);
            }));
            tools.Children.Add(IconBtn("\uE710","在此项目新建运行",()=>{Draft.Project=project; Compose();}));
            var name=Split(title,T(project,11.5,Dim).Gap(l:12),true);
            var tile=V(Split(ButtonOf(name,()=>SelectProject(project),null,5,6,7,null,true).Tip(project),tools).Gap(10,8,10,8));
            foreach(var s in records.Take(expanded.Contains(project)?12:3))
            {
                var row=Split(Badge(s.Agent).Gap(r:11),
                    V(T(s.Title,13,Ink,true),T(s.Subtitle,11.5,Sub).Gap(t:3)),true);
                tile.Children.Add(Rule());
                tile.Children.Add(ButtonOf(Split(row,Glyph("\uE76C",11,Dim)),()=>OpenSession(s),null,16,10,9,null,true).Tip(s.Title));
            }
            if (records.Count>3)
                tile.Children.Add(Btn(expanded.Contains(project)?"收起":"显示更多",()=>{
                    if (!expanded.Add(project)) expanded.Remove(project); RenderBody(); }, plain:true));
            section.Children.Add(Box(tile,Tile,13,0,Edge).Gap(b:14));
        }
        if(items.Length==0)
        {
            var empty=V(Glyph("\uE8B7",27,Dim).Gap(b:10),
                T(!Pref.Discover?"本机会话发现已关闭":agentFilter=="全部"?"还没有本机项目":"没有匹配的会话",14,Sub,true),
                T("选择项目文件夹，或把文件夹拖到这里。",12,Sub).Gap(t:5,b:14),
                Btn(!Pref.Discover?"会话发现设置":"选择文件夹",()=>{if(!Pref.Discover)Settings("会话发现");else ChooseProject();}));
            foreach(FrameworkElement el in empty.Children) el.HorizontalAlignment=HorizontalAlignment.Center;
            section.Children.Add(Box(empty,Tile,13,28,Edge));
        }
        return section;
    }
}
