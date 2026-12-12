using Microsoft.Win32;

namespace Qiao;

internal sealed partial class Desktop
{
    string settingsQuery="";
    static readonly string[] Categories=["常规","助手","模型","算力节点","会话发现","关于"];
    void Persist()
    {
        if (!preview) store.Save();
    }
    async void ToolPath(string id,bool reset)
    {
        if (preview) { Alert("预览使用示例工具，不会读取或修改本机配置。"); return; }
        if (reset) Pref.Binaries.Remove(id);
        else
        {
            var choose=new OpenFileDialog {Title="选择 "+Text.Name(id),Filter=id=="git"?"Git|git.exe":"命令行程序|*.exe;*.cmd;*.bat"};
            if(choose.ShowDialog(this)!=true)return;
            Pref.Binaries[id]=choose.FileName;
        }
        Persist();
        await Refresh();
    }

    FrameworkElement SettingsView()
    {
        var result=V();
        string selected=Category;
        bool match(string text)=>settingsQuery==""||text.Contains(settingsQuery,StringComparison.OrdinalIgnoreCase);
        var filter=Field(settingsQuery,"查找设置",s=>{settingsQuery=s;Fill();},plain:true,size:12);
        var field=Box(Split(Glyph("\uE721",12).Gap(r:7),filter.Shell,true),Well,9).WithPad(10,6);
        field.Width=155;field.VerticalAlignment=VerticalAlignment.Center;
        var tabs=Segments(Categories,selected,n=>Settings(n));
        var bar=Split(tabs,field);
        var header=Box(bar,Inspector,0,0,Edge).WithPad(24,14);
        void Fill()
        {
            result.Children.Clear();
            void Group(string category,string name,params (string label,string help,Func<FrameworkElement> control)[] rows)
            {
                if (settingsQuery==""&&category!=selected) return;
                var panel=V();
                foreach(var (label,help,create) in rows)
                {
                    if (!match(category+name+label+help)) continue;
                    var description=V(T(label,13,Ink,true));
                    if(help!="")description.Children.Add(T(help,11.8,Sub,false,true).Gap(t:3));
                    var control=create(); control.VerticalAlignment=VerticalAlignment.Center;
                    if (panel.Children.Count>0) panel.Children.Add(Rule());
                    panel.Children.Add(Split(description.Gap(r:16),control).Gap(17,14,17,14));
                }
                if(panel.Children.Count==0)return;
                result.Children.Add(T(name,12,Sub,true).Gap(4,0,0,8));
                result.Children.Add(Box(panel,Tile,12,0,Edge).Gap(b:22));
            }

            Group("常规","界面",
                ("外观","更改工作台的配色",()=>Segments(["跟随系统","浅色","深色"],Pref.Appearance,v=>{
                    Pref.Appearance=v;Persist();Render();})),
                ("启动时打开","主页提供快速编排和最近项目",()=>Segments(["主页","上次运行"],Pref.OpenLast?"上次运行":"主页",v=>{
                    Pref.OpenLast=v=="上次运行";Persist();Fill();})));
            Group("常规","后端引擎",("qiao 可执行文件",preview?"界面预览模式，不会启动后端。":backend.FileName,
                ()=>Pill(preview?"预览":backend.Version==""?"不可用":"v"+backend.Version,preview?Sub:backend.Version==""?Amber:Green)));
            Group("助手","本机命令行工具",Text.Agents.Append("git").Select(id=>
                (Text.Name(id),Tools.GetValueOrDefault(id,"未找到可执行文件"),(Func<FrameworkElement>)(()=>{
                    var controls=H(Pill(Tools.ContainsKey(id)?"可用":"未找到",Tools.ContainsKey(id)?Green:Amber).Gap(r:10));
                    if(Pref.Binaries.ContainsKey(id))controls.Children.Add(IconBtn("\uE777","恢复自动发现",()=>ToolPath(id,true)));
                    controls.Children.Add(Btn("选择…",()=>ToolPath(id,false)));
                    return controls;
                }))).ToArray());
            Group("助手","派发偏好",("默认规划助手","新建运行使用，缺失时回退到可用的助手",()=>
                AgentPicker(Pref.Planner==""?Preferred:Pref.Planner,id=>{Pref.Planner=id;Draft.Planner=id;Persist();})));
            Group("模型","模型标识",Text.Agents.Select(id=>
                (Text.Name(id),"留空时沿用本机助手的设置",(Func<FrameworkElement>)(()=>{
                    var entry=Field(Pref.Models.GetValueOrDefault(id,""),"默认模型",v=>Pref.Models[id]=v.Trim());
                    entry.Shell.Width=235;entry.Input.LostKeyboardFocus+=(_,_)=>Persist();
                    return entry.Shell;
                }))).ToArray());
            Group("算力节点","Worker",("当前节点",preview?"Windows · 示例设备":Environment.MachineName,()=>Pill(workerState,worker==null?Sub:Green)));
            if (settingsQuery==""&&selected=="算力节点" || settingsQuery!=""&&match("算力节点 Worker 配对连接"))
                result.Children.Add(WorkerPanel());
            Group("会话发现","本机会话",("在主页和侧栏显示会话","展示当前运行库中的项目和助手，关闭后保留历史记录。",
                ()=>Segments(["关闭","开启"],Pref.Discover?"开启":"关闭",v=>{
                    Pref.Discover=v=="开启";Persist();
                    if(preview){GroupList();Fill();}else _=Refresh();
                })));
            Group("会话发现","运行数据",("本地运行库",preview?"示例数据只保留在当前窗口内。":store.Root,
                ()=>preview?Pill("临时数据"):Btn("打开文件夹",()=>Text.ShowFolder(store.Root),"\uE8B7")));
            Group("关于","Qiao",("Qiao for Windows","本地多助手工作台",()=>Pill(preview?"界面预览":"Windows · 0.1.0")),
                ("快捷键","新建运行   Ctrl+N      选择项目   Ctrl+O      搜索   Ctrl+F\n显示侧栏   Ctrl+B      打开设置   Ctrl+,      返回   Esc",()=>new Border()));
            if(result.Children.Count==0)result.Children.Add(T("未找到匹配的设置",13,Sub));
        }
        Fill();
        return Above(header,PageScroll(result,920));
    }

    FrameworkElement WorkerPanel()
    {
        var uri=new PasswordBox {Height=33,Padding=new(8,5,8,5),Background=CanvasBg,Foreground=Ink,
            BorderThickness=new(1),BorderBrush=Hair,CaretBrush=Ink};
        var name=Field(preview?"Qiao Worker":Environment.MachineName,"节点名称",_=>{});
        var info=T(preview?"此处为配对界面预览，不会连接任何设备。":"仅与信任的 Hub 配对。连接后，该 Hub 可将任务发送到本机执行。",12,Sub,false,true);
        var connect=Btn(worker!=null?"断开连接":"连接 Hub",()=>_=ToggleWorker(),primary:true);
        Button? pair=null;
        pair=Btn("配对",async ()=>{
            if(preview)return;
            if(!uri.Password.StartsWith("qiao-pair://")){Alert("请粘贴 Hub 签发的配对链接。");return;}
            pair!.IsEnabled=false;
            try
            {
                using var cts=new CancellationTokenSource(TimeSpan.FromSeconds(45));
                await backend.Request(new{op="pair",uri=uri.Password,name=name.Input.Text},cts.Token);
                workerState="已配对";RenderBody();
            }
            catch(Exception){Alert("未能完成配对，请检查邀请是否有效、网络是否可用或本机是否已配对。");}
            finally {uri.Clear();pair.IsEnabled=true;}
        });
        connect.IsEnabled=!preview; pair.IsEnabled=!preview&&worker==null; uri.IsEnabled=!preview;
        return Box(V(T("连接控制端",14,Ink,true),info.Gap(t:6),Caption("节点名称"),name.Shell,
            Caption("一次性配对链接"),uri,H(pair.Gap(r:9),connect).Gap(t:15)),Tile,12,17,Edge);
    }

    async Task ToggleWorker()
    {
        if(preview)return;
        if(worker!=null){if(Confirm("断开连接将停止当前 Worker 进程，确定继续？"))worker.Cancel();return;}
        using var cts=new CancellationTokenSource();
        worker=cts;workerState="正在连接";RenderBody();
        try
        {
            await backend.Serve(cts.Token,s=>{workerState=s;if(Page=="设置")RenderBody();});
        }
        catch(OperationCanceledException){}
        catch(Exception e){Alert(e.Message);}
        finally {worker=null;workerState="未连接";if(Page=="设置")RenderBody();}
    }
}
