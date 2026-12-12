using Microsoft.Win32;
using System.Windows.Media.Imaging;
using System.Windows.Shell;
using System.Windows.Threading;

namespace Qiao;

internal static class App
{
    [STAThread]
    public static void Main()
    {
#if PREVIEW_ONLY
        bool demo = true;
#else
        bool demo = Environment.GetCommandLineArgs().Contains("--preview");
#endif
        using var gate = new Mutex(true, demo ? @"Local\Qiao.Preview.v1" : @"Local\Qiao.Desktop.v1", out var first);
        if (!first) { MessageBox.Show("Qiao 已在运行，请从任务栏打开。","Qiao"); return; }
        try
        {
            var app = new Application();
            var root = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Qiao", "Desktop");
            if (demo) root=Path.Combine(Path.GetTempPath(),"Qiao-Preview-"+Guid.NewGuid().ToString("N"));
            var window=new Desktop(new Store(root), demo);
            if(demo) window.LoadExamples();
            app.Run(window);
            if(demo && !Directory.EnumerateFileSystemEntries(root).Any()) Directory.Delete(root);
        }
        catch (Exception e) { MessageBox.Show(e.GetBaseException().Message, "无法打开 Qiao"); }
    }
}

internal sealed partial class Desktop : Window
{
    readonly Store store;
    readonly Backend backend;
    Preferences Pref => store.Settings;
    readonly bool preview;
    internal readonly Dictionary<string, string> PreviewTools = [];
    Dictionary<string,string> Tools => preview ? PreviewTools : backend.Tools;
    string Preferred => preview ? "codex" : backend.Preferred;
    // Do not add a desktop host to the automatic routing pool simply because it is online.
    IEnumerable<string> DefaultAgents => Text.IsDesktop(Preferred)
        ? [Preferred] : Text.CliAgents.Where(Tools.ContainsKey);
    readonly Dictionary<string,CancellationTokenSource> active = [];
    readonly Border body = new(), rail = new(), top = new();
    readonly Grid shell = new();
    readonly ColumnDefinition sideColumn = new();
    StackPanel groups = new();
    TextBox? search;
    internal string Page = "主页", RunTab = "流程", Category="常规";
    string query = "", filter = "全部", backPage="主页";
    bool hideSide, showArchive, showLocal, initialized, saving;
    internal Run? Current;
    internal Step? SelectedStep;
    internal Run Draft = new();
    internal readonly List<Session> Sessions = [];
    CancellationTokenSource? worker;
    string workerState = "未连接";

    public Desktop(Store store, bool preview = false)
    {
        this.store=store; this.preview=preview;
        backend=new Backend(Pref, Path.Combine(AppContext.BaseDirectory, "qiao.exe"));
        var module=typeof(Desktop).Assembly.GetName().Name;
        Resources.MergedDictionaries.Add(new ResourceDictionary {Source=new Uri("pack://application:,,,/"+module+";component/Chrome.xaml")});
        Title=preview?"Qiao · 界面预览":"Qiao";
        Icon=BitmapFrame.Create(new Uri("pack://application:,,,/"+typeof(Desktop).Assembly.GetName().Name+";component/Qiao.ico"));
        FontFamily=new("Segoe UI, Microsoft YaHei UI"); FontSize=13;
        WindowStartupLocation=WindowStartupLocation.CenterScreen;
        Width=Math.Min(1320, SystemParameters.WorkArea.Width*.94);
        Height=Math.Min(860, SystemParameters.WorkArea.Height*.93);
        MinWidth=930; MinHeight=620;
        WindowChrome.SetWindowChrome(this,new WindowChrome { CaptionHeight=0, GlassFrameThickness=new(0),
            ResizeBorderThickness=new(6), UseAeroCaptionButtons=false, CornerRadius=new(0) });
        TextOptions.SetTextFormattingMode(this,TextFormattingMode.Ideal);
        TextOptions.SetTextRenderingMode(this,TextRenderingMode.Grayscale);
        UseLayoutRounding=true; SnapsToDevicePixels=true;
        shell.ColumnDefinitions.Add(sideColumn); shell.ColumnDefinitions.Add(new());
        shell.RowDefinitions.Add(new() { Height=new(50) }); shell.RowDefinitions.Add(new());
        Grid.SetRowSpan(rail,2); Grid.SetColumn(body,1); Grid.SetColumn(top,1); Grid.SetRow(body,1);
        shell.Children.Add(rail); shell.Children.Add(top); shell.Children.Add(body);
        Content=shell;
        PreviewKeyDown+=Keys;
        PreviewDragOver+=(_,e)=>{if(e.Data.GetDataPresent(DataFormats.FileDrop)) {e.Effects=DragDropEffects.Copy; e.Handled=true;}};
        AllowDrop=true;
        Drop+=(_,e)=>{
            if(e.Data.GetData(DataFormats.FileDrop) is string[] {Length:1} files && Directory.Exists(files[0]))
                SelectProject(files[0]);
        };
        Closing+=(_,e)=>{
            if (saving || configuringHost) { e.Cancel=true; return; }
            if ((active.Count>0 || worker!=null || probingHost!=null) && !Confirm("关闭窗口会停止运行中的任务和 Worker 连接。确定退出？"))
            { e.Cancel=true; return; }
            foreach (var item in active.Values) item.Cancel();
            worker?.Cancel();
            probingHost?.Cancel();
        };
        Loaded+=async (_,_)=>{
            if (preview) return;
            if (Pref.OpenLast && store.Runs.FirstOrDefault(r=>!r.Archived) is { } last) OpenRun(last);
            await Refresh();
        };
        SizeChanged+=(_,e)=>{
            if ((e.PreviousSize.Width < 1100) != (e.NewSize.Width < 1100)) LayoutSide();
        };
        StateChanged+=(_,_)=>shell.Margin=WindowState==WindowState.Maximized?new(7):new(0);
        Render();
    }

    async Task Refresh()
    {
        if (preview) return;
        bool firstTools = !initialized || (Draft.Agents.Count==0 && !Text.Agents.Any(Tools.ContainsKey));
        await backend.Refresh();
        if (worker==null)
        {
            workerAlreadyPaired=backend.WorkerPaired;
            workerState=workerAlreadyPaired?"已配对（未运行）":"未连接";
        }
        RefreshRecent();
        initialized=true;
        if (firstTools && Draft.Agents.Count==0)
        {
            Draft.Agents.AddRange(DefaultAgents);
            Draft.Planner=Preferred;
        }
        Render();
    }

    void RefreshRecent()
    {
        if (preview) return;
        Sessions.Clear();
        if (Pref.Discover) Sessions.AddRange(Session.Recent(store.Runs));
    }

    void Keys(object sender, KeyEventArgs e)
    {
        if (Keyboard.Modifiers==ModifierKeys.Control)
        {
            switch(e.Key)
            {
                case Key.N: Compose(); break;
                case Key.O: ChooseProject(); break;
                case Key.F: hideSide=false; LayoutSide(); search?.Focus(); search?.SelectAll(); break;
                case Key.OemComma: Settings(); break;
                case Key.Enter when Page is "主页" or "新建运行": Launch(); break;
                case Key.B: ToggleSide(); break;
                default: return;
            }
            e.Handled=true;
        }
        else if (e.Key==Key.Escape && Page is "设置" or "新建运行" or "会话")
        { Go(backPage is "运行" && Current!=null ? "运行" : "主页"); e.Handled=true; }
        else if (e.Key==Key.F5) { _=Refresh(); e.Handled=true; }
    }

    bool Confirm(string detail) => MessageBox.Show(this,detail,"Qiao",MessageBoxButton.OKCancel,
        MessageBoxImage.Question,MessageBoxResult.Cancel)==MessageBoxResult.OK;
    void Alert(string message) => MessageBox.Show(this,message,"Qiao",MessageBoxButton.OK,MessageBoxImage.Information);
    void Go(string page)
    {
        if (Page is "主页" or "运行") backPage=Page;
        Page=page; Render();
    }
    void Settings(string category="常规") { Category=category; settingsQuery=""; Go("设置"); }
    internal void OpenRun(Run run) { Current=run; SelectedStep=null; RunTab="流程"; Go("运行"); }
    void ToggleSide() { hideSide=!hideSide; LayoutSide(); Header(); }
    void LayoutSide()
    {
        sideColumn.Width=new(hideSide?0:ActualWidth>0&&ActualWidth<1100?202:246);
        rail.Visibility=hideSide?Visibility.Collapsed:Visibility.Visible;
    }
    internal void Render()
    {
        Dark = Pref.Appearance=="深色" || Pref.Appearance=="跟随系统" &&
            (Registry.GetValue(@"HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                "AppsUseLightTheme", 1) as int?) == 0;
        Background=shell.Background=CanvasBg; Foreground=Ink;
        LayoutSide(); Side(); Header(); RenderBody();
    }
    internal void RenderBody()
    {
        var offset = (body.Child as ScrollViewer)?.VerticalOffset ?? 0;
        var previous = body.Tag as string;
        body.Tag=Page;
        body.Child=Page switch {
            "设置" => SettingsView(), "新建运行"=>Composer(), "运行" when Current!=null=>RunView(Current),
            "会话" when session!=null => SessionView(session), _=>Home()
        };
        if (previous==Page && body.Child is ScrollViewer scroll && offset>0) scroll.ScrollToVerticalOffset(offset);
    }
    void WindowDrag(UIElement bar)
    {
        bar.MouseLeftButtonDown+=(_,e)=>{
            if(e.ClickCount==2) ToggleMax();
            else if(e.LeftButton==MouseButtonState.Pressed) DragMove();
        };
    }
    void ToggleMax() => WindowState=WindowState==WindowState.Maximized?WindowState.Normal:WindowState.Maximized;

    void Header()
    {
        var left=H();
        if (hideSide) left.Children.Add(IconBtn("\uE700","显示侧栏",ToggleSide).Gap(l:8));
        if (Page=="运行" && Current!=null)
            left.Children.Add(IconBtn("\uE72B","返回主页",()=>Go("主页")).Gap(l:10));
        if (Page is "设置" or "新建运行" or "会话")
            left.Children.Add(Btn("返回",()=>Go(backPage),"\uE72B",plain:true).Gap(l:10));
        var actions=H();
        foreach (var (symbol,hint,action) in new (string,string,Action)[]{
            ("\uE921","最小化",()=>WindowState=WindowState.Minimized),("\uE922","最大化或还原",ToggleMax),("\uE8BB","关闭",Close) })
        {
            var btn=IconBtn(symbol,hint,action,12);
            btn.Width=44; btn.Height=38;
            actions.Children.Add(btn);
        }
        var header=Split(left,actions);
        var center = Page=="运行" ?
            (FrameworkElement)Segments(["流程","活动","交付报告","变更"],RunTab,t=>{RunTab=t;Header();RenderBody();})
            : T(Page=="主页"?"":Page,13,Sub,true);
        center.HorizontalAlignment=HorizontalAlignment.Center;
        var grid=new Grid { Background=Sidebar };
        grid.Children.Add(center); grid.Children.Add(header);
        // Let blank title-bar space drag the window, without covering the segmented control.
        Panel.SetZIndex(center,1);
        WindowDrag(grid);
        top.Child=grid; top.BorderBrush=Hair; top.BorderThickness=new(0,0,0,1);
    }

    void Side()
    {
        var logo=new Image { Source=Icon, Width=25,Height=25 };
        var brand=Split(H(logo,T("Qiao",16,Ink,true).Gap(l:9)),IconBtn("\uE89F","隐藏侧栏  Ctrl+B",ToggleSide));
        var cap=Box(brand,Sidebar,0).WithPad(16,0);
        cap.Height=50; cap.BorderBrush=Hair; cap.BorderThickness=new(0,0,0,1); WindowDrag(cap);
        Button Nav(string name,string icon,Action click) =>
            ButtonOf(H(Glyph(icon,16,Page==name?Ink:Sub),T(name,13.5,Ink,true).Gap(l:10)),click,
                Page==name?Selected:Clear,10,7,8,Page==name?Edge:null,true).Gap(b:3).Tip(name);
        var field=Field(query,"搜索项目  Ctrl+F",v=>{query=v; GroupList();},plain:true,size:12);
        search=field.Input;
        var box=Box(Split(Glyph("\uE721",12,Dim).Gap(r:7),field.Shell,true),Well,7).WithPad(9,4);
        var filters=IconBtn("\uE71C","筛选运行",()=>Menu(["全部","运行中","待保存","失败","已保存","已取消"],filter,v=>{filter=v;GroupList();}),14);
        var nav=V(Nav("主页","\uE80F",()=>Go("主页")),Nav("新建运行","\uE70F",()=>Compose()),
            Split(box,filters).Gap(t:6,b:9),Rule()).Gap(10,10,10);
        var status=preview?"界面预览":backend.Version!=""?"后端就绪":initialized?"后端不可用":"正在检测";
        var footer=Split(ButtonOf(H(Dot(preview||backend.Version!=""?Green:Amber,7),T(status,11.5,Sub).Gap(l:8)),
            ()=>Settings("助手"),null,8,stretch:true).Tip("查看运行环境"), IconBtn("\uE713","设置  Ctrl+,",()=>Settings(),17));
        groups = new();
        GroupList();
        rail.Child=Above(V(cap,nav),Bottom(Scroll(groups).Gap(10,6,10),footer.Gap(10,6,12,10)));
        rail.Background=Sidebar; rail.BorderBrush=Hair; rail.BorderThickness=new(0,0,1,0);
    }

    public void Menu(IEnumerable<string> names, string selected, Action<string> onSelect)
    {
        var menu = new ContextMenu { Background=Tile, Foreground=Ink, BorderBrush=Hair };
        foreach(var name in names)
        {
            var item=new MenuItem { Header=T(name,12.5), IsChecked=name==selected, Padding=new(7,5,12,5) };
            item.Click+=(_,_)=>onSelect(name);
            menu.Items.Add(item);
        }
        menu.IsOpen=true;
    }
}
