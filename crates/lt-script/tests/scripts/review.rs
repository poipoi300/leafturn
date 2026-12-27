//! Reviews recorded against the exact text a person was shown, and scripts
//! leaving the registry.

use std::collections::BTreeSet;

use lt_script::{
    Call, CancelToken, Grant, Outcome, Refusal, ReviewError, Script, ScriptHost, Trigger,
};

use crate::common::snapshot;

const SAY: &str = "-- @grant message\nnv.ShowMessage('x')\n";

fn grants(grants: &[Grant]) -> BTreeSet<Grant> {
    grants.iter().copied().collect()
}

#[test]
fn an_exact_review_approves_only_the_text_that_was_shown() {
    let mut host = ScriptHost::default();
    let shown = Script::new("Say", SAY).unwrap();
    let digest = shown.digest();
    host.insert(Script::new("Say", "-- @grant message\nnv.ShowMessage('y')\n").unwrap());
    assert_eq!(
        host.approve_exact("Say", digest, grants(&[Grant::Message])),
        Err(ReviewError::Stale),
        "the file changed after it was shown",
    );
    assert_eq!(host.gate("Say"), Some(Err(Refusal::Unreviewed)));
    host.insert(shown);
    assert_eq!(
        host.approve_exact("Say", digest, grants(&[Grant::Command])),
        Err(ReviewError::Undeclared(lt_script::UndeclaredGrant(
            Grant::Command
        ))),
    );
    assert_eq!(
        host.approve_exact("Missing", digest, BTreeSet::new()),
        Err(ReviewError::Unknown("Missing".to_owned())),
    );
    host.approve_exact("Say", digest, grants(&[Grant::Message]))
        .unwrap();
    assert_eq!(host.gate("Say"), Some(Ok(&grants(&[Grant::Message]))));
    assert_eq!(
        ReviewError::Stale.to_string(),
        "the script changed after it was shown; review it again"
    );
}

#[test]
fn a_removed_script_is_gone_with_its_review() {
    let mut host = ScriptHost::default();
    host.insert(Script::new("Say", SAY).unwrap());
    host.approve("Say", grants(&[Grant::Message])).unwrap();
    assert_eq!(host.script("Say").map(Script::source), Some(SAY));
    assert!(host.remove("Say"));
    assert!(!host.remove("Say"));
    assert_eq!(host.gate("Say"), None);
    assert!(host.script("Say").is_none());
    // Coming back does not bring the review back.
    host.insert(Script::new("Say", SAY).unwrap());
    assert_eq!(host.gate("Say"), Some(Err(Refusal::Unreviewed)));
}

#[test]
fn removing_a_script_mid_dispatch_refuses_its_commit() {
    let mut host = ScriptHost::default();
    host.insert(Script::new("Say", SAY).unwrap());
    host.approve("Say", grants(&[Grant::Message])).unwrap();
    let mut dispatch = host.begin(
        Call::new(Trigger::Command("Say".to_owned())),
        CancelToken::new(),
    );
    let ready = dispatch.next(&host).unwrap().unwrap();
    let executed = ready.run(snapshot());
    assert!(host.remove("Say"));
    assert!(matches!(dispatch.finish(&host, executed), Ok(None)));
    assert_eq!(
        dispatch.take_runs().last().map(|run| run.outcome.clone()),
        Some(Outcome::Refused(Refusal::Unreviewed)),
    );
}
