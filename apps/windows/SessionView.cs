namespace Qiao;

internal sealed record Session(string Agent, string Project, string Title, string Branch, string Model, DateTime Updated)
{
    public string Subtitle
    {
        get
        {
            var age=DateTime.Now-Updated;
            var time=age.TotalMinutes<1?"刚刚":age.TotalHours<1?$"{(int)age.TotalMinutes} 分钟前":
                age.TotalDays<1?$"{(int)age.TotalHours} 小时前":Updated.ToString("MM 月 dd 日");
            return Text.Name(Agent)+(Model==""||Model==Text.Name(Agent)?"":"   ·   "+Model)+"   ·   "+time;
        }
    }
    public static IEnumerable<Session> Recent(IEnumerable<Run> runs) =>
        runs.Where(r=>!r.Archived&&r.Project!="").SelectMany(r=>r.Steps
            .Where(s=>Text.Agents.Contains(s.Agent)).DistinctBy(s=>s.Agent)
            .Select(s=>new Session(s.Agent,r.Project,r.Title,"",s.Model,r.Created)));
}

internal sealed partial class Desktop
{
    void OpenSession(Session item){session=item; Go("会话");}
    FrameworkElement SessionView(Session item)
    {
        var identity=Split(Badge(item.Agent,38).Gap(r:13),
            V(T(item.Title,19,Ink,true,true),T(item.Subtitle,12,Sub).Gap(t:5)),true);
        var info=V(identity.Gap(b:20),Rule(),Caption("项目文件夹"),T(item.Project,13,Ink,false,true));
        if(item.Branch!="") info.Children.Add(Pill("⑂  "+item.Branch).Left().Gap(t:10));
        var actions=H(Btn("复制标题",()=>CopyText(item.Title),"\uE8C8").Gap(r:8),
            Btn("在此项目新建运行",()=>{
                Draft.Project=item.Project;Draft.Goal=item.Title;Draft.Planner=item.Agent;Compose("自主编排");
            },"\uE710",true));
        info.Children.Add(actions.Gap(t:20));
        var stack=V(Box(info,Tile,15,22,Edge),Caption("同一项目中的会话"));
        foreach(var row in Sessions.Where(s=>s.Project==item.Project))
        {
            stack.Children.Add(ButtonOf(Split(Badge(row.Agent).Gap(r:12),
                V(T(row.Title,13,Ink,true),T(row.Subtitle,12,Sub).Gap(t:4)),true),()=>OpenSession(row),
                row==item?BlueBg:Tile,14,12,10,row==item?Wash(Accent,110):Edge,true).Gap(b:7));
        }
        return PageScroll(stack);
    }
}
