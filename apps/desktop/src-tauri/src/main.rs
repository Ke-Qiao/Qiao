use qiao_core::{Inbox, Task};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

#[derive(Serialize)]
struct Node {
    #[serde(flatten)]
    task: Task,
    parents: Vec<i64>,
}

#[derive(Serialize)]
struct Snapshot {
    path: PathBuf,
    nodes: Vec<Node>,
}

type Selection = Mutex<Option<PathBuf>>;

fn load(path: &Path) -> Result<Snapshot, String> {
    let inbox = Inbox::open_read_only(path).map_err(|e| format!("{e:#}"))?;
    let tasks = inbox.list().map_err(|e| format!("{e:#}"))?;
    let mut nodes = Vec::with_capacity(tasks.len());
    for task in tasks {
        let parents = inbox
            .parents(task.id)
            .map_err(|e| format!("{e:#}"))?
            .into_iter()
            .map(|parent| parent.id)
            .collect();
        nodes.push(Node { task, parents });
    }
    Ok(Snapshot {
        path: path.into(),
        nodes,
    })
}

#[tauri::command]
async fn open_run(
    app: AppHandle,
    selection: State<'_, Selection>,
) -> Result<Option<Snapshot>, String> {
    let Some(file) = app
        .dialog()
        .file()
        .set_title("打开 Qiao 运行数据库")
        .blocking_pick_file()
    else {
        return Ok(None);
    };
    let path = file.into_path().map_err(|e| e.to_string())?;
    let snapshot = load(&path)?;
    *selection.lock().map_err(|e| e.to_string())? = Some(path);
    Ok(Some(snapshot))
}

#[tauri::command]
async fn refresh_run(selection: State<'_, Selection>) -> Result<Option<Snapshot>, String> {
    let path = selection.lock().map_err(|e| e.to_string())?.clone();
    path.as_deref().map(load).transpose()
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let path = if args.next().as_deref() == Some("--db".as_ref()) {
        args.next().map(PathBuf::from)
    } else {
        None
    };
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Selection::new(path))
        .invoke_handler(tauri::generate_handler![open_run, refresh_run])
        .run(tauri::generate_context!())
        .expect("start Qiao desktop");
}

#[cfg(test)]
mod tests {
    use super::*;
    use qiao_core::pipeline::{Node as Spec, Pipeline};
    #[test]
    fn view_reflects_real_dependency_and_completion_changes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("run.sqlite");
        let mut inbox = Inbox::open(&path).unwrap();
        let ids = inbox
            .submit_pipeline(
                &Pipeline {
                    nodes: vec![
                        Spec {
                            id: "plan".into(),
                            agent: "agy".into(),
                            instruction: "Plan".into(),
                            needs: vec![],
                            dispatch: None,
                        },
                        Spec {
                            id: "review".into(),
                            agent: "codex".into(),
                            instruction: "Review".into(),
                            needs: vec!["plan".into()],
                            dispatch: None,
                        },
                    ],
                },
                "Example",
                None,
            )
            .unwrap();
        let task = inbox.claim("agy").unwrap().unwrap();
        let pending = load(&path).unwrap();
        assert_eq!(pending.nodes[0].task.status, "claimed");
        assert!(pending.nodes[0].task.token.is_none());
        assert_eq!(pending.nodes[1].parents, vec![ids["plan"]]);
        inbox
            .finish(task.id, &task.token.unwrap(), "completed plan")
            .unwrap();
        assert_eq!(
            load(&path).unwrap().nodes[0].task.result.as_deref(),
            Some("completed plan")
        );
    }
}
