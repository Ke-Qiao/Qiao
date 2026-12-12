using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using Qiao;

internal static class Program
{
    static IEnumerable<T> Find<T>(DependencyObject parent)
    {
        for (int i=0;i<VisualTreeHelper.GetChildrenCount(parent);i++)
        {
            var child=VisualTreeHelper.GetChild(parent,i);
            if(child is T found) yield return found;
            foreach(var item in Find<T>(child)) yield return item;
        }
    }

    [STAThread]
    static void Main(string[] args)
    {
        _=new Application {ShutdownMode=ShutdownMode.OnExplicitShutdown};
        var output=Path.GetFullPath(args[0]);
        Directory.CreateDirectory(output);
        var store=new Store(Path.Combine(output,"empty-"+Guid.NewGuid().ToString("N")));
        store.Settings.Appearance="浅色";
        var window=new Desktop(store,true) { WindowStartupLocation=WindowStartupLocation.Manual,ShowInTaskbar=false,
            ShowActivated=false, Left=-24000,Top=-24000,Width=1320,Height=860 };
        window.LoadExamples();
        window.Show();
        void Layout()
        {
            window.UpdateLayout();
            window.Dispatcher.Invoke(()=>{},DispatcherPriority.ApplicationIdle);
            window.UpdateLayout();
        }
        void Click(string name)
        {
            Layout();
            var button=Find<Button>(window).First(b=>AutomationProperties.GetName(b)==name);
            button.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        }
        void Require(bool good,string name)
        {
            if(!good) throw new Exception("Check failed: "+name);
            Console.WriteLine("OK  "+name);
        }
        void Snapshot(string name)
        {
            Layout();
            var root=(FrameworkElement)window.Content;
            var bitmap=new RenderTargetBitmap((int)root.ActualWidth,(int)root.ActualHeight,96,96,PixelFormats.Pbgra32);
            bitmap.Render(root);
            var encoder=new PngBitmapEncoder();
            encoder.Frames.Add(BitmapFrame.Create(bitmap));
            using var file=File.Create(Path.Combine(output,name+".png"));
            encoder.Save(file);
            Console.WriteLine("Rendered  "+name);
        }
        Snapshot("home");
        Click("Codex");
        Require(!Find<TextBlock>(window).Any(x=>x.Text.StartsWith("整理编排器")), "agent filter");
        Click("全部");Click("自定义编排…");
        Require(window.Draft.Mode=="自定义编排"&&window.Page=="新建运行","inline composer");
        window.Draft.Goal="为服务添加 /ready 就绪探针";
        window.editing=window.Draft.Steps[1];window.RenderBody();
        Click("并行分支");
        var nodes=window.Draft.Steps;
        Require(nodes.Count==4 && Desktop.Neighbor(nodes,nodes[1],Key.Down)==nodes[3] &&
            Desktop.Neighbor(nodes,nodes[3],Key.Right)==nodes[2],"parallel node navigation");
        nodes[1].Title="前端";nodes[1].Agent="claude";nodes[3].Title="后端";
        window.RenderBody();Snapshot("composer");
        Click("预览流程");
        Require(window.Current?.Status=="预览" && window.Current.Steps.Count==4,"preview blocks execution");
        store.Runs[0].Goal="并行流程预览";
        window.OpenRun(store.Runs.First(r=>r.Status=="待保存"));
        Snapshot("flow");
        Click("后端 · Codex");Snapshot("inspector");
        Click("活动");Snapshot("activity");
        Click("交付报告");Snapshot("report");
        Click("变更");Snapshot("diff");
        Click("设置  Ctrl+,");
        Click("深色");
        Require(store.Settings.Appearance=="深色"&&Ui.Dark,"dark theme");
        Snapshot("settings-dark");
        Click("算力节点");Snapshot("worker-dark");
        Click("主页");Snapshot("home-dark");
        Click("在此项目新建运行");
        Require(window.Page=="新建运行" && window.Draft.Project.EndsWith("qiao-service"),"project shortcut");
        Click("主页");
        window.Width=960;window.Height=640;window.Render();Snapshot("small");
        Click("新建运行");Snapshot("new-dark");
        Click("主页"); Click("自定义编排…"); Layout();
        var editors=Find<TextBox>(window).ToList();
        var nodeName=editors.Single(t=>AutomationProperties.GetName(t)=="节点名称");
        nodeName.Text="复核";
        Require(window.editing?.Title=="复核","inline node rename");
        Click("添加阶段");
        Require(window.Draft.Steps.Count==4,"add stage");
        Click("删除节点");
        Require(window.Draft.Steps.Count==3,"delete stage");
        Click("隐藏侧栏  Ctrl+B");Layout();
        Require(!Find<Button>(window).Any(b=>b.IsVisible&&AutomationProperties.GetName(b)=="主页"),"collapse sidebar");
        Click("显示侧栏");
        Click("设置  Ctrl+,");Layout();
        var search=Find<TextBox>(window).Single(t=>AutomationProperties.GetName(t)=="查找设置");
        search.Text="外观";Layout();
        Require(Find<TextBlock>(window).Any(t=>t.Text=="外观") && !Find<TextBlock>(window).Any(t=>t.Text=="启动时打开"),"settings search");
        Require(!Directory.EnumerateFileSystemEntries(store.Root).Any(),"no writes in preview");
        window.Close();
        Directory.Delete(store.Root);
    }
}
