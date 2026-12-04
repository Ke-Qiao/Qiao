//! F5 process-crash boundaries. Each API call opens the same temporary DB anew; only the
//! busy timeout is test-local so a real competing SQLite writer fails the cut immediately.
//! B is a deterministic dispatch-plan materializer, not a Git adapter. A committed fan-out,
//! worker binding and completion event are observable non-idempotent publication effects.

use super::{
    ClaimedLeaseView, MarkerRecord, MaterializedCandidate, SubmissionResult,
    try_submission_exec_lock, write_atomic_marker,
};
use crate::{Inbox, contracts::OutputFormat, crypto::sha256_hex};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, ErrorCode, params};
use serde_json::json;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;

const ID: &str = "planner-result";
const PLAN: &str =
    r#"{"summary":"accepted plan","tasks":[{"agent":"writer","instruction":"one assignment"}]}"#;

struct Run {
    _tmp: TempDir,
    path: PathBuf,
    service: String,
    claim: ClaimedLeaseView,
}

#[derive(Debug, PartialEq, Eq)]
struct Row {
    seq: i64,
    generation: i64,
    state: String,
    relpath: String,
    digest: String,
    outcome: Option<String>,
    candidate_oid: Option<String>,
    updated_at: i64,
}

fn processing(seq: i64, generation: i64) -> SubmissionResult {
    SubmissionResult::Processing {
        submission_seq: seq,
        active_exec_gen: generation,
    }
}

fn build(_: i64, _: i64, bytes: &[u8]) -> Result<MaterializedCandidate> {
    assert_eq!(bytes, PLAN.as_bytes());
    Ok(MaterializedCandidate {
        candidate_commit_oid: None,
        result_text: std::str::from_utf8(bytes)?.to_owned(),
    })
}

fn no_build(_: i64, _: i64, _: &[u8]) -> Result<MaterializedCandidate> {
    panic!("Phase B must not run here")
}

fn no_verify(_: &MarkerRecord) -> Result<bool> {
    panic!("no current final marker should reach the verifier")
}

fn assert_busy(err: anyhow::Error) {
    assert!(
        matches!(err.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::DatabaseBusy),
        "{err:#}"
    );
}

impl Run {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("run.db");
        let mut inbox = Inbox::open(&path)?;
        let flow = serde_json::from_value(json!({"nodes":[
            {"id":"plan","agent":"agy","instruction":"plan work","dispatch":{"agents":["writer"],"max_tasks":1}},
            {"id":"join","agent":"review","instruction":"review work","needs":["plan"]}
        ]}))?;
        let ids = inbox.submit_pipeline(&flow, "request", None)?;
        let (_, service) = inbox.issue_service_credential("agy", 100)?;
        let claim = inbox
            .claim_service_task_at(&service, "claim-plan", None, || 101, || Ok(()))?
            .context("expected planner lease")?;
        assert_eq!(claim.task_id, ids["plan"]);
        Ok(Self {
            _tmp: tmp,
            path,
            service,
            claim,
        })
    }

    fn inbox(&self) -> Result<Inbox> {
        let inbox = Inbox::open(&self.path)?;
        inbox.conn.busy_timeout(Duration::ZERO)?;
        Ok(inbox)
    }

    fn submit(
        &self,
        payload: &[u8],
        work: impl FnOnce(i64, i64, &[u8]) -> Result<MaterializedCandidate>,
    ) -> Result<SubmissionResult> {
        self.inbox()?.submit_with_recovery(
            &self.path,
            &self.service,
            self.claim.task_id,
            self.claim.claim_seq,
            &self.claim.token,
            ID,
            OutputFormat::DispatchPlan,
            payload,
            || 110,
            |s, g, b| work(s, g, b).map(Ok),
        )
    }

    fn recover(
        &self,
        verify: impl FnOnce(&MarkerRecord) -> Result<bool>,
        rebuild: impl FnOnce(i64, i64, &[u8]) -> Result<MaterializedCandidate>,
    ) -> Result<SubmissionResult> {
        self.inbox()?.recover_submission(
            &self.path,
            &self.service,
            ID,
            &self.claim.token,
            || 120,
            verify,
            |s, g, b| rebuild(s, g, b).map(Ok),
        )
    }

    fn wrong_claim_cannot_recover(&self) -> Result<()> {
        let err = self
            .inbox()?
            .recover_submission(
                &self.path,
                &self.service,
                ID,
                "not this claim",
                || 120,
                no_verify,
                |s, g, b| no_build(s, g, b).map(Ok),
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("different claim or service"),
            "{err:#}"
        );
        Ok(())
    }

    fn dir(&self) -> PathBuf {
        self.path
            .with_file_name("run.db.driver")
            .join("submissions")
    }

    fn files(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for e in fs::read_dir(self.dir())? {
            names.push(
                e?.file_name()
                    .into_string()
                    .expect("server-generated filename"),
            );
        }
        names.sort();
        Ok(names)
    }

    fn check_payload(&self, name: &str, bytes: &[u8]) -> Result<()> {
        let nonce = name
            .strip_prefix("p-")
            .and_then(|s| s.strip_suffix(".payload"))
            .context("not p-<nonce>.payload")?;
        assert_eq!(nonce.len(), 32);
        assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        let path = self.dir().join(name);
        let meta = fs::symlink_metadata(&path)?;
        assert!(meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o077 == 0);
        assert_eq!(fs::read(path)?, bytes);
        Ok(())
    }

    fn row(&self) -> Result<Row> {
        let c = Connection::open(&self.path)?;
        assert_eq!(
            c.query_row("SELECT COUNT(*) FROM qiao_submissions", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        Ok(c.query_row(
            "SELECT submission_seq, active_exec_gen, state, payload_relpath, payload_digest,
                    outcome_json, candidate_commit_oid, updated_at_ms FROM qiao_submissions
             WHERE submission_id=?1 AND claim_seq=?2 AND task_id=?3 AND attempt=?4",
            params![
                ID,
                self.claim.claim_seq,
                self.claim.task_id,
                self.claim.attempt
            ],
            |r| {
                Ok(Row {
                    seq: r.get(0)?,
                    generation: r.get(1)?,
                    state: r.get(2)?,
                    relpath: r.get(3)?,
                    digest: r.get(4)?,
                    outcome: r.get(5)?,
                    candidate_oid: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )?)
    }

    fn check_effects(&self, committed: bool) -> Result<()> {
        let inbox = self.inbox()?;
        let task = inbox.get(self.claim.task_id)?;
        assert_eq!(task.status, if committed { "completed" } else { "claimed" });
        assert_eq!(task.result.as_deref(), committed.then_some(PLAN));
        let active: bool = inbox.conn.query_row(
            "SELECT active FROM qiao_claim_leases WHERE claim_seq=?1",
            [self.claim.claim_seq],
            |r| r.get(0),
        )?;
        assert_eq!(active, !committed);
        let completions = inbox
            .events(0, 50)?
            .into_iter()
            .filter(|e| {
                e.task_id == Some(task.id) && e.kind == "task_status" && e.status == "completed"
            })
            .count();
        assert_eq!(completions, committed as usize);
        let workers: Vec<_> = inbox
            .list()?
            .into_iter()
            .filter(|t| t.agent == "writer")
            .collect();
        assert_eq!(workers.len(), committed as usize);
        let published = inbox.dispatch_plan(task.id)?;
        assert_eq!(published.is_some(), committed);
        if let Some(plan) = published {
            assert_eq!(plan.tasks.len(), 1);
            assert_eq!(plan.tasks[0].task_id, Some(workers[0].id));
            assert_eq!(workers[0].status, "queued");
        }
        Ok(())
    }

    fn preparing(&self, generation: i64) -> Result<Row> {
        let r = self.row()?;
        assert_eq!(r.state, "preparing");
        assert_eq!(r.generation, generation);
        assert_eq!((r.outcome.as_ref(), r.candidate_oid.as_ref()), (None, None));
        assert_eq!(r.digest, sha256_hex(PLAN.as_bytes()));
        self.check_payload(
            r.relpath
                .strip_prefix("submissions/")
                .context("invalid payload_relpath")?,
            PLAN.as_bytes(),
        )?;
        self.check_effects(false)?;
        Ok(r)
    }

    // Independent expected marker, including the run/snapshot identity from the live claim.
    fn marker(&self, seq: i64, generation: i64) -> Result<MarkerRecord> {
        let (run_uuid, base_commit_oid) = Connection::open(&self.path)?.query_row(
            "SELECT r.run_uuid, i.base_commit_oid FROM qiao_run_meta r, qiao_input_snapshots i
             WHERE r.singleton=1 AND i.snapshot_id=?1",
            [self.claim.snapshot_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(MarkerRecord {
            run_uuid,
            task_id: self.claim.task_id,
            attempt: self.claim.attempt,
            claim_seq: self.claim.claim_seq,
            submission_seq: seq,
            exec_gen: generation,
            snapshot_id: self.claim.snapshot_id,
            base_commit_oid,
            candidate_commit_oid: None,
            materialized_result: PLAN.into(),
        })
    }

    fn committed_once(&self, seq: i64, generation: i64, receipt: SubmissionResult) -> Result<()> {
        assert_eq!(
            receipt,
            SubmissionResult::Committed {
                submission_seq: seq,
                task_id: self.claim.task_id,
                attempt: self.claim.attempt,
                candidate_commit_oid: None,
                result: PLAN.into()
            }
        );
        let row = self.row()?;
        assert_eq!(
            (row.seq, row.generation, row.state.as_str()),
            (seq, generation, "committed")
        );
        assert_eq!(row.candidate_oid, None); // a dispatch plan has no Git OID
        assert_eq!(row.digest, sha256_hex(PLAN.as_bytes()));
        self.check_payload(
            row.relpath
                .strip_prefix("submissions/")
                .context("invalid payload_relpath")?,
            PLAN.as_bytes(),
        )?;
        assert_eq!(
            serde_json::from_str::<SubmissionResult>(
                row.outcome.as_deref().context("missing receipt")?
            )?,
            receipt
        );
        let marker_file = self.dir().join(format!("s{seq}-g{generation}.marker.json"));
        assert_eq!(
            serde_json::from_reader::<_, serde_json::Value>(File::open(marker_file)?)?,
            serde_json::to_value(self.marker(seq, generation)?)?
        );
        self.check_effects(true)?;
        let cursor = self.inbox()?.latest_event_seq()?;
        let files = self.files()?;
        assert_eq!(self.submit(PLAN.as_bytes(), no_build)?, receipt);
        assert_eq!(self.recover(no_verify, no_build)?, receipt);
        self.wrong_claim_cannot_recover()?;
        let conflict = self.submit(b"different payload", no_build).unwrap_err();
        assert!(
            conflict.to_string().contains("idempotency_conflict"),
            "{conflict:#}"
        );
        assert_eq!(self.row()?, row);
        assert_eq!(self.files()?, files);
        assert_eq!(self.inbox()?.latest_event_seq()?, cursor);
        self.check_effects(true)
    }
}

#[test]
fn f5_payload_is_persisted_outside_phase_a_and_unbound_orphan_is_ignored() -> Result<()> {
    let run = Run::new()?;
    let writer = Connection::open(&run.path)?;
    writer.execute_batch("BEGIN IMMEDIATE")?;
    // SQLite cannot even BEGIN Phase A while this *other* connection holds the write lock.
    let orphan_bytes = br#"{"summary":"unbound","tasks":[{"agent":"writer","instruction":"never dispatch this"}]}"#;
    assert_busy(run.submit(orphan_bytes, no_build).unwrap_err());
    let files = run.files()?;
    assert_eq!(files.len(), 1);
    run.check_payload(&files[0], orphan_bytes)?;
    assert_eq!(
        writer.query_row("SELECT COUNT(*) FROM qiao_submissions", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    writer.execute_batch("ROLLBACK")?;
    assert!(run.recover(no_verify, no_build).is_err()); // no durable identity yet
    run.check_effects(false)?;

    let receipt = run.submit(PLAN.as_bytes(), build)?;
    let row = run.row()?;
    let name = row
        .relpath
        .strip_prefix("submissions/")
        .context("invalid payload_relpath")?;
    assert_ne!(name, files[0]);
    run.check_payload(name, PLAN.as_bytes())?;
    run.check_payload(&files[0], orphan_bytes)?;
    assert_eq!(row.digest, sha256_hex(PLAN.as_bytes()));
    run.committed_once(row.seq, 1, receipt)
}

#[test]
fn f5_after_a_before_b_rebuilds_from_the_bound_nonce_under_a_new_generation() -> Result<()> {
    let run = Run::new()?;
    // Fresh DB: first submission_seq is 1. Contend on the real lock just beyond A's commit;
    // no B callback or marker write can have taken place. Releasing models the executor's exit.
    let guard = try_submission_exec_lock(&run.path, 1, 1)?.context("fresh exec lock")?;
    assert_eq!(run.submit(PLAN.as_bytes(), no_build)?, processing(1, 1));
    let original = run.preparing(1)?;
    assert!(!run.dir().join("s1-g1.marker.json").exists());
    assert_eq!(run.recover(no_verify, no_build)?, processing(1, 1));
    drop(guard);
    run.wrong_claim_cannot_recover()?;
    assert_eq!(run.preparing(1)?, original);

    let receipt = run.recover(no_verify, |seq, generation, bytes| {
        assert_eq!((seq, generation), (original.seq, 2));
        assert_eq!(run.preparing(2)?.relpath, original.relpath);
        build(seq, generation, bytes)
    })?;
    run.committed_once(original.seq, 2, receipt)
}

#[test]
fn f5_during_b_ignores_marker_next_and_fences_a_valid_late_gen_one_marker() -> Result<()> {
    let run = Run::new()?;
    let mut in_flight = None;
    let cut = run
        .submit(PLAN.as_bytes(), |seq, generation, bytes| {
            let candidate = build(seq, generation, bytes)?;
            let marker = run.marker(seq, generation)?;
            assert_eq!(candidate.result_text, marker.materialized_result);
            assert!(try_submission_exec_lock(&run.path, seq, generation)?.is_none());
            assert_eq!(run.submit(bytes, no_build)?, processing(seq, 1));
            assert_eq!(run.recover(no_verify, no_build)?, processing(seq, 1));
            // The materializer has run, but only a prefix of the temporary marker reached disk.
            let mut next = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(run.dir().join(format!("s{seq}-g{generation}.marker.next")))?;
            next.write_all(b"{\"run_uuid\":")?;
            next.sync_all()?;
            in_flight = Some(marker);
            bail!("cut before marker rename")
        })
        .unwrap_err();
    assert_eq!(cut.to_string(), "cut before marker rename");
    let original = run.preparing(1)?;
    let old = in_flight.context("missing delayed generation-1 marker")?;
    assert!(
        !run.dir()
            .join(format!("s{}-g1.marker.json", old.submission_seq))
            .exists()
    );

    let receipt = run.recover(no_verify, |seq, generation, bytes| {
        assert_eq!((seq, generation), (original.seq, 2));
        assert!(try_submission_exec_lock(&run.path, seq, generation)?.is_none());
        assert_eq!(
            run.recover(no_verify, no_build)?,
            processing(seq, generation)
        );
        let before = run.preparing(2)?;
        let cursor = run.inbox()?.latest_event_seq()?;
        // Deliver the actual complete old tuple/result only AFTER the generation CAS, while
        // the lease is still live and C has not committed. Terminal-state checks alone can't pass.
        let path = write_atomic_marker(&run.path, &old)?;
        let late: MarkerRecord = serde_json::from_reader(File::open(path)?)?;
        for (presented_gen, expected_error) in [(1, "stale_exec_gen"), (2, "marker")] {
            let err = run
                .inbox()?
                .finalize_phase_c(
                    &run.service,
                    run.claim.task_id,
                    run.claim.claim_seq,
                    &run.claim.token,
                    seq,
                    presented_gen,
                    &late,
                    || 125,
                )
                .unwrap_err();
            assert!(err.to_string().contains(expected_error), "{err:#}");
        }
        assert_eq!(run.preparing(2)?, before);
        assert_eq!(run.inbox()?.latest_event_seq()?, cursor);
        build(seq, generation, bytes)
    })?;
    run.committed_once(original.seq, 2, receipt)
}

#[test]
fn f5_foreign_marker_and_damaged_payload_are_not_replayed() -> Result<()> {
    let run = Run::new()?;
    let cut = run
        .submit(PLAN.as_bytes(), |_, _, _| bail!("stop before marker"))
        .unwrap_err();
    assert_eq!(cut.to_string(), "stop before marker");
    let row = run.preparing(1)?;
    // Negative integrity case, not a fifth crash window: neither file is usable evidence.
    let mut foreign = run.marker(row.seq, 1)?;
    foreign.run_uuid = "different run".into();
    write_atomic_marker(&run.path, &foreign)?;
    let name = row
        .relpath
        .strip_prefix("submissions/")
        .context("invalid payload_relpath")?;
    fs::write(run.dir().join(name), b"altered after Phase A")?;
    let err = run.recover(no_verify, no_build).unwrap_err();
    assert!(
        err.to_string().contains("payload digest mismatch"),
        "{err:#}"
    );
    let after = run.row()?;
    assert_eq!(after.state, "preparing");
    assert_eq!(after.digest, row.digest);
    assert!(after.outcome.is_none() && after.candidate_oid.is_none());
    run.check_effects(false)
}

#[test]
fn f5_native_and_builtin_never_bump_generation_to_rerun_phase_b() -> Result<()> {
    for agent in ["codex", "integrator"] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("run.db");
        let project = crate::pipeline::Project {
            workspace_kind: Default::default(),
            shadow_repo: None,
            root: dir.path().into(),
            base: "1".repeat(40),
            branch: Some("refs/heads/main".into()),
        };
        let flow = serde_json::from_value(json!({"nodes":[
            {"id":"code","agent":"codex","instruction":"code"},
            {"id":"test","agent":"integrator","instruction":"test","needs":["code"]}
        ]}))?;
        let mut inbox = Inbox::open(&path)?;
        inbox.submit_pipeline(&flow, "request", Some(&project))?;
        if agent == "integrator" {
            let t = inbox.claim("codex")?.unwrap();
            inbox.finish(
                t.id,
                &t.token.unwrap(),
                &json!({"project":project,"commit":"2".repeat(40)}).to_string(),
            )?;
        }
        let (_, credential) = inbox.issue_service_credential(agent, 100)?;
        let l = inbox
            .claim_service_task_at(&credential, "claim", None, || 101, || Ok(()))?
            .unwrap();
        let interrupted = inbox
            .submit_with_recovery(
                &path,
                &credential,
                l.task_id,
                l.claim_seq,
                &l.token,
                ID,
                OutputFormat::GitWorktree,
                b"payload",
                || 110,
                |_, _, _| bail!("test interruption"),
            )
            .unwrap_err();
        assert_eq!(interrupted.to_string(), "test interruption");
        let err = inbox
            .recover_submission(
                &path,
                &credential,
                ID,
                &l.token,
                || 120,
                no_verify,
                |_, _, _| panic!("native or builtin phase B must not be restarted"),
            )
            .unwrap_err();
        assert!(err.to_string().contains("NativeLineage"), "{err:#}");
        let state: (String, i64) = inbox.conn.query_row(
            "SELECT state, active_exec_gen FROM qiao_submissions",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(state, ("preparing".into(), 1));
    }
    Ok(())
}

#[test]
fn f5_rebuild_persists_a_business_rejection_without_publishing_or_rebuilding_again() -> Result<()> {
    let run = Run::new()?;
    assert!(
        run.submit(PLAN.as_bytes(), |_, _, _| bail!(
            "interrupted before validation"
        ))
        .is_err()
    );
    let original = run.preparing(1)?;
    let receipt = run.inbox()?.recover_submission(
        &run.path,
        &run.service,
        ID,
        &run.claim.token,
        || 120,
        no_verify,
        |seq, generation, bytes| {
            assert_eq!((seq, generation, bytes), (original.seq, 2, PLAN.as_bytes()));
            Ok(Err("policy rejects this plan".into()))
        },
    )?;
    assert_eq!(
        receipt,
        SubmissionResult::Rejected {
            submission_seq: original.seq,
            reason: "policy rejects this plan".into()
        }
    );
    let row = run.row()?;
    assert_eq!((row.state.as_str(), row.generation), ("rejected", 2));
    assert_eq!(
        serde_json::from_str::<SubmissionResult>(
            row.outcome
                .as_deref()
                .context("missing rejection receipt")?
        )?,
        receipt
    );
    assert_eq!(run.submit(PLAN.as_bytes(), no_build)?, receipt);
    assert_eq!(run.recover(no_verify, no_build)?, receipt);
    run.check_effects(false)
}

#[test]
fn f5_after_marker_before_c_verifies_and_finalizes_without_rebuilding() -> Result<()> {
    let run = Run::new()?;
    let writer = Connection::open(&run.path)?;
    let cut = run
        .submit(PLAN.as_bytes(), |seq, generation, bytes| {
            // B is outside SQLite. Allow real marker publication but prevent C from even starting.
            writer.execute_batch("BEGIN IMMEDIATE")?;
            build(seq, generation, bytes)
        })
        .unwrap_err();
    assert_busy(cut);
    writer.execute_batch("ROLLBACK")?;
    let row = run.preparing(1)?;
    let expected = serde_json::to_value(run.marker(row.seq, 1)?)?;
    let final_path = run.dir().join(format!("s{}-g1.marker.json", row.seq));
    let on_disk = fs::read(&final_path)?;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&on_disk)?,
        expected
    );
    assert!(
        !run.dir()
            .join(format!("s{}-g1.marker.next", row.seq))
            .exists()
    );
    let mut verified = false;
    let receipt = run.recover(
        |marker| {
            assert!(try_submission_exec_lock(&run.path, row.seq, 1)?.is_none());
            assert_eq!(serde_json::to_value(marker)?, expected);
            verified = true;
            Ok(true)
        },
        no_build,
    )?;
    assert!(verified);
    assert_eq!(fs::read(final_path)?, on_disk);
    assert!(
        !run.dir()
            .join(format!("s{}-g2.marker.json", row.seq))
            .exists()
    );
    run.committed_once(row.seq, 1, receipt)
}
