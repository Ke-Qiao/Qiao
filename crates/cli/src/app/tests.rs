use super::{
    config::{Setup, setup},
    queue::Reply,
    *,
};
use crate::network::read_json;
use std::sync::Barrier;

fn fixture(host: Host) -> Result<(tempfile::TempDir, Bridge)> {
    let temp = tempfile::tempdir()?;
    let b = Bridge::at(host, Some(temp.path()))?;
    b.open()?;
    Ok((temp, b))
}

fn sample(dir: &Path, browser: bool) -> Assignment {
    Assignment {
        cwd: dir.to_owned(),
        instruction: "private test text".into(),
        edit: false,
        require_browser: browser,
        require_computer_use: false,
    }
}

fn reply(text: &str) -> Reply {
    Reply {
        result: text.into(),
        failed: false,
        browser_evidence: None,
        computer_evidence: None,
    }
}

#[test]
fn only_one_of_several_waiters_gets_the_ticket() -> Result<()> {
    let (temp, b) = fixture(Host::Agy)?;
    let live = b.offer(
        "step",
        &sample(temp.path(), false),
        Duration::from_secs(10),
        Duration::from_secs(30),
    )?;
    assert!(b.claim(&live.id).is_err());
    assert!(b.mark_wake(&live.id, false)?.is_some());
    assert!(b.mark_wake(&live.id, false)?.is_none());
    assert!(b.pending()?.is_empty());
    let barrier = Barrier::new(8);
    let winners = std::thread::scope(|scope| {
        let racers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    b.claim(&live.id)
                })
            })
            .collect();
        racers
            .into_iter()
            .filter_map(|h| h.join().unwrap().ok())
            .collect::<Vec<_>>()
    });
    assert_eq!(winners.len(), 1);
    let token = winners[0]["token"].as_str().unwrap();
    assert!(
        b.receipt(&live.id, &"z".repeat(64), Some(reply("no")))
            .is_err()
    );
    assert!(b.receipt(&live.id, token, Some(reply(token))).is_err());
    b.wake_failed(&live.id, "late transport error")?;
    b.receipt(&live.id, token, Some(reply("yes")))?;
    assert_eq!(live.accept()?.render(), "yes");
    let id = live.id.clone();
    drop(live);
    b.receipt(&id, token, Some(reply("yes")))?;
    assert!(b.receipt(&id, token, Some(reply("no"))).is_err());
    let receipt = fs::read_to_string(b.root.join(format!("{id}.receipt")))?;
    assert!(!receipt.contains(token) && !receipt.contains("yes"));
    for suffix in ["job", "request", "reply", "owner"] {
        assert!(!b.root.join(format!("{id}.{suffix}")).exists());
    }
    Ok(())
}

#[test]
fn evidence_required_per_job_and_cancellation_is_final() -> Result<()> {
    let (temp, b) = fixture(Host::Claude)?;
    let other = Bridge::at(Host::Codex, Some(temp.path()))?;
    other.open()?;
    let duration = Duration::from_secs(40);
    let live = b.offer("step", &sample(temp.path(), true), duration, duration)?;
    assert_eq!(b.pending()?, vec![live.id.clone()]);
    assert!(other.pending()?.is_empty());
    assert!(other.claim(&live.id).is_err());
    assert!(b.claim("../some-file").is_err());
    let data = b.claim(&live.id)?;
    let token = data["token"].as_str().unwrap();
    assert!(
        b.receipt(&live.id, token, Some(reply("unverified")))
            .is_err()
    );
    let failure = Reply {
        failed: true,
        ..reply("could not access the browser")
    };
    assert_eq!(
        b.receipt(&live.id, token, Some(failure))?["status"],
        "failed"
    );
    assert!(live.accept()?.failed);
    drop(live);
    let live = b.offer("step", &sample(temp.path(), false), duration, duration)?;
    let id = live.id.clone();
    let claim = b.claim(&id)?;
    drop(live);
    assert!(
        b.receipt(&id, claim["token"].as_str().unwrap(), Some(reply("late")))
            .is_err()
    );
    assert!(b.claim(&id).is_err());
    assert!(b.pending()?.is_empty());
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_held_file_lock_cannot_authorize_a_different_dispatcher_generation() -> Result<()> {
    let (temp, b) = fixture(Host::Codex)?;
    let duration = Duration::from_secs(30);
    for before_claim in [true, false] {
        let live = b.offer("step", &sample(temp.path(), false), duration, duration)?;
        let claim = if before_claim {
            None
        } else {
            Some(b.claim(&live.id)?)
        };
        let path = b.root.join(format!("{}.job", live.id));
        let mut metadata: Value = read_json(&path)?;
        let birth = metadata["dispatcher"]["generation"].as_u64().unwrap();
        metadata["dispatcher"]["generation"] = json!(birth.wrapping_add(1));
        crate::network::save_json(&path, &metadata, true)?;
        assert!(queue::held(&b.root.join(format!("{}.owner", live.id)))?);
        assert!(b.pending()?.is_empty());
        if let Some(claim) = claim {
            let token = claim["token"].as_str().unwrap();
            assert!(b.receipt(&live.id, token, None).is_err());
            assert!(b.receipt(&live.id, token, Some(reply("late"))).is_err());
            assert!(!b.root.join(format!("{}.reply", live.id)).exists());
        } else {
            assert!(b.claim(&live.id).is_err());
            assert!(b.read_job(&live.id)?.claim.is_none());
        }
    }
    Ok(())
}

#[test]
fn no_unattended_legacy_fallback_or_stale_pickup() -> Result<()> {
    let (tmp, b) = fixture(Host::Agy)?;
    let send = || Dispatch {
        thread_key: "one",
        assignment: sample(tmp.path(), false),
        timeout: Duration::from_millis(50),
    };
    assert!(
        b.dispatch(send(), &|| Ok(false), &|_| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("未连接")
    );
    let owner = b.presence("sidecar")?;
    assert_eq!(b.status()?["ready"], true);
    assert!(b.presence("sidecar").is_err());
    assert!(
        b.dispatch(send(), &|| Ok(false), &|_| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("规定时间")
    );
    assert!(b.pending()?.is_empty());
    let live = b.offer(
        "one",
        &sample(tmp.path(), false),
        Duration::ZERO,
        Duration::from_secs(20),
    )?;
    assert!(b.mark_wake(&live.id, false)?.is_none());
    assert!(b.claim(&live.id).is_err());
    drop(owner);
    assert_eq!(b.status()?["ready"], false);
    Ok(())
}

#[test]
fn project_list_is_opt_in_read_only_and_keeps_existing_sidecar_ids() -> Result<()> {
    let (dir, bridge) = fixture(Host::Agy)?;
    let config = dir.path().join("settings");
    assert_eq!(
        bridge.projects(Some(&config), false)?,
        json!({"project_ids":[]})
    );
    assert!(!config.exists());
    fs::create_dir(&config)?;
    let file = config.join("config.json");
    let raw = serde_json::to_vec(&json!({
        "other":{"projectId":"private"},
        "sidecars":{
            "one":{"projectId":"b", "env":{"key":"private"}},
            "two":{"projectId":"a"},
            "three":{"projectId":"b"},
            "four":{"projectId":"<projectId>"},
            "five":{"projectId":"invalid\nkey"},
            "six":{"projectId":null}
        }
    }))?;
    fs::write(&file, &raw)?;
    assert_eq!(
        bridge.projects(Some(&config), false)?,
        json!({"project_ids":["a","b"]})
    );
    assert_eq!(fs::read(file)?, raw);
    assert!(
        Bridge::at(Host::Codex, Some(dir.path()))?
            .projects(Some(&config), false)
            .is_err()
    );
    Ok(())
}

#[test]
fn fresh_install_finds_user_projects_but_never_offers_service_projects() -> Result<()> {
    let (root, bridge) = fixture(Host::Agy)?;
    let dir = root.path();
    let projects = dir.join("projects");
    fs::create_dir(&projects)?;
    let user = "1c682779-4cef-4483-9adc-bc96cb94afc6";
    let service = "a67c459f-c533-449a-ad87-0519a77a25df";
    let unrelated = "9d9c7578-b838-4cbd-a4f9-7c7268474f40";
    let record =
        |id: &str, data: Value| fs::write(projects.join(format!("{id}.json")), data.to_string());
    record(
        user,
        json!({"name":"验收项目","id":user,"projectResources":{"resources":[{"folderUri":"file:///private"}]},"permissionGrants":{"other":"private"}}),
    )?;
    record(
        service,
        json!({"name":"service","id":service,"sidecar":{"sidecarId":"other"}}),
    )?;
    record(unrelated, json!({"name":"wrong id","id":user}))?;
    record(
        "default-cli-project",
        json!({"name":"not an App project","id":"default-cli-project"}),
    )?;
    fs::write(
        projects.join("92ea5d6d-e975-40d8-9d74-fa0ca3f942d3.json"),
        b"{",
    )?;
    assert_eq!(
        bridge.projects(Some(dir), false)?,
        json!({"project_ids":[user]})
    );
    fs::write(
        dir.join("config.json"),
        json!({"sidecars":{
            "swarm/swarm_board":{"projectId":"system"},
            "other":{"projectId":service},
            "prior":{"projectId":user}
        }})
        .to_string(),
    )?;
    assert_eq!(
        bridge.projects(Some(dir), true)?,
        json!({"project_ids":[user],"project_names":{(user):"验收项目"}})
    );
    assert_eq!(
        bridge.projects(Some(dir), false)?,
        json!({"project_ids":[user]})
    );
    Ok(())
}

#[test]
fn empty_agy_mcp_placeholder_can_be_registered_but_corrupt_profiles_are_preserved() -> Result<()> {
    let (root, bridge) = fixture(Host::Agy)?;
    let dir = root.path();
    let mcp = dir.join("mcp_config.json");
    let mut opts = Setup {
        config_dir: Some(dir.into()),
        project_id: Some("test".into()),
        write: true,
        ..Default::default()
    };
    for original in [r#"{"mcpServers":{"#, r#"{"a":0,"a":1}"#, "null"] {
        fs::write(&mcp, original)?;
        assert!(setup(&bridge, &opts).is_err());
        assert_eq!(fs::read_to_string(&mcp)?, original);
        assert!(!dir.join("config.json").exists());
    }
    fs::write(&mcp, b"")?;
    fs::write(dir.join("config.json"), r#"{"userSettings":{"keep":true}}"#)?;
    assert_eq!(
        setup(&bridge, &opts)?["changed"].as_array().unwrap().len(),
        3
    );
    assert_eq!(setup(&bridge, &opts)?["changed"], json!([]));
    opts.write = false;
    opts.remove = true;
    setup(&bridge, &opts)?;
    assert!(read_json::<Value>(&mcp)?["mcpServers"]["qiao_desktop"].is_null());
    assert_eq!(
        read_json::<Value>(&dir.join("config.json"))?["userSettings"]["keep"],
        true
    );
    Ok(())
}

#[test]
fn agy_eager_upgrade_only_changes_the_owned_mcp_entry() -> Result<()> {
    let (root, bridge) = fixture(Host::Agy)?;
    let dir = root.path();
    let mcp = dir.join("mcp_config.json");
    let mut opts = Setup {
        config_dir: Some(dir.to_owned()),
        project_id: Some("test".into()),
        ..Default::default()
    };
    let expected = setup(&bridge, &opts)?["server"].clone();
    assert_eq!(
        expected["tools"],
        json!({"claim_job":{"eager":true},"finish_job":{"eager":true}})
    );
    let mut old = expected.clone();
    old.as_object_mut().unwrap().remove("tools");
    opts.write = true;
    setup(&bridge, &opts)?;
    let legacy = json!({"mcpServers":{"qiao_desktop":old,"other":{"disabled":true}}});
    fs::write(&mcp, legacy.to_string())?;
    assert_eq!(setup(&bridge, &opts)?["changed"], json!([mcp]));
    assert_eq!(setup(&bridge, &opts)?["changed"], json!([]));
    let saved = read_json::<Value>(&mcp)?;
    assert_eq!(saved["mcpServers"]["qiao_desktop"], expected);
    assert_eq!(saved["mcpServers"]["other"]["disabled"], true);
    for (key, val) in [
        ("disabled", json!(true)),
        ("env", json!({"X":"local"})),
        ("tools", json!({"claim_job":{"eager":false}})),
        ("command", json!("other")),
    ] {
        let mut edited = legacy.clone();
        edited["mcpServers"]["qiao_desktop"][key] = val;
        fs::write(&mcp, edited.to_string())?;
        assert!(setup(&bridge, &opts).is_err());
        assert_eq!(read_json::<Value>(&mcp)?, edited);
    }
    Ok(())
}

#[test]
fn agy_managed_project_migration_is_idempotent_and_removable() -> Result<()> {
    let (root, bridge) = fixture(Host::Agy)?;
    let dir = root.path();
    let folder = dir.join("projects");
    fs::create_dir(&folder)?;
    let source = "47871961-20e3-4617-85f3-7df36b57962d";
    let managed = "402da76f-46ad-4b74-95be-d8a4993be84e";
    let mut opts = Setup {
        config_dir: Some(dir.to_owned()),
        write: true,
        project_id: Some(source.into()),
        ..Default::default()
    };
    setup(&bridge, &opts)?;
    let original = json!({"id":source,"name":"test","isWorkspaceOnly":false,
        "projectResources":{"resources":[{"folderUri":"file:///test"}]},
        "permissionGrants":{"v2Migrated":true},"settings":{}});
    let mut shadow = original.clone();
    shadow["id"] = json!(managed);
    shadow["sidecar"] = json!({"sidecarId":"qiao-desktop"});
    shadow["name"] = json!("qiao-desktop");
    shadow["permissionGrants"]["permissionGrants"] = json!({});
    let record = folder.join(format!("{managed}.json"));
    fs::write(&record, shadow.to_string())?;
    fs::write(folder.join(format!("{source}.json")), original.to_string())?;
    let profile = dir.join("config.json");
    let migrated = json!({"sidecars":{"qiao-desktop":{"projectId":managed,"schemaVersion":1,"enabled":true}},"preserve":true});
    fs::write(&profile, migrated.to_string())?;
    assert_eq!(setup(&bridge, &opts)?["changed"], json!([]));
    assert_eq!(fs::read_to_string(&profile)?, migrated.to_string());
    assert_eq!(
        bridge.projects(Some(dir), false)?,
        json!({"project_ids":[source]})
    );
    shadow["projectResources"]["resources"][0]["folderUri"] = json!("file:///different");
    fs::write(&record, shadow.to_string())?;
    assert_eq!(setup(&bridge, &opts)?["changed"], json!([profile]));
    assert_eq!(
        read_json::<Value>(&profile)?["sidecars"]["qiao-desktop"]["projectId"],
        source
    );
    opts.write = false;
    opts.remove = true;
    let mut unsupported = migrated.clone();
    unsupported["sidecars"]["qiao-desktop"]["schemaVersion"] = json!(2);
    fs::write(&profile, unsupported.to_string())?;
    assert!(setup(&bridge, &opts).is_err());
    assert_eq!(read_json::<Value>(&profile)?, unsupported);
    fs::write(&profile, migrated.to_string())?;
    assert_eq!(
        setup(&bridge, &opts)?["changed"].as_array().unwrap().len(),
        3
    );
    assert_eq!(
        read_json::<Value>(&profile)?,
        json!({"sidecars":{},"preserve":true})
    );
    assert_eq!(read_json::<Value>(&record)?, shadow);
    Ok(())
}

#[test]
fn installation_is_explicit_idempotent_scoped_and_reversible() -> Result<()> {
    let (tmp, b) = fixture(Host::Agy)?;
    let dir = tmp.path().join("host config");
    let mut opts = Setup {
        config_dir: Some(dir.clone()),
        ..Default::default()
    };
    assert_eq!(setup(&b, &opts)?["preview"], true);
    assert!(!dir.exists());
    opts.write = true;
    assert!(setup(&b, &opts).is_err());
    opts.project_id = Some("<projectId>".into());
    assert!(setup(&b, &opts).is_err());
    fs::create_dir(&dir)?;
    let settings = dir.join("config.json");
    let mcp = dir.join("mcp_config.json");
    let manifest = dir.join("sidecars/qiao-desktop/sidecar.json");
    let before = json!({"extra":["test"],"sidecars":{"keep":{"enabled":false}}});
    fs::write(&settings, serde_json::to_vec(&before)?)?;
    let other = json!({"mcpServers":{"keep":{"env":{"EXAMPLE":"private-value"}}}});
    fs::write(&mcp, serde_json::to_vec(&other)?)?;
    opts.project_id = Some("demo".into());
    let change = setup(&b, &opts)?;
    assert_eq!(change["changed"].as_array().unwrap().len(), 3);
    assert!(!change.to_string().contains("private-value"));
    assert_eq!(read_json::<Value>(&manifest)?["args"][5], "sidecar");
    assert_eq!(
        read_json::<Value>(&mcp)?["mcpServers"]["qiao_desktop"]["args"][5],
        "mcp"
    );
    assert_eq!(setup(&b, &opts)?["changed"], json!([]));
    opts.project_id = Some("updated".into());
    assert_eq!(setup(&b, &opts)?["changed"], json!([settings]));
    assert_eq!(
        read_json::<Value>(&settings)?["sidecars"]["qiao-desktop"]["projectId"],
        "updated"
    );
    opts.remove = true;
    opts.write = false;
    setup(&b, &opts)?;
    assert_eq!(read_json::<Value>(&settings)?, before);
    assert_eq!(read_json::<Value>(&mcp)?, other);
    assert!(!manifest.exists());
    assert_eq!(setup(&b, &opts)?["changed"], json!([]));
    Ok(())
}

#[test]
fn foreign_entries_and_invalid_config_do_not_result_in_partial_installations() -> Result<()> {
    let (tmp, b) = fixture(Host::Agy)?;
    let settings = tmp.path().join("config.json");
    let opts = Setup {
        config_dir: Some(tmp.path().into()),
        project_id: Some("test".into()),
        write: true,
        ..Default::default()
    };
    for bytes in [
        "invalid secret-line",
        r#"{"unrelated":[{"a":1,"a":"secret-line"}]}"#,
        r#"{"sidecars":{"qiao-desktop":{"enabled":true,"projectId":"foreign"}}}"#,
    ] {
        fs::write(&settings, bytes)?;
        let error = setup(&b, &opts).unwrap_err();
        assert!(!format!("{error:#}").contains("secret-line"));
        assert_eq!(fs::read_to_string(&settings)?, bytes);
        assert!(!tmp.path().join("mcp_config.json").exists());
        assert!(!tmp.path().join("sidecars").exists());
    }
    Ok(())
}

#[test]
fn codex_toml_and_claude_json_keep_unrelated_entries() -> Result<()> {
    for host in [Host::Codex, Host::Claude] {
        let (tmp, b) = fixture(host)?;
        let mut opts = Setup {
            config_dir: Some(tmp.path().into()),
            write: true,
            ..Default::default()
        };
        let (name, initial) = if host == Host::Codex {
            (
                "config.toml",
                "# keep\n[mcp_servers.original]\ncommand = \"private-value\"\n",
            )
        } else {
            (
                "claude_desktop_config.json",
                r#"{"mcpServers":{"original":{"command":"private-value"}}}"#,
            )
        };
        let file = tmp.path().join(name);
        fs::write(&file, initial)?;
        assert!(!setup(&b, &opts)?.to_string().contains("private-value"));
        assert!(fs::read_to_string(&file)?.contains("qiao_desktop"));
        assert_eq!(setup(&b, &opts)?["changed"], json!([]));
        opts.write = false;
        opts.remove = true;
        setup(&b, &opts)?;
        let after = fs::read_to_string(&file)?;
        assert!(!after.contains("qiao_desktop"));
        if host == Host::Codex {
            assert!(after.contains(initial));
        } else {
            assert_eq!(
                serde_json::from_str::<Value>(&after)?,
                serde_json::from_str::<Value>(initial)?
            );
        }
    }
    Ok(())
}
