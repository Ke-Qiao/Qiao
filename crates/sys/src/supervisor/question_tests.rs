use super::*;

#[tokio::test(start_paused = true)]
async fn long_human_wait_preserves_consumed_wall_time_and_refreshes_idle() {
    let active_before = Duration::from_secs(2);
    let wait = Duration::from_secs(600);
    for (idle, expected, reason) in [
        (None, Duration::from_secs(5), "wall-time limit"),
        (
            Some(Duration::from_secs(3)),
            Duration::from_secs(3),
            "idle limit",
        ),
    ] {
        let tracker = ActivityTracker::new();
        let pending =
            || Ok((active_before..active_before + wait).contains(&tracker.start.elapsed()));
        let err = wait_for_timeout(
            ExecutionTimeouts::new(idle, active_before + Duration::from_secs(5)),
            &tracker,
            Some(&pending),
        )
        .await;
        assert!(err.to_string().contains(reason), "{err}");
        let elapsed = tracker.start.elapsed();
        let desired = active_before + wait + expected;
        assert!(
            elapsed.abs_diff(desired) <= QUESTION_POLL * 2,
            "{elapsed:?} vs {desired:?}"
        );
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::cell::Cell;

    #[tokio::test]
    async fn interactive_answers_on_original_stdin_and_closes_it_at_finish() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let script = r#"
            read -r prompt && test "$prompt" = initial || exit 11
            printf 'question\n'
            read -r answer && test "$answer" = reply || exit 12
            printf 'result\n'
            if read -r extra; then exit 13; fi
            printf 'trailing'
        "#;
        let asked_at = Cell::new(None::<Instant>);
        let mut observed = Vec::new();
        let mut handled = Vec::new();
        let mut handler = |event: Option<&[u8]>| {
            if let Some(line) = event {
                handled.push(line.to_vec());
            }
            let action = match event {
                Some(b"question\n") => {
                    asked_at.set(Some(Instant::now()));
                    InteractiveAction::Continue
                }
                None if asked_at
                    .get()
                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(550)) =>
                {
                    asked_at.set(None);
                    InteractiveAction::SendFollowUp(b"reply\n".to_vec())
                }
                Some(b"result\n") => InteractiveAction::Finish,
                _ => InteractiveAction::Continue,
            };
            Ok(action)
        };
        let outcome = invoke_interactive(
            Command::new("/bin/sh").args(["-c", script]),
            tmp.path(),
            b"initial\n",
            ExecutionTimeouts::new(Some(Duration::from_millis(250)), Duration::from_millis(350)),
            &|| Ok(false),
            None,
            Some(&mut |line| {
                observed.push(line.to_vec());
                Ok(())
            }),
            Some(&|| Ok(asked_at.get().is_some())),
            &mut handler,
        )
        .await?;
        outcome.check_result(Ok(()))?;
        assert_eq!(outcome.stdout, b"question\nresult\ntrailing");
        assert_eq!(
            observed,
            [
                b"question\n".to_vec(),
                b"result\n".to_vec(),
                b"trailing".to_vec()
            ]
        );
        assert_eq!(observed, handled);
        Ok(())
    }

    #[tokio::test]
    async fn stdout_eof_closes_stdin_and_delivers_final_partial_line_once() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut observed = Vec::new();
        let script =
            r#"printf 'partial'; sleep 0.14; exec 1>&-; if read -r extra; then exit 12; fi"#;
        let outcome = invoke_interactive(
            Command::new("/bin/sh").args(["-c", script]),
            tmp.path(),
            b"",
            ExecutionTimeouts::wall_only(Duration::from_secs(2)),
            &|| Ok(false),
            None,
            None,
            None,
            &mut |event| {
                if let Some(line) = event {
                    observed.push(line.to_vec());
                }
                Ok(InteractiveAction::Continue)
            },
        )
        .await?;
        outcome.check_result(Ok(()))?;
        assert_eq!(observed, [b"partial".to_vec()]);
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_while_paused_kills_the_process_group_within_one_second() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let script = "(sleep 0.9; touch survived) & echo waiting; sleep 3";
        let asked_at = Cell::new(None::<Instant>);
        let request_after = Duration::from_millis(400);
        let cancel = || Ok(asked_at.get().is_some_and(|t| t.elapsed() >= request_after));
        let result = collect_with_hooks(
            Command::new("/bin/sh").args(["-c", script]),
            tmp.path(),
            b"",
            ExecutionTimeouts::new(Some(Duration::from_millis(200)), Duration::from_millis(300)),
            &cancel,
            None,
            Some(&mut |_| {
                asked_at.set(Some(Instant::now()));
                Ok(())
            }),
            Some(&|| Ok(asked_at.get().is_some())),
        )
        .await;
        let err = result.err().context("expected cancellation")?;
        assert!(err.to_string().contains("task cancelled"), "{err}");
        assert!(asked_at.get().unwrap().elapsed() - request_after < Duration::from_secs(1));
        tokio::time::sleep(Duration::from_millis(650)).await;
        assert!(!tmp.path().join("survived").exists());
        Ok(())
    }

    #[tokio::test]
    async fn parent_exit_with_open_descendant_pipes_interrupts_a_pending_question() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let script = "(sleep 4) & echo question; echo fixture-error >&2; exit 17";
        let outcome = tokio::time::timeout(
            Duration::from_secs(1),
            invoke_interactive(
                Command::new("/bin/sh").args(["-c", script]),
                tmp.path(),
                b"",
                ExecutionTimeouts::wall_only(Duration::from_secs(3)),
                &|| Ok(false),
                None,
                None,
                Some(&|| Ok(true)),
                &mut |_| Ok(InteractiveAction::Continue),
            ),
        )
        .await??;
        let err = outcome.check_result(Ok(())).unwrap_err().to_string();
        assert!(err.contains("17") && err.contains("fixture-error"), "{err}");
        Ok(())
    }
}
