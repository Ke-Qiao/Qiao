import Foundation
import Testing
@testable import QiaoKit

@Suite("Project Coordination Wire & Store (RFC v1.2)")
struct ProjectCoordinationTests {
    @Test func decodesStatusCollisionsQueueAndTicketsFromRustWireJSON() async throws {
        let statusJSON = #"""
        {
          "meta": {
            "project_id": "abcd1234",
            "common_dir": "/tmp/demo/.git",
            "default_approval_policy": "auto_on_clean_replay",
            "max_concurrent_runs": 2,
            "default_ticket_wake_stage": "delivered",
            "default_triage_mode": "auto",
            "created_at_ms": 1733400000000
          },
          "daemon": {
            "state": "running",
            "pid": 4242,
            "started_at": 1733400000,
            "ended_at": null,
            "error": null,
            "log": "/tmp/coord/abcd1234/daemon.log"
          },
          "active_runs": 2,
          "unlanded_runs": 1,
          "pending_tickets": 1,
          "open_collisions": 1,
          "high_collisions": 1,
          "queue_depth": 2,
          "runs": [
            {
              "run_uuid": "run-aaa",
              "source_ticket_id": null,
              "db_path": "/tmp/a/run.sqlite",
              "project_root": "/tmp/demo",
              "base_oid": "1111111",
              "target_ref": "refs/heads/main",
              "request_summary": "Add delivery queue",
              "relation_mode": "independent",
              "alternative_group": null,
              "run_status": "running",
              "candidate_task_id": null,
              "candidate_oid": null,
              "candidate_revision": null,
              "last_observed_ms": 1733400001000,
              "created_at_ms": 1733400000000
            }
          ]
        }
        """#
        let status = try JSONDecoder().decode(CoordStatusResponseWire.self, from: Data(statusJSON.utf8))
        #expect(status.meta.defaultApprovalPolicy == .autoOnCleanReplay)
        #expect(status.daemon.state == "running")
        #expect(status.daemon.pid == 4242)
        #expect(status.activeRuns == 2)
        #expect(status.runs.count == 1)

        let collisionsJSON = #"""
        {
          "project_id": "abcd1234",
          "checked_at": "2026-12-05T07:00:00Z",
          "collisions": [
            {
              "collision_id": "col-high",
              "scope": "cross_run",
              "detection_level": "l4_merge_tree",
              "severity": "high",
              "state": "open",
              "path": "src/shared.rs",
              "symbol": null,
              "participants": [
                {
                  "run_uuid": "run-aaa",
                  "task_id": 1,
                  "attempt": 1,
                  "agent": "codex",
                  "status": "claimed",
                  "touch": "dirty",
                  "base_hunks": [{"start": 10, "len": 4}]
                },
                {
                  "run_uuid": "run-bbb",
                  "task_id": 2,
                  "attempt": 1,
                  "agent": "claude",
                  "status": "completed",
                  "touch": "committed",
                  "base_hunks": [{"start": 11, "len": 2}]
                }
              ],
              "merge_tree_conflict": true,
              "first_seen_ms": 1733400001000,
              "updated_at_ms": 1733400002000
            },
            {
              "collision_id": "col-intentional",
              "scope": "cross_run",
              "detection_level": "l1_path",
              "severity": "medium",
              "state": "intentional",
              "path": "src/lib.rs",
              "symbol": null,
              "participants": [],
              "merge_tree_conflict": false,
              "first_seen_ms": 1733400001000,
              "updated_at_ms": 1733400002000
            }
          ],
          "scanned_runs": ["run-aaa", "run-bbb"],
          "unreadable_runs": []
        }
        """#
        let collisions = try JSONDecoder().decode(CoordCollisionsResponseWire.self, from: Data(collisionsJSON.utf8))
        #expect(collisions.collisions.count == 2)
        #expect(collisions.collisions[0].detectionLevel == .l4MergeTree)
        #expect(collisions.collisions[0].mergeTreeConflict)
        #expect(collisions.collisions[0].participants[0].baseHunks == [BaseHunkWire(start: 10, len: 4)])

        let queueJSON = #"""
        {
          "project_id": "abcd1234",
          "target_ref": "refs/heads/main",
          "entries": [
            {
              "entry_id": 1,
              "target_ref": "refs/heads/main",
              "position": 1,
              "run_uuid": "run-aaa",
              "source_task_id": 3,
              "source_commit_oid": "aaaaaaa1111111",
              "source_review_revision": 2,
              "delivery_mode": "ff-only",
              "squash_message": null,
              "approval_policy": "auto_on_clean_replay",
              "approved_to_queue_at_ms": 1733400005000,
              "state": "needs_reapproval",
              "active_attempt": 1,
              "paused": false,
              "last_error": null,
              "attempts": [
                {
                  "entry_id": 1,
                  "attempt": 1,
                  "expected_target_oid": "bbbbbbb2222222",
                  "worktree_path": "/tmp/wt/entry-1",
                  "pinned_ref": "refs/qiao/coord/queue/1/1",
                  "replay_kind": "manual_mediated",
                  "candidate_oid": "ccccccc3333333",
                  "resolver_agent": null,
                  "conflicted_paths": ["src/shared.rs"],
                  "remerge_diff_excerpt": "diff --git a/src/shared.rs b/src/shared.rs",
                  "remerge_diff_truncated": false,
                  "check_status": "passed",
                  "check_log_path": "/tmp/wt/entry-1/check.log",
                  "reapproved_at_ms": null,
                  "started_at_ms": 1733400005000,
                  "ended_at_ms": 1733400008000
                }
              ],
              "created_at_ms": 1733400005000,
              "updated_at_ms": 1733400008000
            },
            {
              "entry_id": 2,
              "target_ref": "refs/heads/main",
              "position": 2,
              "run_uuid": "run-bbb",
              "source_task_id": 4,
              "source_commit_oid": "ddddddd4444444",
              "source_review_revision": 1,
              "delivery_mode": "ff-only",
              "squash_message": null,
              "approval_policy": "manual_reapprove",
              "approved_to_queue_at_ms": 1733400006000,
              "state": "delivered",
              "active_attempt": 1,
              "paused": false,
              "last_error": null,
              "attempts": [],
              "created_at_ms": 1733400006000,
              "updated_at_ms": 1733400009000
            }
          ],
          "daemon": {
            "state": "running",
            "pid": 4242,
            "started_at": 1733400000,
            "ended_at": null,
            "error": null,
            "log": "/tmp/coord/abcd1234/daemon.log"
          }
        }
        """#
        let queue = try JSONDecoder().decode(CoordQueueResponseWire.self, from: Data(queueJSON.utf8))
        #expect(queue.entries.count == 2)
        #expect(queue.entries[0].shortTargetBranch == "main")
        #expect(queue.entries[0].state == .needsReapproval)
        #expect(queue.entries[0].attempts[0].replayKind == .manualMediated)

        let ticketsJSON = #"""
        {
          "tickets": [
            {
              "ticket_id": 7,
              "title": "Follow-up refactor",
              "request": "Refactor shared helper",
              "target_ref": "refs/heads/main",
              "explicit_expected_paths": ["src/shared.rs"],
              "predicted_expected_paths": [],
              "priority": "normal",
              "state": "queued_waiting",
              "bound_run_uuid": null,
              "deps": [
                {
                  "ticket_id": 7,
                  "depends_on_kind": "run",
                  "depends_on_id": "run-aaa",
                  "dep_reason": "conflict_wait",
                  "trigger_stage": "delivered",
                  "state": "pending",
                  "resolved_oid": null,
                  "created_at_ms": 1733400006000,
                  "resolved_at_ms": null
                }
              ],
              "created_at_ms": 1733400006000,
              "updated_at_ms": 1733400006000
            }
          ]
        }
        """#
        let ticketList = try JSONDecoder().decode(TicketListResponseWire.self, from: Data(ticketsJSON.utf8))
        #expect(ticketList.tickets.count == 1)
        #expect(ticketList.tickets[0].state == .queuedWaiting)
        #expect(ticketList.tickets[0].deps[0].dependsOnID == "run-aaa")

        await MainActor.run {
            let coordStore = ProjectCoordinationStore()
            let key = ProjectCoordinationStore.projectKey(for: "/tmp/demo/")
            coordStore.statusByProject[key] = status
            coordStore.collisionsByProject[key] = collisions
            coordStore.queueByProject[key] = queue
            coordStore.ticketsByProject[key] = ticketList.tickets

            #expect(coordStore.openCollisions(for: "/tmp/demo").count == 1)
            #expect(coordStore.highCollisionCount(for: "/tmp/demo") == 1)
            #expect(coordStore.activeQueueEntries(for: "/tmp/demo").count == 1)
            #expect(coordStore.hasVisibleBadge(for: "/tmp/demo"))
            #expect(!coordStore.hasVisibleBadge(for: "/tmp/other"))
        }
    }

    @Test func decodesPhase2BriefTicketSubmitAndExpandScopeWireJSON() throws {
        let briefJSON = #"""
        {
          "project_id": "abcd1234",
          "common_dir": "/tmp/demo/.git",
          "head_oid": "1234567890abcdef",
          "head_branch": "refs/heads/main",
          "active_runs": [
            {
              "run_uuid": "run-1",
              "request_summary": "Add auth middleware",
              "run_status": "running",
              "relation_mode": "alternative",
              "target_ref": "refs/heads/main",
              "expected_paths": ["src/auth.rs"],
              "observed_paths": ["src/auth.rs"],
              "locked_contracts": ["tests/contract/auth.rs"]
            }
          ],
          "unlanded_runs": [],
          "pending_tickets": [
            {
              "ticket_id": 9,
              "title": "Follow-up logging",
              "state": "needs_triage",
              "priority": "urgent",
              "expected_paths": ["src/auth.rs"],
              "waiting_on": []
            }
          ],
          "landed_contracts": [],
          "open_collisions": 1,
          "markdown": "# Project Board",
          "truncated": false
        }
        """#
        let brief = try JSONDecoder().decode(CoordBriefResponseWire.self, from: Data(briefJSON.utf8))
        #expect(brief.activeRuns.count == 1)
        #expect(brief.activeRuns[0].relationMode == .alternative)
        #expect(brief.pendingTickets[0].state == .needsTriage)

        let submitJSON = #"""
        {
          "dry_run": true,
          "decision": "hold_for_triage",
          "triage_tier": "ai",
          "evidence": {"ai_rationale": "overlap"},
          "ticket": null,
          "dispatched_run_uuid": null,
          "dispatched_db_path": null
        }
        """#
        let sub = try JSONDecoder().decode(TicketSubmitResponseWire.self, from: Data(submitJSON.utf8))
        #expect(sub.dryRun)
        #expect(sub.decision == .holdForTriage)
        #expect(sub.triageTier == .ai)

        let expandJSON = #"""
        {
          "task_id": 2,
          "allowed_paths": ["src/allowed.txt"],
          "expanded_paths": ["src/extra.txt"],
          "commit": "abcdef123456",
          "status": "completed"
        }
        """#
        let expanded = try JSONDecoder().decode(CoordExpandScopeResponseWire.self, from: Data(expandJSON.utf8))
        #expect(expanded.taskID == 2)
        #expect(expanded.expandedPaths == ["src/extra.txt"])
        #expect(expanded.status == "completed")
    }

    @Test func decodesPhase3PreviewVerifyRunDepsAndCoordRequestsWireJSON() throws {
        let previewJSON = #"""
        {
          "project_id": "abcd1234",
          "target_ref": "refs/heads/main",
          "target_tip_oid": "1111111111111111",
          "merge_status": "clean",
          "merged_tree_oid": "2222222222222222",
          "conflicted_paths": [],
          "inputs": [
            {"run_uuid": "run-a", "tree_oid": "aaaa", "is_final": true},
            {"run_uuid": "run-b", "tree_oid": "bbbb", "is_final": true}
          ],
          "verify_status": "failed",
          "verify_log_path": "/tmp/coord/preview/verify-1234.log",
          "verify_error": "check failed (exit status: 1)"
        }
        """#
        let preview = try JSONDecoder().decode(CoordPreviewResponseWire.self, from: Data(previewJSON.utf8))
        #expect(preview.mergeStatus == "clean")
        #expect(preview.verifyStatus == "failed")
        #expect(preview.verifyLogPath == "/tmp/coord/preview/verify-1234.log")
        #expect(preview.inputs.count == 2)

        let depJSON = #"""
        {
          "child_run_uuid": "run-child",
          "parent_run_uuid": "run-parent",
          "dep_mode": "candidate_sha",
          "pinned_parent_oid": "aaaa1111",
          "stale": true,
          "created_at_ms": 1733400001000
        }
        """#
        let dep = try JSONDecoder().decode(CoordRunDepWire.self, from: Data(depJSON.utf8))
        #expect(dep.stale)
        #expect(dep.depMode == "candidate_sha")
        #expect(dep.pinnedParentOID == "aaaa1111")

        let reqJSON = #"""
        {
          "request_id": "req-1234567890ab",
          "collision_id": "col-high",
          "target_run_uuid": "run-mcp",
          "target_task_id": 5,
          "target_attempt": 1,
          "delivery_mode": "mcp_structured",
          "request_kind": "avoid_path",
          "payload": {"path": "src/lib.rs"},
          "status": "pending",
          "response": null,
          "created_at_ms": 1733400002000,
          "expires_at_ms": 1733400062000,
          "updated_at_ms": 1733400002000
        }
        """#
        let req = try JSONDecoder().decode(CoordRequestRecordWire.self, from: Data(reqJSON.utf8))
        #expect(req.deliveryMode == .mcpStructured)
        #expect(req.status == .pending)
        #expect(req.targetTaskID == 5)
    }

    @Test func decodesPhase4LeasesAndSemanticReviewWireJSON() throws {
        let leaseJSON = #"""
        {
          "resource_key": "migration:coord-db",
          "holder_run_uuid": "run-lease-1",
          "holder_task_id": 2,
          "holder_attempt": 1,
          "fence_token": 3,
          "state": "released_unlanded",
          "expires_at_ms": null,
          "associated_globs": ["migrations/**"],
          "updated_at_ms": 1733400009000
        }
        """#
        let lease = try JSONDecoder().decode(CoordLeaseRecordWire.self, from: Data(leaseJSON.utf8))
        #expect(lease.resourceKey == "migration:coord-db")
        #expect(lease.fenceToken == 3)
        #expect(lease.state == .releasedUnlanded)

        let semanticJSON = #"""
        {
          "project_id": "abcd1234",
          "target_ref": "refs/heads/main",
          "target_tip_oid": "1111111111111111",
          "runs": ["run-a", "run-b"],
          "reviewer_agent": "claude",
          "verdict": "request_changes",
          "summary": "Unit mismatch between timeout producer and consumer",
          "findings": [
            {
              "severity": "critical",
              "title": "Timeout ms vs secs mismatch",
              "detail": "Run A returns 30000 ms while Run B passes it into Duration::from_secs",
              "files": ["timeout.txt", "caller.txt"],
              "runs": ["run-a", "run-b"]
            }
          ],
          "collision_id": "l4_semantic:1234567890abcdef"
        }
        """#
        let semantic = try JSONDecoder().decode(CoordSemanticReviewResponseWire.self, from: Data(semanticJSON.utf8))
        #expect(semantic.verdict == "request_changes")
        #expect(semantic.findings.count == 1)
        #expect(semantic.findings[0].severity == "critical")
        #expect(semantic.collisionID == "l4_semantic:1234567890abcdef")
    }
}
