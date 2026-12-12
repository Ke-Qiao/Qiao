namespace Qiao;

internal sealed partial class Desktop
{
    internal Step? editing;
    string checkMode="自动检查";
    static readonly string[] Modes=["自主编排","自定义编排","单项任务"];
    void Compose(string? mode=null)
    {
        if (mode!=null) Draft.Mode=mode;
        launchError="";
        if (Draft.Planner=="") Draft.Planner=Preferred;
        if (Draft.Agents.Count==0) Draft.Agents.AddRange(DefaultAgents);
        if (Draft.Mode!="自主编排") InitNodes();
        Go("新建运行");
    }
    void InitNodes()
    {
        if (Draft.Steps.Count==0)
        {
            var agent=Draft.Agents.FirstOrDefault()??Preferred;
            Draft.Steps.Add(new() {Agent=Preferred,Stage=1,Title="规划",Role="规划"});
            Draft.Steps.Add(new() {Agent=agent,Stage=2,Title="实现",Role="编码"});
            Draft.Steps.Add(new() {Agent=Preferred,Stage=3,Title="汇报",Role="汇报"});
        }
        if(editing==null || !Draft.Steps.Contains(editing)) editing=Draft.Steps[0];
    }

    void Reuse(Run r)
    {
        Draft=new() { Goal=r.Goal, Project=r.Project, Mode=r.Mode, Agents=[..r.Agents], Planner=r.Planner,
            BrowserAgent=r.BrowserAgent, BrowserTask=r.BrowserTask,
            Limit=r.Limit, Check=r.Check, Steps=r.Mode=="自定义编排"?r.Steps.Where(s=>s.Role is not ("检查" or "浏览器验收")).Select(s=>s.Draft()).ToList():[] };
        checkMode=r.Check!=""?"自定义命令":"自动检查";
        Compose();
    }
    FrameworkElement AgentPicker(string current, Action<string> set)
    {
        var strip=H();
        foreach (var id in Text.CliAgents)
        {
            var on=id==current;
            var row=H(Badge(id,20).Gap(r:5),T(Text.Name(id),12,on?Ink:Sub,on));
            if(!Tools.ContainsKey(id)) row.Children.Add(Dot(Amber,6).Gap(l:6));
            strip.Children.Add(ButtonOf(row,()=>{set(id); RenderBody();},on?Tile:Clear,9,4,16)
                .Tip(Tools.ContainsKey(id)?Text.Name(id):"未找到 "+Text.Name(id)+"，可在设置中配置"));
        }
        var app=Text.IsDesktop(current);
        var button=H(Glyph("\uE7F4",13,app?Accent:Sub),T(app?Text.Name(current):"桌面助手",12,app?Ink:Sub,app).Gap(l:5),
            Glyph("\uE70D",9,Sub).Gap(l:6));
        if(app&&!Tools.ContainsKey(current)) button.Children.Add(Dot(Amber,6).Gap(l:5));
        strip.Children.Add(ButtonOf(button,()=>DesktopMenu(current,id=>{set(id);RenderBody();}),app?Tile:Clear,9,6,16)
            .Tip("选择通过宿主接单的桌面助手"));
        return Box(strip,Well,18,3).Left();
    }
    void DesktopMenu(string current,Action<string> set,bool allowNone=false)
    {
        var choices=Text.DesktopAgents.ToDictionary(
            id=>Text.Name(id)+"  ·  "+Tools.GetValueOrDefault(id,"未连接"),id=>id);
        if(allowNone) choices["关闭"]="";
        Menu(choices.Keys,choices.FirstOrDefault(kv=>kv.Value==current).Key??"",name=>set(choices[name]));
    }
    void SelectPlanner(string id)
    {
        if (Draft.Mode=="自主编排" && id!=Draft.Planner)
        {
            if (Text.IsDesktop(id)) Draft.Agents=[id];
            else if (Text.IsDesktop(Draft.Planner) && Draft.Agents.SequenceEqual([Draft.Planner]))
                Draft.Agents=Text.CliAgents.Where(Tools.ContainsKey).ToList();
        }
        Draft.Planner=id;
    }
    FrameworkElement Dispatch()
    {
        var summary=string.Join("、",Draft.Agents.Select(Text.Name));
        var header=H(Glyph(dispatchOpen?"\uE70D":"\uE76C",10).Gap(r:7),T("派发设置",13,Ink,true),
            Pill((summary==""?"未选助手":summary)+" · 最多 "+Draft.Limit+" 项").Gap(l:10));
        var content=V(ButtonOf(header,()=>{dispatchOpen=!dispatchOpen;RenderBody();},null,12,10,10,null,true));
        if(dispatchOpen)
        {
            var options=H();
            var desktopOptions=H();
            foreach (var id in Text.Agents)
            {
                var on=Draft.Agents.Contains(id);
                var agent=H(Badge(id,20).Gap(r:6),T(Text.Name(id),12,Ink,on),
                    Glyph(on?"\uE73E":"\uE739",12,on?Accent:Dim).Gap(l:7));
                var btn=ButtonOf(agent,()=>{
                    if (!Draft.Agents.Remove(id)) Draft.Agents.Add(id); RenderBody();
                },on?BlueBg:Well,9,5,9,on?Wash(Accent,100):Clear).Gap(r:6);
                if (!Tools.ContainsKey(id)) btn.Tip("未检测到此助手");
                (Text.IsDesktop(id)?desktopOptions:options).Children.Add(btn);
            }
            var max=Segments(["1","2","3"],Draft.Limit.ToString(),n=>{Draft.Limit=int.Parse(n);RenderBody();});
            content.Children.Add(V(Rule(),Split(T("规划与汇报",12,Sub),AgentPicker(Draft.Planner==""?Preferred:Draft.Planner,
                SelectPlanner)).Gap(t:10),Split(T("编码助手",12,Sub),V(options,desktopOptions.Gap(t:6))).Gap(t:10),
                Split(T("最大并行任务数",12,Sub),max).Gap(t:10)).Gap(14,0,14,12));
        }
        var controls=V(Box(content,Tile,11,0,Edge));
        var caption=H(Glyph(moreChecks?"\uE70D":"\uE76C",10),T("验证选项",12,Sub).Gap(l:6),Pill(checkMode).Gap(l:9));
        controls.Children.Add(ButtonOf(caption,()=>{moreChecks=!moreChecks;RenderBody();},null,3,4).Left().Gap(t:7));
        if(moreChecks) controls.Children.Add(CheckOptions().Gap(t:7));
        return controls;
    }
    FrameworkElement CheckOptions()
    {
        var row=V(Segments(["自动检查","自定义命令"],checkMode,name=>{checkMode=name;RenderBody();}));
        if(checkMode=="自定义命令")
        {
            row.Children.Add(Field(Draft.Check,"例如  cargo test --locked",s=>Draft.Check=s).Shell.Gap(t:9));
            row.Children.Add(T("将在副本中执行输入的程序及参数。仅对信任的项目使用。",11.5,Sub,false,true).Gap(t:6));
        }
        else row.Children.Add(T("检查 Git 差异和副本状态。要运行项目测试，请填写自定义命令。",11.5,Sub,false,true).Gap(t:7));
        row.Children.Add(Split(T("浏览器验收",12,Ink,true),
            Btn((Draft.BrowserAgent==""?"关闭":Text.Name(Draft.BrowserAgent))+"  ▾",
                ()=>DesktopMenu(Draft.BrowserAgent,id=>{ Draft.BrowserAgent=id;RenderBody(); },true))).Gap(t:10));
        if(Draft.BrowserAgent!="")
        {
            row.Children.Add(Field(Draft.BrowserTask,"填写可访问的网址、要执行的操作和预期结果…",s=>Draft.BrowserTask=s,2).Shell.Gap(t:6));
            row.Children.Add(T("集成检查后在桌面宿主中验收。请确保目标页面可访问，助手需交回操作记录。",11.5,Sub,false,true).Gap(t:5));
        }
        return row;
    }
    static TextBlock Caption(string s) => T(s,12,Sub,true).Gap(t:17,b:8);
    FrameworkElement Composer()
    {
        var goal=Field(Draft.Goal,"直接描述你想完成的目标，无需手动拆分阶段…",GoalChanged,3,false,14);
        var content=V(T("新建运行",22,Ink,true),Caption("任务目标"),goal.Shell,
            Caption("项目文件夹（可选）"),Box(Split(Split(Glyph("\uE8B7",18).Gap(r:12),
                V(T(Draft.Project==""?"选择一个项目文件夹":Path.GetFileName(Draft.Project),13,Ink,true),
                    T(Draft.Project==""?"拖入文件夹，在独立副本中执行修改和检查。":Draft.Project,11.5,Sub).Gap(t:3)),true),
                H(Draft.Project!=""?IconBtn("\uE711","清空",()=>SelectProject(""),12):new Button {Visibility=Visibility.Collapsed},
                Btn("选择…",ChooseProject).Gap(l:6))),Tile,12,13,Edge), Caption("编排方式"));
        var modes=new System.Windows.Controls.Primitives.UniformGrid {Columns=3};
        var icons=new[]{"\uE945","\uE8D3","\uE8B7"};
        var desc=new[]{"描述目标，由 Qiao 拆分任务并选择助手。","在横向画布中编排阶段、助手与分支。","只交给一位助手执行，直接查看结果。"};
        for(int i=0;i<3;i++)
        {
            var mode=Modes[i];
            bool on=Draft.Mode==mode;
            var label=V(Split(Glyph(icons[i],16,on?Accent:Sub).Left(),Glyph("\uE73E",14,on?Accent:Clear)),
                T(mode,14,Ink,true).Gap(t:7,b:4),T(desc[i],12,Sub,false,true));
            modes.Children.Add(ButtonOf(label,()=>{Draft.Mode=mode;if(mode=="自定义编排")InitNodes();RenderBody();},
                on?BlueBg:Tile,13,12,12,on?Accent:Edge,true).Gap(l:i==0?0:5,r:i==2?0:5));
        }
        content.Children.Add(modes);
        if (Draft.Mode=="自定义编排")
        {
            InitNodes();
            content.Children.Add(Editor().Gap(t:16));
            if (Draft.Steps.Any(s=>s.Role=="编码")) content.Children.Add(CheckOptions().Gap(t:14));
        }
        else
        {
            bool auto=Draft.Mode=="自主编排", project=Draft.Project!="";
            var details=V(Split(T(auto?"规划助手":"执行助手",13,Ink,true),AgentPicker(Draft.Planner,SelectPlanner)));
            if(auto)
            {
                var previewNodes=project?new[]{"规划","并行编码","集成检查","汇报"}:new[]{"读取目标","规划与执行","交付文本"};
                var strip=new System.Windows.Controls.Primitives.UniformGrid {Columns=previewNodes.Length};
                for(int i=0;i<previewNodes.Length;i++)
                    strip.Children.Add(Split(Box(T(previewNodes[i],12.5,Ink,true),Well,9,12),
                        i==previewNodes.Length-1?new TextBlock():Glyph("\uE72A",12,Dim).Gap(8,0,8)));
                details.Children.Add(strip.Gap(t:12));
                if(project) details.Children.Add(Dispatch().Gap(t:14));
            }
            else if(project) details.Children.Add(CheckOptions().Gap(t:12));
            else details.Children.Add(T("不选项目时只生成文本结果，不修改文件。",12,Sub).Gap(t:10));
            content.Children.Add(Box(details,Tile,12,15,Edge).Gap(t:16));
        }
        string action=preview?"预览流程":Draft.Mode=="自主编排"?"自主编排并运行":"开始运行";
        var footer=Split(T(launchError!=""?launchError:"Ctrl+Enter "+action,12,launchError==""?Sub:Red,false,true),
            H(Btn("取消",()=>Go(backPage)).Gap(r:9),Btn(action,Launch,"\uE768",true)));
        return Bottom(PageScroll(content,990),Box(footer,Inspector,0,0,Edge).WithPad(25,14));
    }

    FrameworkElement Editor()
    {
        var s=editing!;
        var header=Split(T("管线编排工作台",14,Ink,true),H(
            Btn("并行分支",()=>AddNode(s.Stage),"\uE8D3").Gap(r:6),
            Btn("添加阶段",()=>AddNode(Draft.Steps.Max(n=>n.Stage)+1),"\uE710")));
        var graph=Graph(Draft.Steps,s,true,true);
        var fields=V(Split(T("节点属性",12.5,Sub,true),
            Btn("删除节点",()=>{
                if(Draft.Steps.Count==1) {Alert("请至少保留一个节点。");return;}
                Draft.Steps.Remove(s); editing=Draft.Steps[0]; CompactStages(); RenderBody();
            },"\uE74D",plain:true)));
        var title=Field(s.Title,"节点名称",v=>s.Title=v);
        title.Input.LostKeyboardFocus+=(_,_)=>{if(title.Input.IsVisible && Page=="新建运行") UpdateNodeTitle(s);};
        var stage=Btn("阶段 "+s.Stage+"  ▾",()=>Menu(Enumerable.Range(1,Draft.Steps.Max(n=>n.Stage)+1)
            .Select(n=>"阶段 "+n),"阶段 "+s.Stage,v=>{s.Stage=int.Parse(v[3..]);CompactStages();RenderBody();}));
        var model=Field(s.Model,"模型（默认）",v=>s.Model=v);
        model.Shell.Width=154;
        fields.Children.Add(Split(title.Shell,H(stage.Gap(10,0,10),Text.IsDesktop(s.Agent)?Pill("宿主选择模型"):model.Shell)).Gap(t:5));
        fields.Children.Add(Split(T("执行助手",12,Sub),AgentPicker(s.Agent,id=>{
            s.Agent=id;
            if(Text.IsDesktop(id))s.Model="";
            else s.RequireBrowser=s.RequireComputerUse=false;
        })).Gap(t:10));
        if(Text.IsDesktop(s.Agent))
        {
            fields.Children.Add(Split(T("需交回的操作记录",12,Sub),
                H(Checkbox("宿主浏览器",s.RequireBrowser,v=>s.RequireBrowser=v),
                  Checkbox("Computer Use",s.RequireComputerUse,v=>s.RequireComputerUse=v).Gap(l:14))).Gap(t:10));
        }
        fields.Children.Add(Split(T("任务职责",12,Sub),Segments(["规划","编码","审查","汇报"],s.Role,v=>{
            if (s.Title==s.Role) s.Title=v; s.Role=v; RenderBody();
        })).Gap(t:9));
        fields.Children.Add(Field(s.Instruction,"补充这个节点的具体要求…",v=>s.Instruction=v,2).Shell.Gap(t:10));
        return Box(V(header.Gap(14,10,14,10),Rule(),graph,Rule(),fields.Gap(14,9,14,15)),Tile,13,0,Edge);
    }

    FrameworkElement Checkbox(string label,bool value,Action<bool> set) =>
        ButtonOf(H(Glyph(value?"\uE73E":"\uE739",13,value?Accent:Dim),T(label,12,Ink).Gap(l:6)),
            ()=>{ set(!value); RenderBody(); },value?BlueBg:Well,10,7,9);

    void CompactStages()
    {
        var order=Draft.Steps.Select(s=>s.Stage).Distinct().Order().ToArray();
        foreach(var s in Draft.Steps)s.Stage=Array.IndexOf(order,s.Stage)+1;
    }
    void AddNode(int stage)
    {
        if (Draft.Steps.Count>=12||Draft.Steps.Count(n=>n.Stage==stage)>=3)
        { Alert("单个阶段最多并行 3 项，整条流程最多 12 个节点。"); return; }
        editing=new() {Agent=Preferred,Stage=stage,Title="新任务"};
        Draft.Steps.Add(editing); RenderBody();
    }
}
