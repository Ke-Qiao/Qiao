using System.Windows.Shapes;
using System.Windows.Threading;

namespace Qiao;

internal sealed partial class Desktop
{
    readonly Dictionary<Step,TextBlock> nodeTitles=new();
    void UpdateNodeTitle(Step step)
    {
        if(nodeTitles.TryGetValue(step,out var label)) label.Text=step.Title;
    }

    internal static Step? Neighbor(IList<Step> nodes, Step current, Key key)
    {
        var columns=nodes.GroupBy(s=>s.Stage).OrderBy(g=>g.Key).Select(g=>g.ToList()).ToList();
        int col=columns.FindIndex(c=>c.Contains(current));
        if(col<0) return null;
        int row=columns[col].IndexOf(current);
        if(key==Key.Left) col--; else if(key==Key.Right) col++;
        else if(key==Key.Up) row--; else if(key==Key.Down) row++;
        else return null;
        if(col<0 || col>=columns.Count || row<0 || key==Key.Down&&row==columns[col].Count) return null;
        return columns[col][Math.Min(row,columns[col].Count-1)];
    }

    bool focusNode;
    FrameworkElement Graph(List<Step> nodes, Step? selected, bool compact, bool editor)
    {
        nodeTitles.Clear();
        var stages=nodes.GroupBy(n=>n.Stage).OrderBy(g=>g.Key).Select(g=>g.ToList()).ToArray();
        int count=stages.Length;
        var nodeWidth=compact?148:166;
        int height=compact?55:108, gap=compact?32:37, pitch=height+13;
        int max=stages.Length==0?1:stages.Max(s=>s.Count);
        int inset=editor?20:126;
        int total=inset+(nodeWidth+gap)*count+(editor?10:130);
        int high=max*pitch+(compact?54:100);
        int center=high/2+9;
        var canvas=new Canvas {Width=total,Height=high,HorizontalAlignment=HorizontalAlignment.Center,VerticalAlignment=VerticalAlignment.Top};
        void Place(FrameworkElement elem,double x,double y)
        { Canvas.SetLeft(elem,x);Canvas.SetTop(elem,y);canvas.Children.Add(elem); }
        void Wire(double x,double y,double endX,double endY)
        {
            var mid=(x+endX)/2;
            var path=new PathGeometry([new PathFigure(new(x,y),
                [new BezierSegment(new(mid,y),new(mid,endY),new(endX,endY),true)],false)]);
            var stroke=Tone("B8BCC3","62666E");
            Place(new System.Windows.Shapes.Path {Data=path,Stroke=stroke,StrokeThickness=1.3},0,0);
            Place(Dot(stroke,4),endX-2,endY-2);
        }
        double Y(int row,int totalRows) => center+(row-(totalRows-1)/2d)*pitch;
        void Heading(string name,double x,double width)
        {
            var text=T(name,11.5,Sub,true); text.TextAlignment=TextAlignment.Center; text.Width=width;
            Place(text,x,compact?12:22);
        }
        if (!editor)
        {
            Heading("基线",18,86);
            Place(Box(H(Glyph("\uE8B7",13),T(Current?.Project==""?"任务目标":"项目副本",12,Ink,true).Gap(l:5)),Tile,10,10,Hair),12,center-20);
        }
        Button? focus=null;
        void Select(Step s,bool key=false)
        {
            if(editor) editing=s; else SelectedStep=!key&&s==SelectedStep?null:s;
            focusNode=key||editor;
            RenderBody();
        }
        for (int i=0;i<count;i++)
        {
            var column=stages[i];
            int x=inset+i*(nodeWidth+gap);
            string label=editor?"阶段 "+(i+1):column.Count>1?"并行任务":column[0].Role;
            Heading(label,x,nodeWidth);
            for(int j=0;j<column.Count;j++)
            {
                var cy=Y(j,column.Count);
                if(i>0)
                    for(int prev=0;prev<stages[i-1].Count;prev++)
                        Wire(x-gap,Y(prev,stages[i-1].Count),x,cy);
                else if(!editor) Wire(100,center,x,cy);
                if(i==count-1&&!editor) Wire(x+nodeWidth,cy,x+nodeWidth+gap,center);
                var s=column[j];
                var name=T(s.Title,13,Ink,true);
                nodeTitles[s]=name;
                var summary=V(name,T(editor?Text.Name(s.Agent)+" · "+s.Role:Text.Name(s.Agent),11.5,Sub).Gap(t:1));
                var identity=Split(Badge(s.Agent,26).Gap(r:9),summary,true);
                var tile=V(editor?identity:Split(identity,Dot(StateColor(s.Status),8)));
                if(!compact)
                {
                    tile.Children.Add(T(s.Answer!=""?Text.Short(s.Answer,40):s.Instruction==""?s.Role:s.Instruction,12,Sub).Gap(t:8,b:6));
                    tile.Children.Add(Split(T(s.Status,11.5,StateColor(s.Status),true),
                        T(s.Tokens>0?$"{s.Tokens:N0} tokens":"",10.5,Dim)));
                }
                var button=ButtonOf(tile,()=>Select(s),Tile,11,6,12,selected==s?Accent:Edge,true).Tip(s.Title+" · "+Text.Name(s.Agent));
                button.BorderThickness=new(selected==s?2:1);
                button.Width=nodeWidth; button.Height=height;
                var shadow=Box(null,Tile,12);
                shadow.Width=nodeWidth;shadow.Height=height;
                shadow.Effect=new System.Windows.Media.Effects.DropShadowEffect {Opacity=Dark?.20:.065,BlurRadius=7,ShadowDepth=2,Direction=270};
                Place(shadow,x,cy-height/2d);
                button.PreviewKeyDown+=(_,e)=>{
                    if(e.Key is not (Key.Up or Key.Down or Key.Left or Key.Right)) return;
                    e.Handled=true;
                    if(Neighbor(nodes,s,e.Key) is Step next) Select(next,true);
                };
                if(s==selected) focus=button;
                Place(button,x,cy-height/2d);
            }
        }
        if (!editor)
        {
            int x=inset+count*(nodeWidth+gap);
            string label=Current?.Status switch {"待保存"=>"等待保存","已保存"=>"已保存","已完成"=>"查看结果",_=>"交付"};
            Heading("交付",x,106);
            var gate=ButtonOf(H(Glyph("\uE73E",14,Accent),T(label,12,Accent,true).Gap(l:6)),()=>{
                RunTab=Current?.Changes.Count>0?"变更":"交付报告"; Header();RenderBody();
            },BlueBg,12,10,10,Wash(Accent,110));
            gate.Width=106;
            Place(gate,x,center-20);
        }
        var area=Box(Scroll(canvas,true),Dots(),0);
        if(editor)area.Height=high+20;
        if(focus!=null)
        {
            var requestFocus=focusNode;
            focusNode=false;
            Dispatcher.BeginInvoke(DispatcherPriority.Loaded, ()=>{if(focus.IsLoaded){if(requestFocus)focus.Focus();focus.BringIntoView();}});
        }
        return area;
    }
}
