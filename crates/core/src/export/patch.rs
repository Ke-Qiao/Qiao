//! Preflight only. No diff is applied here. Supported input is an ordinary
//! unified text patch with canonical a/ and b/ prefixes (or /dev/null). A future
//! executor must apply exactly these bytes with fixed -p1, never caller flags.
use super::{ExportPolicy, normalize_path};
use anyhow::{Result, anyhow, ensure};
use rusqlite::Connection;
use std::collections::BTreeSet;

const REJECT: &str = "patch_touches_protected_file";
fn reject<T>() -> Result<T> {
    Err(anyhow!(REJECT))
}

#[derive(serde::Deserialize)]
struct Omission {
    path: String,
    reason: String,
    kind: Option<String>,
}

/// Evaluate every touched endpoint against the *snapshot's* policy and manifest,
/// not today's branch/policy. Directory/file or symlink-ancestor substitutions
/// are protected in both directions. Unknown omission reasons are read-only.
pub fn validate_patch_paths_against_snapshot(
    conn: &Connection,
    snapshot_id: i64,
    touched_paths: &[String],
) -> Result<()> {
    ensure!(!touched_paths.is_empty(), REJECT);
    let (tree,redacted,omitted,version,toml,digest):(Option<String>,String,String,i64,String,String)=conn.query_row(
        "SELECT s.tree_oid,s.redacted_paths_json,s.omitted_manifest_json,p.scrubber_version,p.policy_toml,p.policy_digest
         FROM qiao_input_snapshots s JOIN qiao_export_policies p ON p.policy_id=s.export_policy_id WHERE s.snapshot_id=?1",
        [snapshot_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
    ).map_err(|_|anyhow!(REJECT))?;
    ensure!(
        tree.is_some_and(|oid| matches!(oid.len(), 40 | 64)
            && oid
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))),
        REJECT
    );
    let policy = ExportPolicy::stored(version, &toml, &digest).map_err(|_| anyhow!(REJECT))?;
    let mut protected = BTreeSet::new();
    let mut block = |p: &str| -> Result<()> {
        protected.insert(
            normalize_path(p)
                .map_err(|_| anyhow!(REJECT))?
                .to_lowercase(),
        );
        Ok(())
    };
    for p in serde_json::from_str::<Vec<String>>(&redacted).map_err(|_| anyhow!(REJECT))? {
        block(&p)?;
    }
    for item in serde_json::from_str::<Vec<Omission>>(&omitted).map_err(|_| anyhow!(REJECT))? {
        if item.reason == "initial_context_budget"
            || (item.kind.as_deref() == Some("artifact") && item.reason == "artifact_on_demand")
        {
            continue;
        }
        // A pathname with no unambiguous portable spelling makes this snapshot read-only.
        ensure!(item.reason != "invalid_path", REJECT);
        block(&item.path)?;
    }
    for path in touched_paths {
        let p = normalize_path(path).map_err(|_| anyhow!(REJECT))?;
        ensure!(p == *path && !policy.denied(&p), REJECT);
        let key = p.to_lowercase();
        ensure!(
            !protected.contains(&key)
                && !key
                    .match_indices('/')
                    .any(|(off, _)| protected.contains(&key[..off])),
            REJECT
        );
        let subtree = format!("{key}/");
        ensure!(
            !protected
                .range(subtree.clone()..)
                .next()
                .is_some_and(|name| name.starts_with(&subtree)),
            REJECT
        );
    }
    Ok(())
}

pub fn validate_unified_diff_against_snapshot(
    conn: &Connection,
    snapshot_id: i64,
    patch: &str,
) -> Result<()> {
    validate_patch_paths_against_snapshot(conn, snapshot_id, &unified_diff_paths(patch)?)
}

// Consume a Git C-quoted filename. Decode before checking paths, including
// octal-encoded UTF-8. Unknown escapes and arbitrary raw-byte names fail closed.
fn quoted(s: &str) -> Result<(String, &str)> {
    let b = s.as_bytes();
    ensure!(b.first() == Some(&b'"'), REJECT);
    let mut i = 1;
    let mut bytes = Vec::new();
    while i < b.len() {
        match b[i] {
            b'"' => {
                return Ok((
                    String::from_utf8(bytes).map_err(|_| anyhow!(REJECT))?,
                    &s[i + 1..],
                ));
            }
            b'\\' => {
                i += 1;
                let c = *b.get(i).ok_or_else(|| anyhow!(REJECT))?;
                match c {
                    b'"' | b'\\' => bytes.push(c),
                    b'a' => bytes.push(7),
                    b'b' => bytes.push(8),
                    b't' => bytes.push(9),
                    b'n' => bytes.push(10),
                    b'v' => bytes.push(11),
                    b'f' => bytes.push(12),
                    b'r' => bytes.push(13),
                    b'0'..=b'3' => {
                        let d = b.get(i..i + 3).ok_or_else(|| anyhow!(REJECT))?;
                        ensure!(d.iter().all(|n| (b'0'..=b'7').contains(n)), REJECT);
                        bytes.push((d[0] - b'0') * 64 + (d[1] - b'0') * 8 + (d[2] - b'0'));
                        i += 2;
                    }
                    _ => return reject(),
                }
            }
            c => bytes.push(c),
        }
        i += 1;
    }
    reject()
}
fn one_name(s: &str) -> Result<String> {
    if s.starts_with('"') {
        let (p, rest) = quoted(s)?;
        ensure!(rest.is_empty(), REJECT);
        Ok(p)
    } else {
        ensure!(!s.contains(['"', '\\', '\t', '\r']), REJECT);
        Ok(s.to_owned())
    }
}
fn path(s: &str) -> Result<String> {
    let p = normalize_path(s).map_err(|_| anyhow!(REJECT))?;
    ensure!(p == s, REJECT);
    Ok(p)
}
fn prefixed(s: &str, prefix: &str) -> Result<String> {
    path(s.strip_prefix(prefix).ok_or_else(|| anyhow!(REJECT))?)
}
fn git_pair(s: &str) -> Result<(String, String)> {
    if s.starts_with('"') {
        let (lhs, tail) = quoted(s)?;
        let rhs = one_name(tail.strip_prefix(' ').ok_or_else(|| anyhow!(REJECT))?)?;
        return Ok((prefixed(&lhs, "a/")?, prefixed(&rhs, "b/")?));
    }
    // Git does not necessarily quote spaces. Only accept an unambiguous split,
    // checking both names against the explicit ---/+++ or rename/copy endpoints.
    let mut pair = None;
    for (off, _) in s.match_indices(' ') {
        let rhs = &s[off + 1..];
        if !rhs.starts_with("b/") && !rhs.starts_with('"') {
            continue;
        }
        if let (Ok(a), Ok(b)) = (
            one_name(&s[..off]).and_then(|x| prefixed(&x, "a/")),
            one_name(rhs).and_then(|x| prefixed(&x, "b/")),
        ) {
            ensure!(pair.is_none(), REJECT);
            pair = Some((a, b));
        }
    }
    pair.ok_or_else(|| anyhow!(REJECT))
}
fn header_name(s: &str, prefix: &str) -> Result<Option<String>> {
    // The traditional timestamp separator is a literal TAB, not a space.
    let name = if s.starts_with('"') {
        let (name, rest) = quoted(s)?;
        ensure!(rest.is_empty() || rest.starts_with('\t'), REJECT);
        name
    } else {
        one_name(s.split_once('\t').map_or(s, |(name, _)| name))?
    };
    if name == "/dev/null" {
        Ok(None)
    } else {
        Ok(Some(prefixed(&name, prefix)?))
    }
}

#[derive(Default)]
struct Record {
    pair: Option<(String, String)>,
    old: Option<Option<String>>,
    new: Option<Option<String>>,
    from: Option<(bool, String)>,
    to: Option<(bool, String)>,
    mode: bool,
    hunks: bool,
}
impl Record {
    fn finish(self, seen: &mut BTreeSet<String>) -> Result<()> {
        ensure!(self.old.is_some() == self.new.is_some(), REJECT);
        ensure!(self.mode || self.hunks || self.from.is_some(), REJECT);
        let explicit = self.old.zip(self.new);
        if let Some((a, b)) = &explicit {
            ensure!(a.is_some() || b.is_some(), REJECT);
            if let Some((lhs, rhs)) = &self.pair {
                ensure!(
                    a.as_ref().is_none_or(|x| x == lhs) && b.as_ref().is_none_or(|x| x == rhs),
                    REJECT
                );
            }
        }
        match (self.from, self.to) {
            (Some((copy1, a)), Some((copy2, b))) => {
                ensure!(
                    copy1 == copy2 && self.pair.as_ref() == Some(&(a, b)),
                    REJECT
                );
            }
            (None, None) => (),
            _ => return reject(),
        }
        if let Some((a, b)) = explicit {
            seen.extend(a);
            seen.extend(b);
        }
        if let Some((a, b)) = self.pair {
            seen.insert(a);
            seen.insert(b);
        }
        Ok(())
    }
}
fn num(s: &str) -> Result<usize> {
    ensure!(
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()),
        REJECT
    );
    s.parse().map_err(|_| anyhow!(REJECT))
}
fn count(s: &str) -> Result<usize> {
    if let Some((start, n)) = s.split_once(',') {
        num(start)?;
        num(n)
    } else {
        num(s)?;
        Ok(1)
    }
}
fn hunk(s: &str) -> Result<(usize, usize)> {
    let s = s.strip_prefix("@@ -").ok_or_else(|| anyhow!(REJECT))?;
    let (lhs, s) = s.split_once(" +").ok_or_else(|| anyhow!(REJECT))?;
    let (rhs, tail) = s.split_once(" @@").ok_or_else(|| anyhow!(REJECT))?;
    ensure!(tail.is_empty() || tail.starts_with(' '), REJECT);
    let counts = (count(lhs)?, count(rhs)?);
    ensure!(counts != (0, 0), REJECT);
    Ok(counts)
}
fn mode(m: &str) -> Result<()> {
    ensure!(matches!(m, "100644" | "100755"), REJECT);
    Ok(())
}
fn index(s: &str) -> Result<()> {
    let mut parts = s.split(' ');
    let (a, b) = parts
        .next()
        .and_then(|s| s.split_once(".."))
        .ok_or_else(|| anyhow!(REJECT))?;
    for oid in [a, b] {
        ensure!(
            !oid.is_empty() && oid.len() <= 64 && oid.bytes().all(|b| b.is_ascii_hexdigit()),
            REJECT
        );
    }
    if let Some(m) = parts.next() {
        mode(m)?;
    }
    ensure!(parts.next().is_none(), REJECT);
    Ok(())
}

/// Collect **both** endpoints of every file record. Hunk lines are data and
/// counted before parsing more headers. Reject binary/combined patches, unsafe
/// modes and unrecognized syntax instead of attempting a best-effort guess.
pub fn unified_diff_paths(patch: &str) -> Result<Vec<String>> {
    ensure!(!patch.is_empty() && !patch.contains('\0'), REJECT);
    let mut seen = BTreeSet::new();
    let mut file: Option<Record> = None;
    let (mut old, mut new) = (0usize, 0usize);
    let mut after_body = false;
    for line in patch.split_terminator('\n') {
        if line == "\\ No newline at end of file" {
            ensure!(after_body, REJECT);
            after_body = false;
            continue;
        }
        if old != 0 || new != 0 {
            let prefix = line.as_bytes().first();
            match prefix {
                Some(b' ') if old > 0 && new > 0 => {
                    old -= 1;
                    new -= 1;
                }
                Some(b'-') if old > 0 => {
                    old -= 1;
                }
                Some(b'+') if new > 0 => {
                    new -= 1;
                }
                _ => return reject(),
            }
            after_body = true;
            continue;
        }
        after_body = false;
        // Paths in text headers can be octal quoted. Bound only header work,
        // not a legitimately long line of hunk data.
        ensure!(line.len() <= 64 * 1024 && !line.ends_with('\r'), REJECT);
        if let Some(pair) = line.strip_prefix("diff --git ") {
            if let Some(previous) = file.take() {
                previous.finish(&mut seen)?;
            }
            file = Some(Record {
                pair: Some(git_pair(pair)?),
                ..Record::default()
            });
            continue;
        }
        if let Some(name) = line.strip_prefix("--- ") {
            if file.as_ref().is_some_and(|r| r.old.is_some()) {
                file.take().unwrap().finish(&mut seen)?;
            }
            file.get_or_insert_with(Record::default).old = Some(header_name(name, "a/")?);
            continue;
        }
        let f = file.as_mut().ok_or_else(|| anyhow!(REJECT))?;
        if f.old.is_some() && f.new.is_none() {
            f.new = Some(header_name(
                line.strip_prefix("+++ ").ok_or_else(|| anyhow!(REJECT))?,
                "b/",
            )?);
            continue;
        }
        if line.starts_with("@@ -") {
            ensure!(f.old.is_some() && f.new.is_some(), REJECT);
            (old, new) = hunk(line)?;
            f.hunks = true;
            continue;
        }
        ensure!(!f.hunks && f.old.is_none() && f.pair.is_some(), REJECT);
        if let Some(s) = line.strip_prefix("index ") {
            index(s)?;
            continue;
        }
        if let Some(s) = line
            .strip_prefix("similarity index ")
            .or_else(|| line.strip_prefix("dissimilarity index "))
        {
            ensure!(
                s.strip_suffix('%')
                    .is_some_and(|n| num(n).is_ok_and(|v| v <= 100)),
                REJECT
            );
            continue;
        }
        if let Some(s) = [
            "new file mode ",
            "deleted file mode ",
            "new mode ",
            "old mode ",
        ]
        .iter()
        .find_map(|p| line.strip_prefix(p))
        {
            mode(s)?;
            f.mode = true;
            continue;
        }
        let mut matched = false;
        for (prefix, from, copy) in [
            ("rename from ", true, false),
            ("rename to ", false, false),
            ("copy from ", true, true),
            ("copy to ", false, true),
        ] {
            if let Some(s) = line.strip_prefix(prefix) {
                let slot = if from { &mut f.from } else { &mut f.to };
                ensure!(slot.is_none(), REJECT);
                *slot = Some((copy, path(&one_name(s)?)?));
                matched = true;
                break;
            }
        }
        ensure!(matched, REJECT);
    }
    ensure!(old == 0 && new == 0, REJECT);
    file.ok_or_else(|| anyhow!(REJECT))?.finish(&mut seen)?;
    ensure!(!seen.is_empty(), REJECT);
    Ok(seen.into_iter().collect())
}
