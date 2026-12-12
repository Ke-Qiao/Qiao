using Microsoft.Win32;
using System.Windows.Documents;

namespace Qiao;

internal sealed partial class Desktop
{
    FrameworkElement RunView(Run run)
    {
        var header=V(Split(Split(Glyph("\uE8B7",13).Gap(r:7),T(run.Project==""?run.Group:run.Project,12,Sub),true),
            H(Pill(run.Mode),IconBtn("\uE712","运行菜单",()=>RunMenu(run),16).Gap(l:7))),
            T(run.Title,21,Ink,true).Tip(run.Goal).Gap(b:6));
        var progress=H();
        foreach (var step in run.Steps.OrderBy(s=>s.Stage))
        {
            var line=Box(null,step.Status=="等待中"?Selected:StateColor(step.Status),3);
            line.Width=22; line.Height=4; progress.Children.Add(line.Gap(r:4));
        }
        progress.Children.Add(T($"{run.Steps.Count(s=>s.Status=="已完成")}/{run.Steps.Count} 完成",12,Sub).Gap(l:6));
        progress.Children.Add(Pill(run.Status,StateColor(run.Status)).Gap(l:9));
        if (run.Steps.Sum(s=>s.Tokens)>0)
            progress.Children.Add(T($"{run.Steps.Sum(s=>s.Tokens):N0} tokens",11.5,Sub).Gap(l:10));
        header.Children.Add(progress);
        if(run.Error!="") header.Children.Add(T(Text.Short(run.Error,200),12,Red,false,true).Tip(run.Error).Gap(t:8));

        UIElement center=RunTab switch {
            "活动"=>Activity(run), "交付报告"=>Report(run), "变更"=>Changes(run), _=>Flow(run)
        };
        var actions=H();
        if(active.TryGetValue(run.Id,out var stop))
            actions.Children.Add(Btn("停止运行",()=>{if(Confirm("确定停止这次运行？已生成的副本会保留。"))stop.Cancel();},"\uE71A"));
        else
        {
            actions.Children.Add(Btn(run.Status is "失败" or "已取消" or "已中断"?"重新运行":"复用配置",()=>Reuse(run),"\uE72C"));
            if(run.Changes.Count>0)
            {
                actions.Children.Add(Btn("导出补丁",()=>Export(run)).Gap(l:8));
                if(run.Status=="待保存")
                    actions.Children.Add(RunTab!="变更"?Btn("查看变更",()=>{RunTab="变更";Header();RenderBody();},primary:true).Gap(l:8):
                        Btn(saving?"保存中…":"保存到项目…",()=>_=SaveToProject(run),"\uE74E",true).Gap(l:8));
            }
        }
        var summary=run.Status=="待保存"?$"{run.Changes.Count} 个文件待确认":run.Events.LastOrDefault()?.Message??run.Status;
        var bar=Split(Split(Dot(StateColor(run.Status),10).Gap(r:10),T(summary,12.5,Ink,true).Tip(summary),true),actions);
        var footer=Box(bar,Tile,19,0,Edge).WithPad(17,12).Gap(24,9,24,20);
        footer.MaxWidth=810;
        var shadow=Box(null,Tile,19);
        shadow.Margin=footer.Margin;shadow.MaxWidth=footer.MaxWidth;
        shadow.Effect=new System.Windows.Media.Effects.DropShadowEffect {BlurRadius=22,Opacity=.10,ShadowDepth=3};
        var floatingBar=new Grid();
        floatingBar.Children.Add(shadow);floatingBar.Children.Add(footer);
        return Above(header.Gap(28,16,26,11),Bottom(center,floatingBar));
    }

    FrameworkElement Flow(Run run)
    {
        if (run.Steps.Count==0) return Activity(run);
        var graph=Graph(run.Steps,SelectedStep,false,false);
        if (SelectedStep is not Step step) return graph;
        var header=Split(H(Badge(step.Agent),T(Text.Name(step.Agent)+"  ·  "+step.Role,13,Ink,true).Gap(l:8)),
            IconBtn("\uE711","关闭检查器",()=>{SelectedStep=null;RenderBody();}));
        var title=V(header,T(step.Title,17,Ink,true,true).Gap(t:12),Pill(step.Status,StateColor(step.Status)).Left().Gap(t:9));
        if(run.Status=="待保存" && step.Role=="编码" && step.Status=="已完成" && Text.IsDesktop(step.Agent))
        {
            var feedback=Field("","对这次改动有什么返工要求？",_=>{},2);
            title.Children.Add(feedback.Shell.Gap(t:12));
            title.Children.Add(Btn("在新副本中返工",()=>{
                if(preview || saving) return;
                if(!Tools.ContainsKey(step.Agent)){Alert("请先在设置中检查接单服务。");return;}
                try {
                    var revision=Engine.Revision(run,step,feedback.Input.Text);
                    store.Runs.Insert(0,revision);
                    _=Watch(revision);
                } catch(InvalidOperationException e){ Alert(e.Message); }
            }).Left().Gap(t:6));
        }
        var details=Reader("结果\n\n"+(step.Answer==""?"尚无输出。":step.Answer)+"\n\n任务指令\n\n"+
            (step.Instruction==""?run.Goal:step.Instruction));
        var pane=Box(Above(title,details.Gap(t:14)),Inspector,14,16,Edge).Gap(0,5,18,4);
        pane.Width=310;
        return Split(graph,pane);
    }

    static FrameworkElement Activity(Run run)
    {
        var rows=V();
        foreach(var entry in run.Events.AsEnumerable().Reverse())
        {
            var time=T(entry.At.ToString("HH:mm:ss"),12,Sub);
            time.FontFamily=new("Consolas");
            rows.Children.Add(Split(H(time,Dot(Accent,6).Gap(15,0,14)),T(entry.Message,13,Ink,false,true),true).Gap(16,12,16,12));
            rows.Children.Add(Rule());
        }
        if (run.Events.Count==0) rows.Children.Add(T("等待第一条活动记录…",13,Sub).Gap(16,18,16,18));
        return Scroll(Box(rows,Tile,13,0,Edge).Gap(28,10,28,12));
    }

    FrameworkElement Report(Run run)
    {
        var report=new StringBuilder();
        report.AppendLine("任务目标").AppendLine(run.Goal).AppendLine();
        if(run.Error!="")report.AppendLine(run.Error).AppendLine();
        foreach(var s in run.Steps.OrderByDescending(s=>s.Stage))
            report.AppendLine($"{s.Title}  ·  {Text.Name(s.Agent)}  ·  {s.Status}").AppendLine()
                .AppendLine(s.Answer==""?"尚无输出。":s.Answer).AppendLine();
        var text=report.ToString();
        return Box(Above(Split(T("交付报告",16,Ink,true),Btn("复制报告",()=>CopyText(text),"\uE8C8")),
            Reader(text).Gap(t:12)),Tile,14,18,Edge).Gap(28,10,28,12);
    }

    FrameworkElement Changes(Run run)
    {
        if (run.Changes.Count==0)
            return Box(T("暂无文件变更。文本输出可在「交付报告」中查看。",13,Sub),Tile,13,20,Edge).Gap(28,10,28,12);
        var files=V(T("变更文件  "+run.Changes.Count,13,Ink,true).Gap(8,5,8,11));
        var document=new FlowDocument { PagePadding=new(6), FontFamily=new("Consolas, Microsoft YaHei UI"),
            FontSize=12.5,Foreground=Ink,LineHeight=20 };
        Dictionary<string,Paragraph> anchors=[];
        int n=0;
        foreach (var line in run.Diff.Split('\n'))
        {
            bool add=line.StartsWith('+'), del=line.StartsWith('-'), header=line.StartsWith("diff --git");
            var block=new Paragraph(new System.Windows.Documents.Run(line.TrimEnd('\r'))) {Margin=new(0), Padding=new(5,0,5,0),
                Foreground=add?Green:del?Red:header||line.StartsWith("@@")?Accent:Ink,
                Background=add?Wash(Green,22):del?Wash(Red,20):header?Well:Clear };
            if(header&&anchors.Count<run.Changes.Count) anchors[run.Changes[anchors.Count].File]=block;
            document.Blocks.Add(block);
            if(++n>=3000) {document.Blocks.Add(new Paragraph(new System.Windows.Documents.Run("仅展示前 3000 行，请导出完整补丁审阅。")));break;}
        }
        foreach(var change in run.Changes)
        {
            string kind=change.Before==null?"新增":change.After==null?"删除":"修改";
            var label=Split(T(kind,11,kind=="新增"?Green:kind=="删除"?Red:Accent).Gap(r:7),T(change.File,12),true);
            files.Children.Add(ButtonOf(label,()=>{if(anchors.TryGetValue(change.File,out var p))p.BringIntoView();
                else Alert("此文件不在当前预览范围内，请导出补丁查看。");},null,8,6,7,null,true).Tip(change.File));
        }
        var list=Box(Scroll(files),Inspector,10,8,Edge).Gap(r:10);
        list.Width=195;
        var view=new RichTextBox(document) {IsReadOnly=true,IsDocumentEnabled=false,Background=Clear,BorderThickness=new(0),
            VerticalScrollBarVisibility=ScrollBarVisibility.Auto,IsUndoEnabled=false};
        return Split(list,Box(view,Tile,10,7,Edge),true).Gap(26,8,26,10);
    }

    void CopyText(string text)
    {
        try { Clipboard.SetText(text); }
        catch (Exception) { Alert("剪贴板正忙，请稍后重试。"); }
    }

    void Export(Run run)
    {
        if (preview) {Alert("这是示例差异，预览版不会导出文件。");return;}
        var picker=new SaveFileDialog { Title="导出补丁",FileName="qiao-"+run.Id[..8]+".patch",Filter="Git 补丁|*.patch" };
        if(picker.ShowDialog(this)!=true)return;
        try
        {
            var patch=Path.Combine(store.Folder(run),"changes.patch");
            if(Workspace.Hash(patch)!=run.PatchHash)throw new IOException("补丁已变化，请重新检查。");
            File.Copy(patch,picker.FileName,true);
        }
        catch (Exception e) {Alert(e.Message);}
    }
}
