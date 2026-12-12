global using System.Windows;
global using System.Windows.Controls;
global using System.Windows.Input;
global using System.Windows.Media;
global using static Qiao.Ui;
using System.Windows.Automation;
using System.Windows.Markup;
using System.Windows.Shapes;

namespace Qiao;

// Theme.swift uses a neutral canvas, slightly raised tiles, fine strokes and a
// 4 / 8 / 12 / 16 / 24 / 32 spacing scale. Sizes here are device-independent pixels.
internal static class Ui
{
    public static bool Dark { get; set; }
    public static Brush ColorOf(string rgb)
    {
        var brush = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#" + rgb));
        brush.Freeze();
        return brush;
    }
    public static Brush Tone(string light, string dark) => ColorOf(Dark ? dark : light);
    public static Brush CanvasBg => Tone("F5F5F5", "1E1E1E");
    public static Brush Sidebar => Tone("EFEFEF", "252525");
    public static Brush Inspector => Tone("FAFAFA", "242424");
    public static Brush Tile => Tone("FFFFFF", "2D2D2D");
    public static Brush Ink => Tone("232325", "F2F2F3");
    public static Brush Sub => Tone("69696E", "B6B6BB");
    public static Brush Dim => Tone("929297", "96969C");
    public static Brush Hair => Tone("1D000000", "20FFFFFF");
    public static Brush Edge => Tone("11000000", "12FFFFFF");
    public static Brush Well => Tone("0B000000", "10FFFFFF");
    public static Brush Selected => Tone("14000000", "1DFFFFFF");
    public static Brush Accent => Tone("086DDE", "429BFF");
    public static Brush BlueBg => Tone("E6F0FE", "203C5C");
    public static Brush Green => Tone("18844A", "44D27D");
    public static Brush Amber => Tone("AE6200", "FFB247");
    public static Brush Red => Tone("CE3B32", "FF7168");
    public static Brush Clear => Brushes.Transparent;
    public static Brush StateColor(string status) => status switch {
        "失败" or "已中断" => Red, "进行中" or "运行中" => Accent, "待保存" => Amber,
        "已完成" or "已保存" => Green, _ => Dim };
    public static Brush AgentColor(string agent) => agent switch {
        "agy-cli" or "agy-app" => Tone("6355EB", "ACA0FF"), "codex" or "codex-app" => Tone("00899D", "38D6EA"),
        "claude" or "claude-app" => Tone("D56717", "FFAA64"), "check" => Green, _ => Sub };
    public static Brush Wash(Brush brush, byte alpha = 27)
    {
        var c = ((SolidColorBrush)brush).Color;
        return new SolidColorBrush(Color.FromArgb(alpha,c.R,c.G,c.B));
    }

    public static T Gap<T>(this T item, double l=0, double t=0, double r=0, double b=0) where T:FrameworkElement
    { item.Margin = new(l,t,r,b); return item; }
    public static T Left<T>(this T item) where T:FrameworkElement
    { item.HorizontalAlignment = HorizontalAlignment.Left; return item; }
    public static T Tip<T>(this T item, string hint) where T:FrameworkElement
    {
        item.ToolTip = hint; AutomationProperties.SetName(item, hint);
        ToolTipService.SetInitialShowDelay(item, 400);
        return item;
    }
    public static TextBlock T(string text, double size=13, Brush? brush=null, bool bold=false, bool wrap=false) =>
        new() { Text=text, FontSize=size, Foreground=brush ?? Ink, FontWeight=bold ? FontWeights.SemiBold : FontWeights.Normal,
                VerticalAlignment=VerticalAlignment.Center, TextTrimming=TextTrimming.CharacterEllipsis,
                TextWrapping=wrap ? TextWrapping.Wrap : TextWrapping.NoWrap };
    public static FrameworkElement Glyph(string glyph, double size=14, Brush? brush=null)
    {
        string? vector=glyph switch {
            "\uE8D3"=>"M5,7 A2.5,2.5 0 1 1 5.01,7 M19,7 A2.5,2.5 0 1 1 19.01,7 M12,22 A2.5,2.5 0 1 1 12.01,22 M5,7 C5,13 12,9 12,17 M19,7 C19,13 12,9 12,17",
            "\uE945"=>"M3,19 L15,7 18,10 6,22 Z M12,10 L15,13 M6,3 V9 M3,6 H9 M19,1 V5 M17,3 H21 M19,15 V21 M16,18 H22",
            "\uE756"=>"M4,4 H20 Q22,4 22,6 V18 Q22,20 20,20 H4 Q2,20 2,18 V6 Q2,4 4,4 Z M6,9 L9,12 6,15 M12,15 H17",
            "\uE943"=>"M6,7 L1,12 6,17 M18,7 L23,12 18,17 M15,3 L9,21",
            "\uE734"=>"M12,1 C13.7,9 15,10.4 23,12 C15,13.6 13.7,15 12,23 C10.3,15 9,13.6 1,12 C9,10.4 10.3,9 12,1 Z",
            "branch"=>"M6,7 A2.5,2.5 0 1 1 6.01,7 M6,22 A2.5,2.5 0 1 1 6.01,22 M18,7 A2.5,2.5 0 1 1 18.01,7 M6,7 V17 M6,17 C6,10 18,15 18,7",
            _=>null
        };
        if (vector!=null)
        {
            var path=new System.Windows.Shapes.Path {Data=Geometry.Parse(vector),Stroke=brush??Sub,
                StrokeThickness=1.9,StrokeLineJoin=PenLineJoin.Round,StrokeStartLineCap=PenLineCap.Round,
                StrokeEndLineCap=PenLineCap.Round, Fill=glyph=="\uE734"?brush??Sub:null};
            var canvas=new Canvas {Width=24,Height=24};
            canvas.Children.Add(path);
            return new Viewbox {Child=canvas,Width=size,Height=size,VerticalAlignment=VerticalAlignment.Center};
        }
        var t=T(glyph,size,brush ?? Sub);
        t.FontFamily = new("Segoe Fluent Icons, Segoe MDL2 Assets");
        t.TextAlignment=TextAlignment.Center; t.MinWidth=size;
        return t;
    }
    public static Ellipse Dot(Brush color, double r=7) =>
        new() { Width=r, Height=r, Fill=color, VerticalAlignment=VerticalAlignment.Center };
    static StackPanel Stack(Orientation axis, params UIElement[] children)
    {
        var panel = new StackPanel { Orientation=axis };
        foreach (var elem in children) panel.Children.Add(elem);
        return panel;
    }
    public static StackPanel V(params UIElement[] children) => Stack(Orientation.Vertical, children);
    public static StackPanel H(params UIElement[] children) => Stack(Orientation.Horizontal, children);
    public static Grid Split(UIElement first, UIElement second, bool firstFits=false, bool vertical=false)
    {
        var grid=new Grid();
        var flex = new GridLength(1,GridUnitType.Star);
        var a=firstFits?GridLength.Auto:flex;
        var b=firstFits?flex:GridLength.Auto;
        if (vertical)
        {
            grid.RowDefinitions.Add(new() {Height=a}); grid.RowDefinitions.Add(new() {Height=b}); Grid.SetRow(second,1);
        }
        else
        {
            grid.ColumnDefinitions.Add(new() {Width=a}); grid.ColumnDefinitions.Add(new() {Width=b}); Grid.SetColumn(second,1);
        }
        grid.Children.Add(first); grid.Children.Add(second);
        return grid;
    }
    public static Grid Above(UIElement first, UIElement second) => Split(first,second,true,true);
    public static Grid Bottom(UIElement first, UIElement second) => Split(first,second,false,true);
    public static Border Box(UIElement? child, Brush? fill=null, double radius=12, double pad=0, Brush? edge=null) =>
        new() { Child=child, Background=fill ?? Tile, CornerRadius=new(radius), Padding=new(pad),
            BorderThickness=new(edge==null?0:1), BorderBrush=edge };
    public static Border Rule() => new() { Background=Edge, Height=1 };
    public static Border Pill(string text, Brush? brush=null, Brush? fill=null) =>
        Box(T(text,11.5,brush ?? Sub), fill ?? (brush==null?Well:Wash(brush)), 16)
        .WithPad(8,3);
    public static Border WithPad(this Border box, double h, double v)
    { box.Padding=new(h,v,h,v); return box; }
    public static ScrollViewer Scroll(UIElement child, bool horizontal=false) =>
        new() { Content=child, HorizontalScrollBarVisibility=horizontal?ScrollBarVisibility.Auto:ScrollBarVisibility.Disabled,
            VerticalScrollBarVisibility=ScrollBarVisibility.Auto,
            PanningMode=horizontal?PanningMode.HorizontalOnly:PanningMode.VerticalOnly, Focusable=false };

    static readonly ControlTemplate ButtonTemplate = (ControlTemplate)XamlReader.Parse("""
        <ControlTemplate xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
                xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml" TargetType="Button">
            <Grid>
                <Border x:Name="surface" CornerRadius="{TemplateBinding Tag}" Background="{TemplateBinding Background}"
                    BorderBrush="{TemplateBinding BorderBrush}" BorderThickness="{TemplateBinding BorderThickness}"
                    Padding="{TemplateBinding Padding}">
                    <ContentPresenter HorizontalAlignment="{TemplateBinding HorizontalContentAlignment}"
                        VerticalAlignment="Center" RecognizesAccessKey="False"/>
                </Border>
                <Border x:Name="overlay" CornerRadius="{TemplateBinding Tag}" IsHitTestVisible="False"/>
            </Grid>
            <ControlTemplate.Triggers>
                <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="overlay" Property="Background" Value="#16878790"/></Trigger>
                <Trigger Property="IsPressed" Value="True"><Setter TargetName="overlay" Property="Background" Value="#32878790"/></Trigger>
                <Trigger Property="IsKeyboardFocused" Value="True">
                    <Setter TargetName="overlay" Property="BorderBrush" Value="#629DF3"/>
                    <Setter TargetName="overlay" Property="BorderThickness" Value="1.5"/>
                </Trigger>
                <Trigger Property="IsEnabled" Value="False"><Setter TargetName="surface" Property="Opacity" Value="0.42"/></Trigger>
            </ControlTemplate.Triggers>
        </ControlTemplate>
        """);
    public static Button ButtonOf(UIElement content, Action click, Brush? fill=null, double h=9, double v=6,
                                  double radius=7, Brush? edge=null, bool stretch=false)
    {
        var button = new Button {Content=content, Template=ButtonTemplate, Tag=new CornerRadius(radius), Cursor=Cursors.Hand,
            Background=fill ?? Clear, BorderBrush=edge, BorderThickness=new(edge==null?0:1),
            Padding=new(h,v,h,v), HorizontalContentAlignment=stretch?HorizontalAlignment.Stretch:HorizontalAlignment.Center,
            FocusVisualStyle=null};
        button.Click+=(_,_)=>click();
        return button;
    }
    public static Button Btn(string label, Action click, string icon="", bool primary=false, bool plain=false)
    {
        var fg = primary ? Brushes.White : Ink;
        var row = H();
        if (icon != "") row.Children.Add(Glyph(icon,13,fg).Gap(r:6));
        row.Children.Add(T(label,12.5,fg,primary));
        return ButtonOf(row,click, primary?ColorOf("0774E7"):plain?Clear:Tile, primary?14:10,primary?7:5,8,
            plain||primary?null:Hair).Tip(label);
    }
    public static Button IconBtn(string glyph, string hint, Action onClick, double size=15) =>
        ButtonOf(Glyph(glyph,size),onClick,null,7,7).Tip(hint);

    public static Border Segments(IEnumerable<string> choices, string current, Action<string> select)
    {
        var strip = H();
        foreach (var name in choices)
        {
            var active=name==current;
            var b=ButtonOf(T(name,12,active?Ink:Sub,active),()=>select(name),active?Tile:Clear,12,4,18);
            AutomationProperties.SetName(b,name);
            strip.Children.Add(b);
        }
        var bar = Box(strip,Well,19,3);
        bar.VerticalAlignment=VerticalAlignment.Center;
        return bar.Left();
    }

    static readonly ControlTemplate FieldTemplate = (ControlTemplate)XamlReader.Parse("""
        <ControlTemplate xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" TargetType="TextBox">
          <Border Background="Transparent" Padding="{TemplateBinding Padding}">
              <ScrollViewer Name="PART_ContentHost" Focusable="False"/>
          </Border>
        </ControlTemplate>
        """);
    public static (Border Shell, TextBox Input) Field(string value, string hint, Action<string> edit, int lines=1,
                                                      bool plain=false, double size=13)
    {
        var input=new TextBox {Text=value, BorderThickness=new(0), Background=Clear, Foreground=Ink,
            CaretBrush=Ink, Padding=new(0), FontSize=size, Template=FieldTemplate,
            AcceptsReturn=lines>1, TextWrapping=lines>1?TextWrapping.Wrap:TextWrapping.NoWrap,
            VerticalScrollBarVisibility=lines>1?ScrollBarVisibility.Auto:ScrollBarVisibility.Hidden,
            MinHeight=lines*(size+6), MaxHeight=Math.Max(1,lines)* (size+9), VerticalContentAlignment=VerticalAlignment.Center};
        var hintText=T(hint,size,Dim,false,lines>1);
        hintText.IsHitTestVisible=false;
        if (lines>1) hintText.VerticalAlignment=VerticalAlignment.Top;
        hintText.Visibility=value==""?Visibility.Visible:Visibility.Hidden;
        var content=new Grid();
        content.Children.Add(hintText); content.Children.Add(input);
        var wrap=Box(content,plain?Clear:Well,8,0,plain?null:Edge).WithPad(plain?0:10,plain?0:6);
        if (!plain)
        {
            input.GotKeyboardFocus+=(_,_)=>wrap.BorderBrush=Accent;
            input.LostKeyboardFocus+=(_,_)=>wrap.BorderBrush=Edge;
        }
        input.TextChanged+=(_,_)=>{hintText.Visibility=input.Text==""?Visibility.Visible:Visibility.Hidden; edit(input.Text);};
        AutomationProperties.SetName(input,hint);
        return (wrap,input);
    }

    public static TextBox Reader(string text, bool mono=false)
    {
        return new TextBox { Text=text, IsReadOnly=true, TextWrapping=mono?TextWrapping.NoWrap:TextWrapping.Wrap,
            BorderThickness=new(0), Background=Clear, Foreground=Ink, Template=FieldTemplate,
            FontSize=mono?12.5:13.5, FontFamily=new(mono?"Cascadia Mono, Consolas, Microsoft YaHei UI":"Segoe UI, Microsoft YaHei UI"),
            HorizontalScrollBarVisibility=mono?ScrollBarVisibility.Auto:ScrollBarVisibility.Disabled,
            VerticalScrollBarVisibility=ScrollBarVisibility.Auto, Padding=new(6), IsUndoEnabled=false };
    }

    public static Border Badge(string agent, int size=25)
    {
        var color = AgentColor(agent);
        var symbol=Text.IsDesktop(agent) ? "\uE7F4" : agent switch { "codex"=>"\uE756", "claude"=>"\uE943", "check"=>"\uE73E", _=>"\uE734" };
        var badge=Box(Glyph(symbol,size*.55,color),Wash(color,34),7);
        badge.Width=badge.Height=size;
        badge.VerticalAlignment=VerticalAlignment.Center;
        return badge;
    }
    public static Brush Dots()
    {
        var brush = new DrawingBrush(new GeometryDrawing(Hair, null, new EllipseGeometry(new Point(1,1),.8,.8))) {
            TileMode=TileMode.Tile, ViewportUnits=BrushMappingMode.Absolute, Viewport=new Rect(0,0,22,22),
            ViewboxUnits=BrushMappingMode.Absolute, Viewbox=new Rect(0,0,22,22), Stretch=Stretch.None
        };
        return brush;
    }
}
