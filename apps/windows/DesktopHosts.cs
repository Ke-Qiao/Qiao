namespace Qiao;

internal sealed partial class Desktop
{
    string hostId="agy-app", hostNotice="";
    bool configuringHost, hostProblem;
    CancellationTokenSource? probingHost;

    FrameworkElement DesktopHostsPanel()
    {
        var agy=hostId=="agy-app";
        var busy=probingHost!=null || configuringHost;
        var status=backend.Hosts.GetValueOrDefault(hostId);
        var badge=preview?"预览":status?.Error is {Length:>0} e?e:
            agy ? status?.Sidecar==true?"接单服务在线":"接单服务未连接":
            status?.Events==true?"事件订阅已连接":status?.Waiting==true?"正在接单":status?.Mcp==true?"MCP 在线":"等待接单程序";
        var tabs=Segments(Text.DesktopAgents.Select(Text.Name).ToArray(),Text.Name(hostId),name=>{
            hostId=Text.DesktopAgents.First(id=>Text.Name(id)==name);
            hostNotice=""; RenderBody();
        });
        tabs.IsEnabled=!busy;
        var heading=Split(T("桌面接单",14,Ink,true),
            H(Pill(badge,status?.Ready==true?Green:Sub),IconBtn("\uE72C","刷新接单状态",()=>_=Refresh()).Gap(l:6)));
        var help=agy?"选择项目，配置服务并重启 Antigravity App。首次接单前检查专用项目权限。":
            "实验性接入。连接 MCP 后，需在宿主中另行设置定时接单"+(hostId=="claude-app"?"，或使用 Claude Code Channel。":"，或连接 Dot 事件订阅。");
        var panel=V(heading,tabs.Left().Gap(t:9),T(help,12,Sub,false,true).Gap(t:10));
        if(agy)
        {
            var input=Field(Pref.AgyProjectId,"Antigravity App 项目 ID",s=>Pref.AgyProjectId=s.Trim());
            input.Input.IsEnabled=!busy&&!preview;
            var find=Btn("选择项目",FindProjects,plain:true)
                .Tip("读取 Antigravity App 的本地项目名称、ID 和已绑定的项目 ID");
            find.IsEnabled=!busy&&!preview;
            panel.Children.Add(Split(input.Shell,find.Gap(l:8)).Gap(t:9));
        }
        var install=Btn(agy?"配置接单服务":"配置 MCP",()=>ConfigureHost(false),primary:true);
        var remove=Btn("移除配置",()=>ConfigureHost(true),plain:true);
        var test=Btn("测试接单",()=>ProbeHost(false));
        var browser=Btn("测试浏览器",()=>ProbeHost(true));
        var computer=Btn("测试桌面操作",()=>ProbeHost(false,true)).Tip("用 Computer Use 点击本机验收窗口中的按钮");
        install.IsEnabled=remove.IsEnabled=!busy&&!preview;
        test.IsEnabled=browser.IsEnabled=computer.IsEnabled=!busy&&!preview&&Tools.ContainsKey(hostId);
        var controls=H(install,remove.Gap(l:4),test.Gap(l:12),browser.Gap(l:6),computer.Gap(l:6));
        if(probingHost!=null) controls.Children.Add(Btn("停止",()=>probingHost?.Cancel(),plain:true).Gap(l:5));
        panel.Children.Add(controls.Gap(t:12));
        if(agy)
        {
            var permissions=H(Btn("检查权限",()=>PickupAccess(null),plain:true),
                Btn("允许接单",()=>PickupAccess(true)).Gap(l:6),
                Btn("撤销",()=>PickupAccess(false),plain:true).Gap(l:4));
            permissions.IsEnabled=!busy&&!preview;
            panel.Children.Add(Split(T("专用项目权限 · 仅领取任务和回传结果",12,Sub,false,true),
                permissions).Gap(t:8));
        }
        var line=hostNotice!=""?hostNotice:preview?"预览模式不会修改配置或启动助手。":
            "MCP "+(status?.Mcp==true?"已连接":"尚未连接，可由宿主按需启动")+" · 测试会使用宿主额度，首次使用可能需要授权。";
        panel.Children.Add(T(line,11.8,hostProblem&&hostNotice!=""?Red:Sub,false,true).Gap(t:9));
        return Box(panel,Tile,12,16,Edge).Gap(b:20);
    }

    async void PickupAccess(bool? grant)
    {
        if(preview || hostId!="agy-app" || probingHost!=null || configuringHost)return;
        var project=Pref.AgyProjectId.Trim();
        if(project==""){Alert("请先选择配置接单服务时使用的 Antigravity 项目。");return;}
        configuringHost=true;hostProblem=false;hostNotice="正在检查专用项目权限…";RenderBody();
        try
        {
            var check=await backend.Request(new {op="app_access",project_id=project},CancellationToken.None);
            var allowed=check.GetProperty("configured").GetBoolean();
            var partial=check.GetProperty("partial").GetBoolean();
            var blocked=check.GetProperty("blocked").GetBoolean();
            hostNotice=blocked?"项目中有要求询问或拒绝的规则，自动接单可能受阻。":
                allowed?"专用项目已配置领取和回传权限。":partial?"专用项目仅配置了一项接单权限。":
                "专用项目尚未配置领取和回传权限。宿主可能拒绝无人值守的任务。";
            if(grant is null || Page!="设置" || hostId!="agy-app" ||
                (grant.Value ? allowed || blocked : !allowed && !partial))return;
            var action=grant.Value?"持续允许":"撤销";
            if(!Confirm($"仅在 Qiao 专用接单项目中{action}以下两个工具的权限？\n\n"+
                $"关联项目 ID  {project}\n\n"+
                "claim_job  领取任务，读取指令和工作副本路径\nfinish_job  回传结果\n\n"+
                "原项目、全局设置和其他工具的权限保持不变。"))return;
            var saved=await backend.Request(new {op="app_access",project_id=project,
                grant=grant.Value,revoke=!grant.Value},CancellationToken.None);
            if(saved.GetProperty("changed").GetBoolean())
                hostNotice=grant.Value?"已允许领取和回传，可直接点「测试接单」。若宿主仍未加载权限，再重启 Antigravity App。":
                    "已撤销两项接单权限。已在运行的任务请到宿主中核对。";
        }
        catch(Exception e){hostNotice=e.Message;hostProblem=true;}
        finally{configuringHost=false;if(Page=="设置")RenderBody();}
    }

    async void FindProjects()
    {
        if (preview || probingHost!=null || configuringHost || hostId!="agy-app") return;
        configuringHost=true; hostProblem=false; hostNotice="正在读取 Antigravity App 项目…"; RenderBody();
        try
        {
            using var timeout=new CancellationTokenSource(TimeSpan.FromSeconds(10));
            var result=await backend.Request(new {op="app_projects",with_names=true},timeout.Token);
            var ids=result.GetProperty("project_ids").EnumerateArray().Select(item=>item.GetString()!).ToArray();
            var names=result.GetProperty("project_names");
            string Label(string id)=>names.TryGetProperty(id,out var name)?$"{name.GetString()}  ·  {id}":id;
            var options=ids.ToDictionary(Label,id=>id,StringComparer.Ordinal);
            hostNotice=ids.Length==0?"请先在 Antigravity App 中创建项目，或手动填写项目 ID。":
                "请选择接单项目。点击「配置接单服务」确认后才会写入。";
            if(Page=="设置" && ids.Length>0)Menu(options.Keys.Order(),Label(Pref.AgyProjectId),label=>{
                if(hostId!="agy-app" || configuringHost || probingHost!=null)return;
                Pref.AgyProjectId=options[label];
                hostNotice="已选择 "+label;
                RenderBody();
            });
        }
        catch(Exception e){hostNotice=e.Message;hostProblem=true;}
        finally {configuringHost=false;if(Page=="设置")RenderBody();}
    }

    async void ConfigureHost(bool remove)
    {
        if (preview || probingHost!=null || configuringHost) return;
        var agy=hostId=="agy-app";
        if(agy && !remove && Pref.AgyProjectId==""){Alert("请先填写 Antigravity App 的项目 ID。");return;}
        var action=remove?"移除":"写入";
        var effect=agy?"MCP 和自动接单服务":"MCP 服务";
        var files=agy?@"~\.gemini\config 下的 mcp_config.json、config.json、sidecars\qiao-desktop\sidecar.json":
            hostId=="codex-app"?"Codex 的 config.toml":"Claude 的 claude_desktop_config.json";
        if(!Confirm($"将为 {Text.Name(hostId)} {action} Qiao 的{effect}配置。\n\n{files}\n\n"+
            (remove?(agy?"如需撤销专用项目的接单权限，请先取消并点「撤销」。\n":"")+"已启动的服务需重启宿主后才会退出。":
                "接单后助手可读取任务指令和副本路径，执行权限由宿主管理。")+"\n\n是否继续？"))return;
        configuringHost=true;hostProblem=false;hostNotice="正在更新配置…"; RenderBody();
        try
        {
            await backend.Request(new { op="app_setup",agent=hostId,project_id=agy?Pref.AgyProjectId:null,remove },CancellationToken.None);
            Pref.DesktopHosts.Remove(hostId);
            if (!remove) Pref.DesktopHosts.Add(hostId);
            Persist();
            hostNotice=agy&&!remove?"已保存。重启 Antigravity App 后点「检查权限」，按需允许自动接单。":
                (remove?"已移除 Qiao 配置。":"配置已保存。")+"请重启宿主后刷新接单状态。";
            await Refresh();
        }
        catch(Exception e){hostNotice=e.Message;hostProblem=true;}
        finally {configuringHost=false;if(Page=="设置")RenderBody();}
    }

    async void ProbeHost(bool browser,bool computer=false)
    {
        if (preview || probingHost!=null || configuringHost) return;
        using var stop=new CancellationTokenSource();
        probingHost=stop;hostProblem=false;hostNotice="正在派发测试任务…";RenderBody();
        try
        {
            void Progress(JsonElement row){
                hostNotice=row.Prop("detail");
                if(Page=="设置")RenderBody();
            }
            if(computer)
            {
                var window=new ControlProbe { Owner=this };
                window.Show();
                hostNotice=await window.Test(backend,hostId,stop,Progress);
            }
            else
            {
                var result=await backend.Request(new {op="app_probe",agent=hostId,browser},stop.Token,Progress,graceful:true);
                hostNotice=result.Prop("message");
            }
        }
        catch(Exception e){
            hostProblem=!stop.IsCancellationRequested;
            hostNotice=hostProblem?e.Message:"已停止等待。接单凭据已撤销，请核对宿主是否仍在运行。";
        }
        finally {probingHost=null;if(Page=="设置")RenderBody();}
    }
}
