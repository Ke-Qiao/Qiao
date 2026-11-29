# Qiao macOS Frontend Design Preferences & Invariants

These user preferences and architectural rules apply across `apps/macos/**` and MUST be preserved in all future iterations:

1. **Horizontal Pipeline Topology (`Left → Right`)**
   - Multi-agent pipeline graphs (`FlowView`, `PipelineEditorView`, inline custom pipeline composer, and topology previews) MUST always flow **horizontally from left to right (`→`)**:
     `基线 (Pier)` → `阶段 1` → `阶段 2 (并行分支上下排布)` → `…` → `合入 (Gate)`.
   - Single-agent timelines, logs, activity feeds, and inspector details remain vertical (`Top → Bottom`).
   - Spatial keyboard navigation in horizontal pipeline views maps `←` / `→` to upstream / downstream stages and `↑` / `↓` to parallel branches within the same stage column.

2. **New Run Composer (`ComposerSheet`)**
   - Include **「自主编排」** (user describes the goal; Qiao designs the role assignment and DAG pipeline automatically).
   - **「自定义编排」** is embedded **inline inside New Run by default** (using the horizontal pipeline canvas + inline node property editor) rather than requiring the user to open a separate modal window/sheet.

3. **Settings Interface (`SettingsAndCommands`)**
   - Follow the restrained Magpie-style macOS settings layout: top horizontal pill category tabs + right-aligned `查找设置` search bar, grouped rounded row cards (`Palette.tile`) divided by `1px` hairlines, and segmented pill controls (`关闭 | 开启`, multi-segment pills, and status/model capsules).

4. **Local Agent Workspace & Session Discovery**
   - Automatically read existing local projects and conversations from installed coding agents (`Codex`, `Claude Code`, `Antigravity / AGY`) in read-only mode and surface them on the Qiao Homepage (`主页`) and Sidebar (`项目`) for one-click launch or continuation.
