//! Explicit, reversible approval for the two AGY handoff tools. Registration
//! never calls this writer, and a normal source project is never a write target.
use super::{
    Bridge, Change, Host, MCP, SIDE, Setup, apply, default_dir, parse_settings, project_uuid, read,
    service_matches, setup,
};
use anyhow::{Context, Result, ensure};
use clap::Args;
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

const HANDOFF: [&str; 2] = [
    "mcp(qiao_desktop/claim_job)",
    "mcp(qiao_desktop/finish_job)",
];

#[cfg(test)]
mod tests;

#[derive(Args, Default)]
pub struct Access {
    /// ID of the original project selected in Qiao, never a service ID.
    #[arg(long)]
    pub project_id: String,
    /// Persist only the two named MCP grants on Qiao's dedicated project.
    #[arg(long, conflicts_with = "revoke")]
    pub grant: bool,
    /// Remove those exact grants. Other permission rules are retained.
    #[arg(long)]
    pub revoke: bool,
    /// Override the host configuration directory for an isolated profile.
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
}

fn is_handoff(entry: &Value) -> bool {
    entry.as_str().is_some_and(|s| HANDOFF.contains(&s))
}

// The source project usually omits the empty inner object. A Qiao-specific
// permission must not cause "setup --write" to detach an existing service.
pub(super) fn grants_match(bound: &Value, source: &Value) -> bool {
    fn normalize(grants: &Value) -> Value {
        let mut copy = grants.clone();
        let v2 = copy["v2Migrated"] == true;
        if let Some(top) = copy.as_object_mut()
            && let Some(inner) = top
                .get_mut("permissionGrants")
                .and_then(Value::as_object_mut)
        {
            if v2 && let Some(allow) = inner.get_mut("allow").and_then(Value::as_array_mut) {
                allow.retain(|rule| !is_handoff(rule));
                if allow.is_empty() {
                    inner.remove("allow");
                }
            }
            if inner.is_empty() {
                top.remove("permissionGrants");
            }
        }
        copy
    }
    normalize(bound) == normalize(source)
}

pub(crate) fn access(bridge: &Bridge, opts: &Access) -> Result<Value> {
    ensure!(
        bridge.host == Host::Agy,
        "接单权限仅适用于 Antigravity App。"
    );
    ensure!(!opts.grant || !opts.revoke, "请选择允许或撤销。");
    let source_id = opts.project_id.trim();
    ensure!(
        project_uuid(source_id),
        "请先选择配置接单服务时使用的 Antigravity 项目。"
    );
    let dir = match &opts.config_dir {
        Some(path) => path.clone(),
        None => default_dir(Host::Agy)?,
    };
    ensure!(
        dir.is_absolute(),
        "expected an absolute configuration directory"
    );
    let projects = dir.join("projects");
    let sidecars = dir.join("sidecars");
    let service = sidecars.join(SIDE);
    let not_ready =
        "请先配置 Qiao 接单服务，再完全退出并重新打开 Antigravity App，等它创建专用接单项目。";
    for parent in [&dir, &projects, &sidecars, &service] {
        ensure!(
            fs::symlink_metadata(parent).is_ok_and(|m| m.is_dir()),
            "{not_ready}"
        );
    }
    let mut inputs: Vec<(PathBuf, Option<Vec<u8>>)> = vec![];
    let mut load = |path: PathBuf| -> Result<Value> {
        let bytes = read(&path)?.context(not_ready)?;
        let value = parse_settings(&path, &bytes)?;
        inputs.push((path, Some(bytes)));
        Ok(value)
    };

    let expected = setup(
        bridge,
        &Setup {
            project_id: Some(source_id.to_owned()),
            config_dir: Some(dir.clone()),
            ..Default::default()
        },
    )?;
    let global = load(dir.join("config.json"))?;
    let activation = &global["sidecars"][SIDE];
    let bound_id = activation["projectId"].as_str().context(not_ready)?;
    ensure!(
        activation["schemaVersion"] == 1
            && activation["enabled"] == true
            && project_uuid(bound_id)
            && !bound_id.eq_ignore_ascii_case(source_id),
        "{not_ready}"
    );
    ensure!(
        global["sidecars"]
            .as_object()
            .is_some_and(|entries| entries.iter().all(|(name, entry)| name == SIDE
                || !entry["projectId"]
                    .as_str()
                    .is_some_and(|id| id.eq_ignore_ascii_case(bound_id)))),
        "该接单项目由多个服务共用，无法单独为 Qiao 设置权限。"
    );
    let manifest = load(service.join("sidecar.json"))?;
    let mcp = load(dir.join("mcp_config.json"))?;
    ensure!(
        manifest == expected["sidecar"] && mcp["mcpServers"][MCP] == expected["server"],
        "Qiao 接单程序或 MCP 配置与当前安装不一致。请先核对安装目录。"
    );
    let source = load(projects.join(format!("{source_id}.json")))?;
    let path = projects.join(format!("{bound_id}.json"));
    let mut bound = load(path.clone())?;
    ensure!(
        source["id"] == source_id
            && bound["id"] == bound_id
            && bound["name"] == SIDE
            && bound["sidecar"] == json!({"sidecarId":SIDE})
            && service_matches(&bound, &source),
        "请核对原项目与 Qiao 专用接单项目的绑定、工作目录和现有权限。"
    );
    let schema_error = "不支持当前 Antigravity 项目的权限格式，未写入。";
    ensure!(
        bound["permissionGrants"]["v2Migrated"] == true,
        "{schema_error}"
    );
    let rules = bound["permissionGrants"]["permissionGrants"]
        .as_object_mut()
        .context(schema_error)?;
    let mut blocked = false;
    for name in ["ask", "deny", "allow"] {
        if let Some(items) = rules.get(name) {
            let items = items.as_array().context(schema_error)?;
            ensure!(items.iter().all(Value::is_string), "{schema_error}");
            if name != "allow"
                && items
                    .iter()
                    .any(|v| is_handoff(v) || v == "mcp(*)" || v == "mcp(qiao_desktop/*)")
            {
                blocked = true;
            }
        }
    }
    let before = rules
        .get("allow")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut allow = before.clone();
    if opts.grant {
        ensure!(
            !blocked,
            "项目的询问或拒绝规则覆盖了接单工具，已保留原有权限。"
        );
        for rule in HANDOFF {
            if !allow.iter().any(|v| v == rule) {
                allow.push(json!(rule));
            }
        }
    } else if opts.revoke {
        allow.retain(|v| !is_handoff(v));
    }

    let changed = allow != before;
    let configured = HANDOFF.iter().all(|rule| allow.iter().any(|v| v == rule));
    let partial = !configured && allow.iter().any(is_handoff);
    if changed {
        if allow.is_empty() {
            rules.remove("allow");
        } else {
            rules.insert("allow".to_owned(), Value::Array(allow));
        }
        let (_, prior) = inputs.pop().context(schema_error)?;
        for (input, original) in inputs {
            ensure!(
                read(&input)? == original,
                "Antigravity 配置刚刚改变，请重新检查。"
            );
        }
        let after = format!("{}\n", serde_json::to_string_pretty(&bound)?).into_bytes();
        apply(&[Change {
            path,
            before: prior,
            after: Some(after),
        }])?;
    }
    // No file paths, project settings, or unrelated permissions in responses.
    Ok(json!({"host":"agy", "preview":!opts.grant && !opts.revoke,
        "configured":configured,"partial":partial,"blocked":blocked,
        "changed":changed,"rules":HANDOFF}))
}
