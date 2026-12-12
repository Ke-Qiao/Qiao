namespace Qiao;

// Deterministic preview and screenshot fixtures, never persisted or passed to the backend.
internal sealed partial class Desktop
{
    internal void LoadExamples()
    {
        if(!preview) throw new InvalidOperationException();
        foreach(var id in Text.Agents.Append("git")) PreviewTools[id]="示例环境";
        var now=DateTime.Now;
        const string service=@"D:\Projects\qiao-service", client=@"D:\Projects\FYP", app=@"D:\Projects\project-alias";
        Draft=new() { Planner="agy-cli", Project=service, Agents=["codex","claude","agy-cli"] };
        Sessions.AddRange([
            new("agy-cli",service,"重构管线拓扑为左右横向画布并接入自主编排","main","AGY CLI",now.AddMinutes(-10)),
            new("codex",service,"修复 dispatch 图中节点重试的状态同步","main","Codex",now.AddMinutes(-21)),
            new("codex",client,"建立项目健康检查与回归测试","dev","Codex",now.AddMinutes(-38)),
            new("claude",client,"整理编排器的运行状态与界面交互","dev","Claude Code",now.AddMinutes(-55)),
            new("codex",app,"研究多任务并发执行与合并策略","main","Codex",now.AddHours(-2))
        ]);
        var sample=new Run {Project=service, Goal="为服务添加 /ready 就绪探针",Status="待保存",Planner="agy-cli",
            Agents=["codex","claude"], Changes=[new("src/server.rs","sample","sample")],
            Diff="diff --git a/src/server.rs b/src/server.rs\n--- a/src/server.rs\n+++ b/src/server.rs\n@@ -12,3 +12,4 @@\n fn routes() -> Router {\n-    Router::new()\n+    Router::new()\n+        .route(\"/ready\", get(ready))\n }\n" };
        sample.Steps.AddRange([
            new(){Title="规划",Role="规划",Stage=1,Agent="agy-cli",Answer="前后端共用 GET /ready 接口，服务就绪时返回 200。"},
            new(){Title="前端",Stage=2,Agent="claude",Answer="在状态页显示就绪标记及异常提示。"},
            new(){Title="后端",Stage=2,Agent="codex",Answer="新增就绪探针，服务未就绪时返回 503。"},
            new(){Title="集成检查",Role="检查",Stage=3,Agent="check",Answer="示例检查通过，已合并两个分支。"},
            new(){Title="汇报",Role="汇报",Stage=4,Agent="agy-cli",Answer="请在状态页查看就绪标记，确认服务就绪后能正常显示绿色状态。"}
        ]);
        foreach(var s in sample.Steps)
        {
            s.Status="已完成";
            sample.Events.Add(new(now.AddMinutes(s.Stage*3-18),s.Title+" · "+s.Answer));
        }
        sample.Events.Add(new(now.AddMinutes(-1),"示例变更待确认 · 预览不会写入项目。"));
        store.Runs.Add(sample);
        store.Runs.Add(new() {Project=client,Goal="整理审查结果与交付摘要",Status="预览",Pinned=true,Planner="codex",
            Events=[new(now,"界面预览 · 可复用配置查看新建运行页。")] });
        Render();
    }
}
