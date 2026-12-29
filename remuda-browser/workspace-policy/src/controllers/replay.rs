//! Observe commands accepted by the real policy, before adapter effects.
use super::*;
use serde::Deserialize;
use std::cell::RefCell;

#[derive(Debug)]
struct Decision {
    source: std::sync::Arc<[u8]>,
    event: String,
    command: String,
    state: String,
}

thread_local! {
    static TRACE: RefCell<Option<Vec<Decision>>> = const { RefCell::new(None) };
}

pub(super) fn record(source: &std::sync::Arc<[u8]>, event: &str, command: &str, state: &str) {
    TRACE.with_borrow_mut(|trace| {
        if let Some(trace) = trace {
            trace.push(Decision {
                source: source.clone(),
                event: event.into(),
                command: command.into(),
                state: state.into(),
            });
        }
    });
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    version: u8,
    id: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(tag = "event", deny_unknown_fields)]
enum Step {
    #[serde(rename = "notification.open")]
    Open { compact: bool, expect: Expect },
    #[serde(rename = "thread.ready")]
    Ready { expect: Expect },
    #[serde(rename = "message.loaded")]
    Loaded { can_reply: bool, expect: Expect },
    #[serde(rename = "review.begin")]
    Begin { wide: bool, expect: Expect },
    #[serde(rename = "review.ready")]
    Document { expect: Expect },
    #[serde(rename = "review.late_ready")]
    Late {},
    #[serde(rename = "review.closed")]
    Close(Exit),
    #[serde(rename = "review.failed")]
    Fail(Exit),
    #[serde(rename = "review.cancelled")]
    Cancel(Exit),
    #[serde(rename = "message.back")]
    Back { expect: Expect },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exit {
    expect: Expect,
    parent: Expect,
    focus_draft: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expect {
    command: String,
    state: String,
}

fn replay(source: &[u8], case: &Scenario) {
    assert_eq!(case.version, 1);
    assert!(!case.steps.is_empty() && !case.id.is_empty());
    let file = TestPolicyFile::new("replay");
    std::fs::write(&file.0, source).unwrap();
    let policy = Policy::new(Some(file.0.clone()));
    assert_eq!(policy.source().as_deref(), Some(source));
    let mut route = None;
    let mut review = None;
    let mut finished: Option<ReviewPresentation> = None;
    for (index, step) in case.steps.iter().enumerate() {
        let at = format!("{} step {}", case.id, index + 1);
        TRACE.set(Some(Vec::new()));
        let mut parent = None;
        let expected = match step {
            Step::Open { compact, expect } => {
                assert!(route.is_none(), "{at}: already open");
                route = Some(policy.notification(*compact, &policy));
                expect
            }
            Step::Ready { expect } => {
                route.as_ref().expect(&at).thread_ready();
                expect
            }
            Step::Loaded { can_reply, expect } => {
                route.as_ref().expect(&at).focus_draft(*can_reply);
                expect
            }
            Step::Begin { wide, expect } => {
                assert!(review.is_none(), "{at}: review already active");
                let link = route.as_mut().expect(&at).review_for_link().expect(&at);
                finished = None;
                match link.start(*wide) {
                    ReviewStart::Read(plan) => review = Some(plan),
                    ReviewStart::Native => (),
                    _ => panic!("{at}: expected read or native"),
                }
                expect
            }
            Step::Document { expect } => {
                let layout = review.as_ref().expect(&at).ready();
                assert_eq!(
                    layout == ReviewLayout::FocusDocument,
                    expect.command == "review.focus_document",
                    "{at}"
                );
                expect
            }
            Step::Close(exit) | Step::Fail(exit) | Step::Cancel(exit) => {
                let reason = match step {
                    Step::Close(_) => ReviewExit::Closed,
                    Step::Fail(_) => ReviewExit::Failed,
                    _ => ReviewExit::Cancelled,
                };
                let plan = review.take().expect(&at);
                assert_eq!(plan.resume_draft(reason), exit.focus_draft, "{at}");
                finished = Some(plan);
                parent = Some(&exit.parent);
                &exit.expect
            }
            Step::Late {} => {
                let layout = finished.as_ref().expect(&at).ready();
                assert_eq!(layout, ReviewLayout::AlongsideConversation, "{at}");
                assert!(TRACE.take().unwrap().is_empty(), "{at}: stale decision");
                continue;
            }
            Step::Back { expect } => {
                route.take().expect(&at).back_to_list();
                expect
            }
        };
        let decisions = TRACE.take().unwrap();
        assert_eq!(decisions.len(), 1 + usize::from(parent.is_some()), "{at}");
        for (actual, expected) in decisions
            .iter()
            .zip(std::iter::once(expected).chain(parent))
        {
            assert!(
                actual.source.as_ref() == source,
                "{at}: unexpected fallback"
            );
            assert_eq!(
                actual.command, expected.command,
                "{at} {} actual vs expected",
                actual.event
            );
            assert_eq!(actual.state, expected.state, "{at} {}", actual.event);
        }
    }
}

const CASE: &str = include_str!("scenarios/notification-back.json");

#[test]
fn replay_workspace_without_effects() {
    for command in ["wait", "focus_draft"] {
        let script = with_rules(&format!(
            r#"transitions.loading["message.loaded"] = move("reading", "{command}")"#
        ));
        let case = serde_json::from_str(&CASE.replace("wait", command)).unwrap();
        replay(script.as_bytes(), &case);
    }
    let flow = Flow::new(BUNDLED.as_bytes().to_vec());
    assert!(flow
        .step("notification.open", "compact", false, &["open_thread"])
        .is_some());
    assert!(flow
        .step("thread.ready", "ready", true, &["load_message"])
        .is_some());
    assert!(flow
        .step("message.loaded", "can_reply", true, &["wait"])
        .is_some());
    assert!(flow
        .step("message.back", "back", true, &["restore_origin"])
        .is_some());
    assert!(flow
        .step(
            "message.loaded",
            "can_reply",
            true,
            &["wait", "focus_draft"]
        )
        .is_none());
}

#[test]
#[should_panic(expected = "notification-back step 3 message.loaded actual vs expected")]
fn wrong_expectation_does_not_change_the_decision() {
    replay(
        BUNDLED.as_bytes(),
        &serde_json::from_str(&CASE.replace("wait", "focus_draft")).unwrap(),
    );
}

#[test]
fn disk_and_embedded_workspaces_match() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/controllers");
    assert_eq!(bundle::external(&dir).unwrap(), BUNDLED);
    replay(BUNDLED.as_bytes(), &serde_json::from_str(CASE).unwrap());
}

#[test]
#[ignore = "tools/replay supplies the external source directory and scenario"]
fn external_workspace() {
    use sha2::{Digest, Sha256};
    let dir = PathBuf::from(std::env::var_os("REMUDA_REPLAY_DIR").unwrap());
    let path = PathBuf::from(std::env::var_os("REMUDA_REPLAY_CASE").unwrap());
    let case: Scenario = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let source = bundle::external(&dir).unwrap();
    println!("external {:x} {}", Sha256::digest(&source), case.id);
    replay(source.as_bytes(), &case);
    println!("REPLAY_OK {}", case.steps.len());
}

#[test]
fn review_round_trip_and_interrupted_reads() {
    let normal = include_str!("scenarios/review-return.json");
    let cancelled = include_str!("scenarios/review-cancel.json");
    let failed = cancelled.replace("review.cancelled", "review.failed");
    for json in [normal, cancelled, &failed] {
        replay(BUNDLED.as_bytes(), &serde_json::from_str(json).unwrap());
    }
}

#[test]
fn narrow_direct_review_runs_the_same_lifecycle() {
    let modern = with_rules("");
    for source in [BUNDLED, modern.as_str()] {
        let ReviewStart::Read(review) = ReviewScript::new(source.as_bytes().to_vec()).start(false)
        else {
            panic!("expected the shared review to open in a narrow window");
        };
        assert_eq!(review.ready(), ReviewLayout::FocusDocument);
        TRACE.set(Some(Vec::new()));
        // A manually opened review has no parent controller to resume.
        for _ in 0..2 {
            assert!(review.return_controller(ReviewExit::Closed).is_none());
            assert!(!review.resume_draft(ReviewExit::Closed));
        }
        let decisions = TRACE.take().unwrap();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].command, "review.restore_origin");
    }
}

#[test]
fn reply_eligibility_remains_a_native_constraint() {
    let script =
        with_rules(r#"transitions.loading["message.loaded"] = move("reading", "focus_draft")"#);
    let file = TestPolicyFile::new("eligibility");
    std::fs::write(&file.0, script).unwrap();
    let policy = Policy::new(Some(file.0.clone()));
    let route = policy.notification(false, &policy);
    assert!(route.thread_ready());
    TRACE.set(Some(Vec::new()));
    assert!(!route.focus_draft(false));
    let decisions = TRACE.take().unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].command, "focus_draft");
}

#[test]
#[should_panic(expected = "notification-back step 1: unexpected fallback")]
fn fallback_cannot_pass_for_the_edited_controller() {
    let broken = format!("{BUNDLED}\ninvalid lua");
    replay(broken.as_bytes(), &serde_json::from_str(CASE).unwrap());
}

#[test]
fn duplicate_close_cannot_return_to_the_parent_twice() {
    let policy = Policy::bundled();
    let mut route = policy.notification(false, &policy);
    assert!(route.thread_ready());
    assert!(!route.focus_draft(true));
    let ReviewStart::Read(plan) = route.review_for_link().unwrap().start(true) else {
        panic!("missing read")
    };
    let duplicate = plan.clone();
    assert_eq!(plan.ready(), ReviewLayout::FocusDocument);
    TRACE.set(Some(Vec::new()));
    assert!(!plan.resume_draft(ReviewExit::Closed));
    assert!(!duplicate.resume_draft(ReviewExit::Closed));
    let decisions = TRACE.take().unwrap();
    assert_eq!(
        decisions
            .iter()
            .map(|d| d.event.as_str())
            .collect::<Vec<_>>(),
        ["review.closed", "review.returned"]
    );
}

#[test]
fn directory_edits_affect_new_decisions_and_preserve_the_open_route() {
    use std::fs;
    let dir = TestPolicyFile::new("workspace-dir");
    fs::create_dir(&dir.0).unwrap();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/controllers");
    for entry in fs::read_dir(source).unwrap() {
        let file = entry.unwrap().path();
        if file.extension().is_some_and(|ext| ext == "lua") {
            fs::copy(&file, dir.0.join(file.file_name().unwrap())).unwrap();
        }
    }
    let policy = Policy(PolicySource::Directory(dir.0.clone()));
    let open = || {
        let route = policy.notification(false, &policy);
        assert!(route.thread_ready());
        route.loaded(false, None);
        route
    };
    let original = open();
    let edit = |name: &str, from: &str, to: &str| {
        let path = dir.0.join(name);
        fs::write(&path, fs::read_to_string(&path).unwrap().replace(from, to)).unwrap();
    };
    edit("conversation.lua", "restore_origin", "show_list");
    edit(
        "workspace.lua",
        "tree_indent_px = 12",
        "tree_indent_px = 17",
    );
    assert_eq!(policy.layout_hints(false).tree_indent_px, Some(17));
    assert!(!original.back_to_list());
    assert!(open().back_to_list());

    let file = dir.0.join("session.lua");
    fs::write(&file, vec![b' '; MAX_SOURCE_BYTES as usize]).unwrap();
    assert!(bundle::external(&dir.0).is_err());
    fs::remove_file(file).unwrap();
    assert_eq!(policy.source().unwrap(), BUNDLED.as_bytes());
    fs::remove_dir_all(&dir.0).unwrap();
}
