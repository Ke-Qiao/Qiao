using Microsoft.Win32;

namespace Qiao;

internal sealed partial class Desktop
{
    string settingsQuery="";
    static readonly string[] Categories=["常规","助手","模型","算力节点","会话发现","关于"];
    WorkerStandbyEvent? workerReady;
    Task? workerTask;
    string workerWarning="", workerMode="", workerNodeId="", workerHubAddr="", workerCopyNotice="";
    int? workerRttMs;
    bool workerRelayed, workerOnline, workerAlreadyPaired, legacyPairOpen, workerRelayUnavailable;
    string StandbyStatus => workerReady?.LanDiscovery == true ? "待机可发现" : "协助码待机";
    int workerActiveJobs, workerSucceeded, workerFailed;
    string OnlineStatus => (workerActiveJobs==0 ? "已连接，等待任务" : $"正在执行 {workerActiveJobs} 项任务")
        + (workerRttMs is int rtt ? $" · {rtt} ms" : "");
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
            if (settingsQuery==""&&selected=="助手" || settingsQuery!=""&&match("助手 桌面接单 AGY Antigravity 项目 ID Codex Claude 浏览器 验收 MCP Sidecar"))
                result.Children.Add(DesktopHostsPanel());
            Group("助手","本机命令行工具",Text.CliAgents.Append("git").Select(id=>
                (Text.Name(id),Tools.GetValueOrDefault(id,"未找到可执行文件"),(Func<FrameworkElement>)(()=>{
                    var controls=H(Pill(Tools.ContainsKey(id)?"可用":"未找到",Tools.ContainsKey(id)?Green:Amber).Gap(r:10));
                    if(Pref.Binaries.ContainsKey(id))controls.Children.Add(IconBtn("\uE777","恢复自动发现",()=>ToolPath(id,true)));
                    controls.Children.Add(Btn("选择…",()=>ToolPath(id,false)));
                    return controls;
                }))).ToArray());
            Group("助手","派发偏好",("默认规划助手","选用桌面助手后，新建运行默认只派给它，断开时停止派单。",()=>
                AgentPicker(Pref.Planner==""?Preferred:Pref.Planner,id=>{
                    Pref.Planner=id;Draft.Planner=id;
                    Draft.Agents=Text.IsDesktop(id)?[id]:Text.CliAgents.Where(Tools.ContainsKey).ToList();
                    Persist();
                })));
            Group("模型","模型标识",Text.CliAgents.Select(id=>
                (Text.Name(id),"留空时沿用本机助手的设置",(Func<FrameworkElement>)(()=>{
                    var entry=Field(Pref.Models.GetValueOrDefault(id,""),"默认模型",v=>Pref.Models[id]=v.Trim());
                    entry.Shell.Width=235;entry.Input.LostKeyboardFocus+=(_,_)=>Persist();
                    return entry.Shell;
                }))).ToArray());
            Group("算力节点","Worker",("当前节点",preview?"Windows · 示例设备":EffectiveWorkerName(),()=>Pill(workerState,WorkerStatusBrush())));
            if (settingsQuery==""&&selected=="算力节点" || settingsQuery!=""&&match("算力节点 Worker 配对连接 跨设备协作 局域网 协助码 安全码 中继 Wi-Fi 直连 qiao-pair"))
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

    string EffectiveWorkerName() =>
        string.IsNullOrWhiteSpace(Pref.WorkerName) ? (preview ? "Qiao Worker" : Environment.MachineName) : Pref.WorkerName.Trim();

    Brush WorkerStatusBrush()
    {
        if (worker == null) return workerAlreadyPaired ? Green : Sub;
        if (workerOnline || workerState.StartsWith("已连接")) return Green;
        if (workerWarning != "") return Amber;
        return Accent;
    }

    static TextBlock MonoText(string text, double size, Brush? brush = null, bool bold = false, bool wrap = false)
    {
        var tb = T(text, size, brush, bold, wrap);
        tb.FontFamily = new("Cascadia Mono, Consolas, Microsoft YaHei UI");
        if (wrap) tb.TextTrimming = TextTrimming.None;
        return tb;
    }

    static string ModeLabel(string mode) => mode switch
    {
        "lan" => "局域网",
        "relay" => "跨网中继",
        "direct" => "直连协助码",
        _ => string.IsNullOrWhiteSpace(mode) ? "协作" : mode,
    };

    void CopyAssist(string value, string label)
    {
        CopyText(value);
        workerCopyNotice = $"已复制{label}";
        if (Page == "设置") RenderBody();
    }

    FrameworkElement WorkerPanel()
    {
        var name = Field(EffectiveWorkerName(), "默认使用本机名称", v => Pref.WorkerName = v.Trim());
        name.Input.LostKeyboardFocus += (_, _) => Persist();
        name.Input.IsEnabled = worker == null;

        var relay = Field(Pref.RelayAddr ?? "", "例如 relay.example.com:7445", v => Pref.RelayAddr = v.Trim());
        relay.Input.LostKeyboardFocus += (_, _) => Persist();
        relay.Input.IsEnabled = worker == null;

        var info = T(
            preview
                ? "预览展示局域网发现与跨网协助码界面，不会启动后台进程或连接任何设备。"
                : "开启待机后，macOS 控制端可以在同一 Wi-Fi 下发现本机，也可通过协助码配对。",
            12, Sub, false, true);

        var topBadge = preview
            ? Pill("界面预览", Accent)
            : worker == null
                ? Pill(workerAlreadyPaired ? "已配对" : "未启动", workerAlreadyPaired ? Green : Sub)
                : workerOnline
                    ? Pill(workerRelayed ? "中继加密隧道" : "局域网直连", workerRelayed ? Accent : Green)
                    : Pill("待机中", Accent);
        topBadge.VerticalAlignment = VerticalAlignment.Top;

        var startBtn = Btn(
            worker != null ? "停止协作" : "开启协作待机",
            () => _ = ToggleWorker(rePair: false),
            worker != null ? "\uE71A" : "\uE768",
            primary: true);
        startBtn.IsEnabled = !preview;

        var controls = H(startBtn);
        bool showRePair = workerAlreadyPaired || workerReady?.AlreadyPaired == true || workerOnline ||
                          workerState.StartsWith("已配对") || workerState.StartsWith("已连接");
        if (showRePair)
        {
            var rePairBtn = Btn("重新配对", () => _ = ToggleWorker(rePair: true), "\uE72C").Gap(l: 9);
            rePairBtn.IsEnabled = !preview;
            controls.Children.Add(rePairBtn);
        }

        // Same Wi-Fi LAN discovery & live connection status row.
        Brush lanDot;
        string lanTitle;
        string lanSub;
        if (preview)
        {
            lanDot = Green;
            lanTitle = "同一 Wi-Fi 可发现 · 请在 macOS 控制端「工作机 → 扫描附近机器」选择本机";
            lanSub = "示例局域网地址 192.168.1.42 · 端口 54321 · 收到配对请求时将弹窗核对 6 位核对码";
        }
        else if (worker != null && workerOnline)
        {
            lanDot = Green;
            lanTitle = OnlineStatus;
            lanSub = $"节点 {workerNodeId}" +
                     (workerHubAddr != "" ? $" · 控制端 {workerHubAddr}" : "") +
                     (workerRelayed ? " · 已自动启用中继加密隧道" : " · 端到端 TLS 直连");
            if (workerSucceeded+workerFailed>0)
                lanSub += $"\n本次连接已完成 {workerSucceeded} 项，失败 {workerFailed} 项";
        }
        else if (worker != null && workerMode != "")
        {
            lanDot = Accent;
            lanTitle = $"已配对 · {ModeLabel(workerMode)}，正在建立心跳连接…";
            lanSub = workerHubAddr != "" ? $"控制端地址：{workerHubAddr}" : "等待首个心跳确认在线状态。";
        }
        else if (worker != null && workerReady != null)
        {
            if (workerReady.AlreadyPaired)
            {
                lanDot = Accent;
                lanTitle = "已读取本机配对凭证，正在连接控制端…";
                lanSub = "如需切换到新的 macOS 控制端，请点击上方「重新配对」。";
            }
            else if (!workerReady.LanDiscovery)
            {
                lanDot = Amber;
                lanTitle = "局域网自动发现不可用";
                lanSub = "可以使用下方协助码配对。";
            }
            else
            {
                lanDot = Green;
                lanTitle = "同一 Wi-Fi 可发现 · 请在 macOS 控制端「工作机 → 扫描附近机器」选择本机";
                var addrInfo = string.IsNullOrWhiteSpace(workerReady.LanIp)
                    ? $"Offer 端口 {workerReady.OfferPort}"
                    : $"{workerReady.LanIp}:{workerReady.OfferPort}";
                lanSub = $"局域网监听 {addrInfo} · 收到控制端请求时将弹出 6 位核对码确认框";
            }
        }
        else if (worker != null)
        {
            lanDot = Accent;
            lanTitle = "正在启动协作待机服务…";
            lanSub = "正在绑定局域网发现广播与配对监听端口。";
        }
        else
        {
            lanDot = Dim;
            lanTitle = "未开启协作待机";
            lanSub = "点击「开启协作待机」后，同一 Wi-Fi 下的 macOS 控制端「工作机 → 扫描附近机器」即可发现本机。";
        }

        var dot = Dot(lanDot, 8).Gap(0, 4, 10, 0);
        dot.VerticalAlignment = VerticalAlignment.Top;
        var lanRow = Split(
            dot,
            V(T(lanTitle, 12.5, Ink, true, true), T(lanSub, 11.5, Sub, false, true).Gap(t: 3)),
            firstFits: true);

        var primaryBody = V(
            Split(V(T("跨设备协作（局域网发现 & 协助码）", 14, Ink, true), info.Gap(t: 5)).Gap(r: 12), topBadge),
            Caption("节点名称"),
            name.Shell,
            Caption("中继服务器地址（host:port，可选）"),
            relay.Shell,
            T("填写 qiao relay 地址可生成 9 位跨网协助码。留空时沿用本机的中继环境变量。", 11.5, Sub, false, true).Gap(t: 5),
            controls.Gap(t: 14),
            Rule().Gap(t: 16, b: 14),
            lanRow);

        if (workerWarning != "")
        {
            var warnIcon = Glyph("\uE7BA", 13, Amber).Gap(0, 2, 8, 0);
            warnIcon.VerticalAlignment = VerticalAlignment.Top;
            var warn = Box(
                Split(warnIcon, T(workerWarning, 12, Amber, false, true), firstFits: true),
                Wash(Amber, 22), 8, 10, Wash(Amber, 64)).Gap(t: 12);
            primaryBody.Children.Add(warn);
        }

        // Cross-LAN Assist Code card (9-digit Relay Assist Code + Passcode, or Direct Assist Code).
        bool showRelayAssist = preview ||
            (workerReady?.AssistCode is { Length: > 0 } && workerReady?.Passcode is { Length: > 0 });
        bool showDirectAssist = !preview && !showRelayAssist &&
            workerReady?.DirectAssistCode is { Length: > 0 };

        if (showRelayAssist)
        {
            var assistCode = preview ? "482-917-305" : workerReady!.AssistCode!;
            var passcode = preview ? "K7M4P9" : workerReady!.Passcode!;
            var combined = Backend.FormatCombinedAssistCode(assistCode, passcode);
            var relayLabel = preview
                ? "预览示例 · 跨网协助码"
                : string.IsNullOrWhiteSpace(workerReady!.RelayAddr)
                    ? "跨网中继"
                    : $"中继 {workerReady.RelayAddr}";

            var copyBtn = Btn("复制完整协助码", () => CopyAssist(combined, "完整协助码"), "\uE8C8");
            var codeTile = Box(
                V(T("协助码", 11, Sub), MonoText(assistCode, 20, Ink, bold: true).Gap(t: 3)),
                Well, 8, 0, Edge).WithPad(13, 8).Gap(r: 10);
            var passTile = Box(
                V(T("安全码", 11, Sub), MonoText(passcode, 20, Accent, bold: true).Gap(t: 3)),
                Well, 8, 0, Edge).WithPad(13, 8);

            var caption = $"复制完整协助码（{combined}）粘贴到 macOS 控制端即可自动拆分并配对。";
            if (workerCopyNotice != "") caption += $"  ·  {workerCopyNotice}";

            var assistCard = Box(
                V(
                    Split(H(T("跨网协助码", 13, Ink, true), Pill(relayLabel, Accent).Gap(l: 8)), copyBtn),
                    H(codeTile, passTile).Gap(t: 10),
                    T(caption, 11.5, Sub, false, true).Gap(t: 9)),
                Inspector, 10, 14, Edge).Gap(t: 14);
            primaryBody.Children.Add(assistCard);
        }
        else if (showDirectAssist)
        {
            var directCode = workerReady!.DirectAssistCode;
            var copyBtn = Btn("复制直连协助码", () => CopyAssist(directCode, "直连协助码"), "\uE8C8");
            var caption = "可在同一局域网、VPN 或 Tailscale 内直连配对。请仅将协助码交给信任的控制端。";
            if (workerCopyNotice != "") caption += $"  ·  {workerCopyNotice}";

            var directCard = Box(
                V(
                    Split(H(T("直连协助码", 13, Ink, true), Pill("局域网 / VPN / Tailscale", Sub).Gap(l: 8)), copyBtn),
                    Box(MonoText(directCode, 12, Ink, wrap: true), Well, 8, 10, Edge).Gap(t: 9),
                    T(caption, 11.5, Sub, false, true).Gap(t: 8)),
                Inspector, 10, 14, Edge).Gap(t: 14);
            primaryBody.Children.Add(directCard);
        }

        var primaryCard = Box(primaryBody, Tile, 12, 17, Edge).Gap(b: 14);

        // Secondary collapsible card: legacy qiao-pair:// manual pairing link.
        var legacyHeader = Split(
            H(Glyph(legacyPairOpen ? "\uE70D" : "\uE76C", 10).Gap(r: 8),
              T("手动配对链接（兼容旧版 qiao-pair://）", 13, Ink, true)),
            Pill("旧版兼容", Sub));
        var legacyContent = V(ButtonOf(legacyHeader, () => { legacyPairOpen = !legacyPairOpen; RenderBody(); },
            null, 15, 11, 10, null, true).Tip("手动配对链接（兼容旧版 qiao-pair://）"));
        if (legacyPairOpen)
        {
            var uri = new PasswordBox
            {
                Height = 33, Padding = new(8, 5, 8, 5), Background = CanvasBg, Foreground = Ink,
                BorderThickness = new(1), BorderBrush = Hair, CaretBrush = Ink, IsEnabled = !preview && worker == null
            };
            Button? pair = null;
            pair = Btn("配对", async () =>
            {
                if (preview) return;
                if (!uri.Password.StartsWith("qiao-pair://")) { Alert("请粘贴 Hub 签发的配对链接。"); return; }
                pair!.IsEnabled = false;
                try
                {
                    using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(45));
                    await backend.Request(new { op = "pair", uri = uri.Password, name = EffectiveWorkerName() }, cts.Token);
                    workerAlreadyPaired = true;
                    workerState = "已配对";
                    RenderBody();
                }
                catch (Exception) { Alert("未能完成配对，请检查邀请是否有效、网络是否可用或本机是否已配对。"); }
                finally { uri.Clear(); pair.IsEnabled = !preview && worker == null; }
            });
            pair.IsEnabled = !preview && worker == null;
            var legacyNote = T(
                preview
                    ? "此处为旧版手动配对链接预览，不会连接任何设备。"
                    : "仅与信任的 Hub 配对。配对成功后点击上方「开启协作待机」即可保持连接。",
                12, Sub, false, true);
            legacyContent.Children.Add(V(
                Rule(),
                legacyNote.Gap(t: 12),
                Caption("一次性配对链接"),
                uri,
                H(pair).Gap(t: 12)).Gap(17, 0, 17, 16));
        }

        return V(primaryCard, Box(legacyContent, Tile, 12, 0, Edge));
    }

    (bool approve, string? reason) ConfirmLanOffer(string hubName, string hubAddr, string sasCode)
    {
        var hubLabel = string.IsNullOrWhiteSpace(hubName) ? "未知控制端" : hubName;
        var addrLabel = string.IsNullOrWhiteSpace(hubAddr) ? "局域网" : hubAddr;
        var detail =
            $"收到局域网协作配对请求：\n\n" +
            $"控制端：{hubLabel}\n" +
            $"地址：{addrLabel}\n" +
            $"6 位核对码：{sasCode}\n\n" +
            "请确认此 6 位核对码与 macOS 控制端屏幕上显示的一致。\n" +
            "同意后，该控制端将可向本机派发协作任务。";
        var approved = MessageBox.Show(
            this,
            detail,
            "Qiao · 确认局域网配对",
            MessageBoxButton.YesNo,
            MessageBoxImage.Question,
            MessageBoxResult.No) == MessageBoxResult.Yes;
        if (worker != null && !workerOnline)
        {
            workerState = approved ? "正在完成配对" : StandbyStatus;
            if (Page == "设置") RenderBody();
        }
        return (approved, approved ? null : "declined by Windows user");
    }

    internal void HandleWorkerEvent(WorkerStandbyEvent ev)
    {
        switch (ev.Kind)
        {
            case "ready":
                workerReady = ev;
                workerCopyNotice = "";
                workerAlreadyPaired |= ev.AlreadyPaired;
                workerState = ev.AlreadyPaired ? "已配对 · 正在连接" : StandbyStatus;
                break;
            case "offer_pending":
                workerState = "收到配对请求";
                break;
            case "paired":
                workerAlreadyPaired = true;
                workerMode = ev.Mode;
                workerNodeId = ev.NodeId;
                workerHubAddr = ev.HubAddr;
                workerWarning = "";
                workerState = $"已配对 · {ModeLabel(ev.Mode)}";
                workerReady = null;
                workerCopyNotice = "";
                break;
            case "connected":
                workerAlreadyPaired = true;
                if (!string.IsNullOrWhiteSpace(ev.NodeId)) workerNodeId = ev.NodeId;
                workerOnline = ev.Online;
                workerRttMs = ev.RttMs;
                workerRelayed = ev.Relayed;
                if (ev.Online)
                {
                    workerWarning = "";
                    workerState = OnlineStatus;
                }
                else
                {
                    workerState = "连接中断，正在重连";
                }
                break;
            case "jobs":
                workerActiveJobs = ev.ActiveJobs;
                if (ev.FinishedOk == true) workerSucceeded++;
                if (ev.FinishedOk == false) workerFailed++;
                if (workerOnline) workerState = OnlineStatus;
                break;
            case "error":
                workerRelayUnavailable |= ev.RelayUnavailable;
                workerWarning = ev.RelayUnavailable
                    ? "跨网协助码已失效。可改用直连协助码，或停止协作后重新开启待机获取新码。"
                    : ev.Message;
                break;
        }
        // A relay can disconnect just before the CLI finishes emitting its ready event.
        if (workerRelayUnavailable && workerReady?.AssistCode != null)
        {
            workerReady = workerReady with { AssistCode = null, Passcode = null, RelayAddr = null };
            workerCopyNotice = "";
        }
        if (Page == "设置" && (Category == "算力节点" || settingsQuery != "")) RenderBody();
    }

    async Task ToggleWorker(bool rePair = false)
    {
        if (preview) return;
        if (!rePair && worker != null)
        {
            if (Confirm("停止协作将断开当前 Worker 待机与连接，确定继续？")) worker.Cancel();
            return;
        }
        if (rePair && worker != null)
        {
            if (!Confirm("重新配对将停止当前连接并生成新的局域网发现与协助码，确定继续？")) return;
            worker.Cancel();
            if (workerTask != null)
            {
                try { await workerTask; } catch { }
            }
        }
        Persist();
        var run = RunWorkerStandby(rePair);
        workerTask = run;
        await run;
    }

    async Task RunWorkerStandby(bool rePair)
    {
        using var cts = new CancellationTokenSource();
        worker = cts;
        workerReady = null;
        workerWarning = "";
        workerMode = "";
        workerHubAddr = workerNodeId = "";
        workerOnline = false;
        workerActiveJobs = workerSucceeded = workerFailed = 0;
        workerRelayUnavailable = false;
        workerRttMs = null;
        workerRelayed = false;
        workerCopyNotice = "";
        workerState = rePair ? "正在准备重新配对" : "正在启动待机";
        if (Page == "设置") RenderBody();
        try
        {
            await backend.RunWorkerUp(
                EffectiveWorkerName(),
                Pref.RelayAddr,
                rePair,
                ev => Dispatcher.Invoke(() => HandleWorkerEvent(ev)),
                (_, _, hubName, hubAddr, sasCode) =>
                    Dispatcher.InvokeAsync(() => ConfirmLanOffer(hubName, hubAddr, sasCode)).Task,
                cts.Token);
        }
        catch (OperationCanceledException) { }
        catch (Exception e) { Alert(e.Message); }
        finally
        {
            if (ReferenceEquals(worker, cts))
            {
                worker = null;
                workerReady = null;
                workerOnline = false;
                workerRttMs = null;
                workerRelayed = false;
                workerState = workerAlreadyPaired ? "已配对（未运行）" : "未连接";
                if (Page == "设置") RenderBody();
            }
        }
    }
}
