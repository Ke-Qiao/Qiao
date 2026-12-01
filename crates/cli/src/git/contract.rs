use super::*;
use qiao_core::{Inbox, contract_gate::ContractGate};

/// Freeze the real starting HEAD after upstream merges and before setup or worker edits.
pub(crate) fn contract_input(
    inbox: &Inbox,
    id: i64,
    tree: &Path,
) -> Result<Option<(ContractGate, String)>> {
    inbox
        .contract_gate(id)?
        .map(|gate| {
            Ok((
                gate,
                git(tree, &["rev-parse", "--verify", "HEAD^{commit}"])?,
            ))
        })
        .transpose()
}

pub(crate) fn verify_contract_capture(
    gate: ContractGate,
    inbox: &Inbox,
    id: i64,
    token: &str,
    base: &str,
    change: &Change,
) -> Result<()> {
    gate.verify(inbox, id, token, base, &change.commit, |tree, argv| {
        let log = admin(&change.worktree)?.join(format!(
            "qiao-red-{}.log",
            qiao_protocol::crypto::random_u128()?
        ));
        let mut output = StepLog::create(&log)?;
        let cancel = || inbox.claim_should_stop(id, token);
        let status = run_check_exit(
            &mut output,
            tree,
            "verify_red_check",
            false,
            argv,
            DEFAULT_CHECK_TIMEOUTS,
            &[],
            &cancel,
            None,
        )?;
        status
            .code()
            .with_context(|| format!("Red check terminated by signal; log {}", log.display()))
    })
    .with_context(|| {
        format!(
            "contract capture in retained worktree {}",
            change.worktree.display()
        )
    })
}
