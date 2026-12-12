use super::{Access, HANDOFF, access};
use crate::app::{
    Bridge, Host,
    config::{Setup, setup},
};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
const USER: &str = "86c5b303-ba89-4873-a9f3-54b7408d18bf";
const BOUND: &str = "a42dc19a-2d23-463d-9779-2cdd7c65aba0";

struct Profile {
    root: tempfile::TempDir,
    bridge: Bridge,
    opts: Access,
    setup: Setup,
}

impl Profile {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let bridge = Bridge::at(Host::Agy, Some(&dir.join("state")))?;
        let setup_options = Setup {
            config_dir: Some(dir.to_owned()),
            write: true,
            project_id: Some(USER.into()),
            ..Default::default()
        };
        let opts = Access {
            project_id: USER.into(),
            config_dir: Some(dir.to_owned()),
            ..Default::default()
        };
        setup(&bridge, &setup_options)?;
        fs::create_dir(dir.join("projects"))?;
        let p = Self {
            root,
            bridge,
            opts,
            setup: setup_options,
        };
        p.save("config.json",&json!({"keep":"private","sidecars":{"qiao-desktop":{"enabled":true,"projectId":BOUND,"schemaVersion":1}}}))?;
        let mut user = json!({"id":USER,"name":"Demo","projectResources":{"resources":[{"folderUri":"file:///private"}]},"settings":{},"isWorkspaceOnly":false,"permissionGrants":{"v2Migrated":true}});
        p.save(p.user(), &user)?;
        user["id"] = json!(BOUND);
        user["name"] = json!("qiao-desktop");
        user["sidecar"] = json!({"sidecarId":"qiao-desktop"});
        user["permissionGrants"]["permissionGrants"] = json!({});
        p.save(p.bound(), &user)?;
        Ok(p)
    }
    fn run(&self) -> Result<Value> {
        access(&self.bridge, &self.opts)
    }
    fn user(&self) -> PathBuf {
        PathBuf::from(format!("projects/{USER}.json"))
    }
    fn bound(&self) -> PathBuf {
        PathBuf::from(format!("projects/{BOUND}.json"))
    }
    fn load(&self, name: impl AsRef<Path>) -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(
            self.root.path().join(name),
        )?)?)
    }
    fn save(&self, name: impl AsRef<Path>, value: &Value) -> Result<()> {
        Ok(fs::write(
            self.root.path().join(name),
            serde_json::to_vec(value)?,
        )?)
    }
    fn snapshot(&self) -> Result<Vec<Vec<u8>>> {
        [
            self.user(),
            "config.json".into(),
            "mcp_config.json".into(),
            "sidecars/qiao-desktop/sidecar.json".into(),
            self.bound(),
        ]
        .iter()
        .map(|name| Ok(fs::read(self.root.path().join(name))?))
        .collect()
    }
}

#[test]
fn explicit_project_permissions_are_scoped_reversible_and_keep_the_binding() -> Result<()> {
    let mut p = Profile::new()?;
    let before = p.snapshot()?;
    let initial = p.run()?;
    assert_eq!(initial["configured"], false);
    assert_eq!(initial["preview"], true);
    assert!(!initial.to_string().contains("private"));
    assert_eq!(p.snapshot()?, before);
    p.opts.grant = true;
    let result = p.run()?;
    assert_eq!(result["changed"], true);
    assert_eq!(result["rules"], json!(HANDOFF));
    assert!(!result.to_string().contains("private"));
    let granted = p.snapshot()?;
    assert_eq!(granted[..4], before[..4]);
    let expected = p.load(p.bound())?;
    assert_eq!(
        expected["permissionGrants"]["permissionGrants"],
        json!({"allow":HANDOFF})
    );
    assert_eq!(p.run()?["changed"], false);
    assert_eq!(setup(&p.bridge, &p.setup)?["changed"], json!([]));
    assert_eq!(p.snapshot()?, granted);
    p.opts.grant = false;
    assert_eq!(p.run()?["configured"], true);
    p.opts.revoke = true;
    assert_eq!(p.run()?["changed"], true);
    assert_eq!(p.run()?["changed"], false);
    assert_eq!(
        p.load(p.bound())?,
        serde_json::from_slice::<Value>(&before[4])?
    );
    assert_eq!(p.snapshot()?[..4], before[..4]);
    Ok(())
}

#[test]
fn shared_projects_unrecognized_ownership_and_unsupported_schemas_never_get_grants() -> Result<()> {
    let mut p = Profile::new()?;
    p.opts.grant = true;
    let good = p.load("config.json")?;
    for bad in [
        json!({"sidecars":{"qiao-desktop":{"enabled":true,"projectId":USER,"schemaVersion":1}}}),
        json!({"sidecars":{"qiao-desktop":{"enabled":true,"projectId":BOUND,"schemaVersion":1},"other":{"projectId":BOUND.to_uppercase()}}}),
        json!({"sidecars":{"qiao-desktop":{"enabled":true,"projectId":BOUND,"schemaVersion":2}}}),
        json!({"sidecars":{"qiao-desktop":{"enabled":false,"projectId":BOUND,"schemaVersion":1}}}),
        json!({"sidecars":{"qiao-desktop":{"enabled":true,"projectId":"../else","schemaVersion":1}}}),
    ] {
        p.save("config.json", &bad)?;
        let before = p.snapshot()?;
        assert!(p.run().is_err());
        assert_eq!(p.snapshot()?, before);
    }
    p.save("config.json", &good)?;
    let saved = p.load(p.bound())?;
    for (key, val) in [
        ("id", json!(USER)),
        ("name", json!("other")),
        ("sidecar", json!({"sidecarId":"else"})),
        ("permissionGrants", json!({"v2Migrated":false})),
        ("settings", json!({"changed":true})),
        (
            "projectResources",
            json!({"resources":[{"folderUri":"file:///another"}]}),
        ),
    ] {
        let mut edited = saved.clone();
        edited[key] = val;
        p.save(p.bound(), &edited)?;
        let before = p.snapshot()?;
        assert!(p.run().is_err());
        assert_eq!(p.snapshot()?, before);
    }
    p.save(p.bound(), &saved)?;
    for name in ["sidecars/qiao-desktop/sidecar.json", "mcp_config.json"] {
        let original = p.load(name)?;
        let mut edited = original.clone();
        if name == "mcp_config.json" {
            edited["mcpServers"]["qiao_desktop"]["command"] = json!("other");
        } else {
            edited["command"] = json!("other");
        }
        p.save(name, &edited)?;
        let before = p.snapshot()?;
        assert!(p.run().is_err());
        assert_eq!(p.snapshot()?, before);
        p.save(name, &original)?;
    }
    p.opts.revoke = true;
    assert!(p.run().is_err());
    p.opts.revoke = false;
    p.opts.project_id = BOUND.to_string();
    assert!(p.run().is_err());
    p.opts.project_id = USER.to_string();
    assert!(access(&Bridge::at(Host::Claude, Some(p.root.path()))?, &p.opts).is_err());
    Ok(())
}

#[test]
fn permission_changes_respect_ask_deny_and_retain_unrelated_rules() -> Result<()> {
    let mut p = Profile::new()?;
    for policy in [
        json!({"ask":["mcp(*)"]}),
        json!({"deny":["mcp(qiao_desktop/*)"]}),
        json!({"deny":[HANDOFF[0]]}),
        json!({"ask":[HANDOFF[1]]}),
    ] {
        for file in [p.user(), p.bound()] {
            let mut item = p.load(&file)?;
            item["permissionGrants"]["permissionGrants"] = policy.clone();
            p.save(file, &item)?;
        }
        let before = p.snapshot()?;
        p.opts.grant = false;
        assert_eq!(p.run()?["blocked"], true);
        p.opts.grant = true;
        assert!(p.run().is_err());
        assert_eq!(p.snapshot()?, before);
    }
    let policy = json!({"allow":["mcp(another/tool)"],"ask":["mcp(else/*)"],"deny":["command(*)"]});
    for file in [p.user(), p.bound()] {
        let mut record = p.load(&file)?;
        record["permissionGrants"]["permissionGrants"] = policy.clone();
        if file == p.bound() {
            record["permissionGrants"]["permissionGrants"]["allow"]
                .as_array_mut()
                .unwrap()
                .push(json!(HANDOFF[0]));
        }
        p.save(file, &record)?;
    }
    p.opts.grant = false;
    assert_eq!(p.run()?["partial"], true);
    p.opts.grant = true;
    assert_eq!(p.run()?["configured"], true);
    assert_eq!(
        p.load(p.bound())?["permissionGrants"]["permissionGrants"]["allow"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    p.opts.grant = false;
    p.opts.revoke = true;
    assert_eq!(p.run()?["changed"], true);
    assert_eq!(
        p.load(p.bound())?["permissionGrants"]["permissionGrants"],
        policy
    );
    Ok(())
}
