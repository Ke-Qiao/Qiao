use super::*;
use crate::{crypto::sha256_hex, state_machine::DEFAULT_EXPORT_POLICY_TOML};
use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::json;

fn default_policy() -> ExportPolicy {
    ExportPolicy::parse(1, DEFAULT_EXPORT_POLICY_TOML).unwrap()
}

#[test]
fn v1_toml_is_strict_and_patterns_are_component_aware() -> Result<()> {
    let body = "# pinned exactly\r\nversion = 1 # format\nmax_blob_bytes=73\ndeny_globs = [\n'docs/**/d?mp', 'config/*.cfg',\n  \"*密钥*\", # whole component at any depth\n \"certs/\\u0073ign\",\n]\nredact_patterns=[]";
    let p = ExportPolicy::parse(1, body)?;
    assert_eq!(p.max_blob_bytes, 73);
    for path in [
        "docs/a/b/dump",
        "docs/damp/sub.txt",
        "CONFIG/private.cfg",
        "src/本地密钥/README",
        "certs/sign",
    ] {
        assert!(p.denied(path), "{path}");
    }
    for path in [
        "x/docs/a/dump",
        "config/a/ok.cfg",
        "docs/a/dumping",
        "certs/signature.rs",
        "src/a.txt",
    ] {
        assert!(!p.denied(path), "{path}");
    }
    assert!(!p.scrub("Bearer example").redacted);
    assert!(p.scrub("MY_SECRET=example").redacted);
    assert_eq!(default_policy().max_blob_bytes, 2 * 1024 * 1024);
    assert!(ExportPolicy::parse(2, body).is_err());
    let good = "version=1\ndeny_globs=[]\nredact_patterns=[]";
    for bad in [
        "version=1",
        "version=01\ndeny_globs=[]\nredact_patterns=[]",
        "version=2\ndeny_globs=[]\nredact_patterns=[]",
        "version=1 deny_globs=[]\nredact_patterns=[]",
        "version=1\ndeny_globs=['*' '*']\nredact_patterns=[]",
        "version=1\ndeny_globs=[\"a\nsecret\"]\nredact_patterns=[]",
        "version=1\ndeny_globs=['[abc]*']\nredact_patterns=[]",
        "version=1\ndeny_globs=[]\nredact_patterns=['misspelled_scrubber']",
    ] {
        assert!(ExportPolicy::parse(1, bad).is_err(), "{bad}");
    }
    for tail in [
        "\nother=2",
        "\nversion=1",
        " trailing",
        "\nmax_blob_bytes=-1",
        "\nmax_blob_bytes=3.2",
    ] {
        assert!(ExportPolicy::parse(1, &(good.to_owned() + tail)).is_err());
    }
    Ok(())
}

#[test]
fn path_filter_normalizes_relative_paths_but_never_resolves_traversal() -> Result<()> {
    let p = default_policy();
    assert_eq!(normalize_path("./src//模块/lib.rs")?, "src/模块/lib.rs");
    for invalid in [
        "",
        ".",
        "/a",
        "C:/a",
        "a/../b",
        "a/.GiT/index",
        "a\\x",
        ".git. /config",
        "a/Git~1/objects",
        "src/a\0b",
        ".gi\u{200c}t/file",
    ] {
        assert!(normalize_path(invalid).is_err(), "{invalid:?}");
        assert!(p.denied(invalid));
    }
    for denied in [
        ".env.production",
        "x/.ENV",
        "certs/id_rsa",
        "x/EXAMPLE.KEY",
        "config/credentials.json",
        "secrets/public/readme",
        ".npmrc",
    ] {
        assert!(p.denied(denied));
    }
    assert!(!p.denied("src/lib.rs"));
    Ok(())
}

#[test]
fn f9_whole_pem_view_preserves_slice_coordinates_and_masks_to_eof() {
    let p = default_policy();
    let raw = "before\r\npre -----BEGIN OPENSSH PRIVATE KEY-----\r\nsynthetic-A\r\nsynthetic-B\r\nsynthetic-C\r\n-----END PRIVATE KEY-----\r\nsynthetic-D\r\n-----END OPENSSH PRIVATE KEY----- suffix\r\nafter";
    let ex = p.scrub(raw);
    assert!(ex.redacted && !ex.patch_writable);
    assert_eq!(ex.sanitized_text.lines().count(), raw.lines().count());
    assert_eq!(ex.sanitized_text.matches("\r\n").count(), 8);
    for line in ex.sanitized_text.lines().skip(2).take(5) {
        assert_eq!(line, "[REDACTED:private_key_pem]");
    }
    assert!(ex.sanitized_text.contains(" suffix\r\nafter"));
    assert!(!ex.sanitized_text.contains("synthetic"));
    for data in [
        "-----BEGIN RSA PRIVATE KEY-----\nsynthetic\nunclosed",
        "MY_SECRET=\"-----BEGIN PRIVATE KEY-----\r\nsynthetic\r\nunclosed",
    ] {
        let out = p.scrub(data);
        assert_eq!(
            out.sanitized_text.lines().last(),
            Some("[REDACTED:private_key_pem]")
        );
        assert!(!out.sanitized_text.contains("synthetic"));
    }
    let clean = p.scrub("pub fn 布局() {}\n");
    assert_eq!(clean.sanitized_text, "pub fn 布局() {}\n");
    assert!(!clean.redacted && clean.patch_writable);
}

#[test]
fn f9_same_line_tokens_quoted_json_and_environment_values_are_scrubbed_in_full() -> Result<()> {
    let p = default_policy();
    let input = "fn stable_name() { /* Bearer demo.abc+/= */ } qsvc_1234abcd ghp_example gho_example github_pat_example sk-dummy123 xoxb-a-b AKIA0123456789ABCDEF";
    let v = p.scrub(input);
    assert!(v.sanitized_text.contains("stable_name()"));
    for value in [
        "demo.abc",
        "1234abcd",
        "example",
        "dummy123",
        "xoxb-a",
        "AKIA012345",
    ] {
        assert!(!v.sanitized_text.contains(value));
    }
    assert_eq!(
        v.sanitized_text
            .matches("[REDACTED:api_key_prefix]")
            .count(),
        6
    );
    let value = r#"{"APP_\u0054OKEN": "位\"置/末", "PASSWORD": "two\\three", "other": "可见", "api_key": 1234, "nested_SECRET": [1, {"in": "private"}]}"#;
    let escaped_token = r#"{"X_TOKEN":"ghp_fixture\"suffix-must-not-remain", "visible":"ok"}"#;
    let nested: serde_json::Value = serde_json::from_str(&p.scrub(escaped_token).sanitized_text)?;
    assert_eq!(
        nested,
        json!({"X_TOKEN":"[REDACTED:secret_assignment]","visible":"ok"})
    );
    let wrapped = json!({"log": r#"{"API_KEY":"wrapped-fixture"}"#}).to_string();
    let outer: serde_json::Value = serde_json::from_str(&p.scrub(&wrapped).sanitized_text)?;
    let inner: serde_json::Value = serde_json::from_str(outer["log"].as_str().unwrap())?;
    assert_eq!(inner["API_KEY"], "[REDACTED:secret_assignment]");
    let sanitized = p.scrub(value).sanitized_text;
    let json: serde_json::Value = serde_json::from_str(&sanitized)?;
    for key in ["APP_TOKEN", "PASSWORD", "api_key", "nested_SECRET"] {
        assert_eq!(json[key], "[REDACTED:secret_assignment]");
    }
    assert_eq!(json["other"], "可见");
    let env = p
        .scrub("A_API_KEY = 'a b' B_PASSWORD=x y C_TOKEN=abc,xyz\nkeep this line")
        .sanitized_text;
    assert_eq!(
        env,
        "A_API_KEY = '[REDACTED:secret_assignment]' B_PASSWORD=[REDACTED:secret_assignment] C_TOKEN=[REDACTED:secret_assignment]\nkeep this line"
    );
    // Searching or cutting any offset of the returned view cannot reveal a withheld substring.
    let secret = "Q".repeat(4096);
    let v = p.scrub(&format!("prefix BEARER {secret}\nsafe suffix"));
    let joined = v
        .sanitized_text
        .as_bytes()
        .chunks(5)
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    assert!(!String::from_utf8(joined)?.contains("QQ"));
    Ok(())
}

fn fixture(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE qiao_export_policies(policy_id INTEGER PRIMARY KEY,scrubber_version INTEGER,policy_toml TEXT,policy_digest TEXT);
      CREATE TABLE qiao_input_snapshots(snapshot_id INTEGER PRIMARY KEY,tree_oid TEXT,redacted_paths_json TEXT,omitted_manifest_json TEXT,export_policy_id INTEGER);")?;
    let policy = DEFAULT_EXPORT_POLICY_TOML.replace("\".env\",", "\".env\", \"custom-*.toml\",");
    conn.execute(
        "INSERT INTO qiao_export_policies VALUES (1,1,?1,?2)",
        params![policy, sha256_hex(policy.as_bytes())],
    )?;
    conn.execute(
        "INSERT INTO qiao_input_snapshots VALUES (9,?1,?2,?3,1)",
        params![
            "a".repeat(40),
            json!(["src/auth.rs"]).to_string(),
            json!([
                {"path":".env.production","reason":"filtered_by_export_policy"},
                {"path":"link","reason":"symlink"},{"path":"vendor/pkg","reason":"gitlink"},
                {"path":"big.bin","reason":"too_large"},{"path":"image.png","reason":"binary"},
                {"path":"future.reason","reason":"unknown_to_this_client"},
                {"path":"only-in-summary.rs","reason":"initial_context_budget"}
            ])
            .to_string()
        ],
    )?;
    Ok(())
}

#[test]
fn f9_historical_policy_is_reproducible_and_integrity_checked() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("policy.sqlite");
    {
        let c = Connection::open(&path)?;
        fixture(&c)?;
    }
    let c = Connection::open(&path)?;
    let a = ExportPolicy::load(&c, 1)?;
    let (v, body): (i64, String) = c.query_row(
        "SELECT scrubber_version,policy_toml FROM qiao_export_policies",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let b = ExportPolicy::parse(v, &body)?;
    assert_eq!(a, b);
    assert!(a.denied("sub/custom-key.toml"));
    assert!(!default_policy().denied("sub/custom-key.toml"));
    assert_eq!(a.scrub("Bearer fixture"), b.scrub("Bearer fixture"));
    c.execute("UPDATE qiao_export_policies SET scrubber_version=2", [])?;
    assert!(ExportPolicy::load(&c, 1).is_err());
    c.execute(
        "UPDATE qiao_export_policies SET scrubber_version=1,policy_toml=policy_toml||' '",
        [],
    )?;
    assert!(ExportPolicy::load(&c, 1).is_err());
    Ok(())
}
fn edit(p: &str) -> String {
    format!("diff --git a/{p} b/{p}\n--- a/{p}\n+++ b/{p}\n@@ -1 +1 @@\n-old\n+new\n")
}
fn denied(c: &Connection, patch: &str) {
    assert_eq!(
        validate_unified_diff_against_snapshot(c, 9, patch)
            .unwrap_err()
            .to_string(),
        "patch_touches_protected_file"
    );
}

#[test]
fn f9_preflight_guards_all_endpoints_and_protected_directory_conflicts() -> Result<()> {
    let c = Connection::open_in_memory()?;
    fixture(&c)?;
    for clean in ["src/lib.rs", "only-in-summary.rs", "folder/file name.txt"] {
        validate_unified_diff_against_snapshot(&c, 9, &edit(clean))?;
    }
    let quoted = "diff --git \"a/source \\344\\270\\255\" \"b/source \\344\\270\\255\"\nold mode 100644\nnew mode 100755\n";
    assert_eq!(unified_diff_paths(quoted)?, vec!["source 中"]);
    validate_unified_diff_against_snapshot(&c, 9, quoted)?;
    for protected in [
        "src/auth.rs",
        "src",
        "SRC/AUTH.RS",
        ".env.production",
        "certs/id_rsa",
        "custom-keys.toml",
        "link/file.txt",
        "vendor/pkg/README",
        "big.bin",
        "image.png",
        "future.reason",
        "../outside",
        "nested/.git/HEAD",
        "a//b",
    ] {
        denied(&c, &edit(protected));
    }
    for kind in ["rename", "copy"] {
        for (a, b) in [
            ("src/auth.rs", "new"),
            ("new", "link/child"),
            ("new", "src"),
        ] {
            denied(
                &c,
                &format!(
                    "diff --git a/{a} b/{b}\nsimilarity index 100%\n{kind} from {a}\n{kind} to {b}\n"
                ),
            );
        }
    }
    denied(
        &c,
        "diff --git \"a/.\\145nv.production\" \"b/.\\145nv.production\"\ndeleted file mode 100644\n",
    );
    denied(
        &c,
        "--- a/src/lib.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\ndiff --git a/link b/link\ndeleted file mode 120000\n",
    );
    for p in [
        "diff --git a/new b/new\nnew file mode 120000\n",
        "diff --git a/new b/new\nnew file mode 160000\n",
        "diff --git a/new b/new\nGIT binary patch\n",
        "diff --git a/x b/x\nrename from .env\nrename to x\n",
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -5,3 +5 @@\n-line\n+line\n",
        "--- a/F\n+++ b/../x\n@@ -1 +1 @@\n-a\n+b\n",
    ] {
        denied(&c, p);
    }
    // A header-like sequence inside a correctly counted hunk is just file data.
    validate_unified_diff_against_snapshot(
        &c,
        9,
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n--- a/old-content\n+++ b/new-content\n",
    )?;
    c.execute("UPDATE qiao_input_snapshots SET tree_oid=NULL", [])?;
    denied(&c, &edit("src/lib.rs"));
    Ok(())
}
