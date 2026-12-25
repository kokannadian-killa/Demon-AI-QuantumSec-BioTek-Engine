//! Independent QA review of the consent-binding fix (`qsec/consent-binding-fix`
//! @ 63160ade). Synthetic data only; every real spawn targets a per-test temp
//! dir.
//!
//! Brought over from the QA review branch `qa/consent-binding-fix-review`
//! (d6a8e4d9) and extended for `lqca4/consent-binding-fix`.
//!
//! - `guard_*` tests assert safe behaviour the fix claims; they must keep
//!   passing.
//! - The review's `finding_*` tests that documented gaps now closed by this
//!   branch (cloned-token replay, no expiry, partial spawn failure leaving
//!   the token live, PATH not bound, control chars on the card) are flipped
//!   into `guard_*` tests asserting the fixed behaviour.
//! - `open_finding_*` tests still document gaps left open on purpose (see
//!   the PR description); they pass today and fail when the gap is closed.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lillith_quantumsec::consent::ConsentLog;
use lillith_quantumsec::lockdown::{
    execute_with_token, render_argv, ConsentToken, LockdownError, LockdownProposal,
    CONSENT_TOKEN_TTL_SECS,
};
use lillith_quantumsec::teams;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn tempdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "qa-consent-fix-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn approve(dir: &Path, p: &LockdownProposal) -> ConsentToken {
    ConsentLog::open_in(dir.join("consent"))
        .unwrap()
        .approve(p)
        .unwrap()
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|w| w.to_string()).collect()
}

/// A script that appends one line to `counter` each time it runs.
fn counter_script(dir: &Path) -> (PathBuf, PathBuf) {
    let counter = dir.join("counter");
    let script = dir.join("qa-count.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho ran >> '{}'\n", counter.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (script, counter)
}

fn runs(counter: &Path) -> usize {
    std::fs::read_to_string(counter)
        .map(|t| t.lines().count())
        .unwrap_or(0)
}

// ------------------------------------------------------------ guards

/// Every field the executor uses (argv, commands, both flags) and every field
/// shown (summary, id, time) changes the binding, and a token for the original
/// is refused for each mutation without being consumed.
#[test]
fn guard_every_mutation_after_approval_is_refused() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("mut");
    let mut base = LockdownProposal::from_argv("QA", vec![s(&["true"]), s(&["echo", "a b"])]);
    base.proposal_only = true; // nothing spawns even if accepted
    let mut tok = approve(&dir, &base);

    let mut muts: Vec<(&str, LockdownProposal)> = Vec::new();
    let mut m = base.clone();
    m.argv[1][1] = "a c".into();
    muts.push(("argv only", m));
    let mut m = base.clone();
    m.argv[1][1] = "a c".into();
    m.commands[1] = render_argv(&m.argv[1]);
    muts.push(("argv + matching display", m));
    let mut m = base.clone();
    m.argv.clear();
    muts.push(("argv dropped -> legacy sh -c", m));
    let mut m = base.clone();
    m.proposal_only = false;
    muts.push(("proposal_only flipped", m));
    let mut m = base.clone();
    m.local_simulation = true;
    muts.push(("local_simulation flipped", m));
    let mut m = base.clone();
    m.proposed_unix += 1;
    muts.push(("proposed_unix", m));
    let mut m = base.clone();
    m.summary.push(' ');
    muts.push(("summary", m));
    let mut m = base.clone();
    m.commands.push("true".into());
    m.argv.push(s(&["true"]));
    muts.push(("extra step", m));

    for (what, m) in &muts {
        assert_ne!(m.binding_digest(), base.binding_digest(), "{what}");
        assert!(!tok.matches(m), "{what}");
        assert_eq!(
            execute_with_token(m, &mut tok),
            Err(LockdownError::ConsentRequired),
            "{what}"
        );
        assert!(!tok.is_consumed(), "{what}");
    }
    assert_eq!(execute_with_token(&base, &mut tok), Ok(Vec::new()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Same content, different id (or the token's public `proposal_id` rewritten
/// to the other id): refused, because the id is inside the binding digest.
#[test]
fn guard_swapped_id_is_refused() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("id");
    let mut a = LockdownProposal::new("QA", vec!["true".into()]);
    a.proposal_only = true;
    let mut b = a.clone();
    b.id = LockdownProposal::new("x", vec![]).id;
    let mut tok = approve(&dir, &a);
    assert_eq!(
        execute_with_token(&b, &mut tok),
        Err(LockdownError::ConsentRequired)
    );
    assert_eq!(tok.proposal_id(), a.id); // id is private; read-only
    assert!(!tok.matches(&b));
    assert_eq!(
        execute_with_token(&b, &mut tok),
        Err(LockdownError::ConsentRequired)
    );
    assert!(!tok.is_consumed());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Length-prefixed fields: moving bytes between adjacent commands, args, or
/// steps changes the digest (no ambiguous concatenation).
#[test]
fn guard_binding_encoding_is_unambiguous() {
    let mk = |argv: Vec<Vec<String>>| {
        let mut p = LockdownProposal::from_argv("QA", argv);
        p.id = "fixed".into();
        p.proposed_unix = 1;
        p
    };
    let d1 = mk(vec![s(&["ab", "c"])]).binding_digest();
    let d2 = mk(vec![s(&["a", "bc"])]).binding_digest();
    let d3 = mk(vec![s(&["ab"]), s(&["c"])]).binding_digest();
    let d4 = mk(vec![s(&["abc"])]).binding_digest();
    assert!(d1 != d2 && d1 != d3 && d2 != d3 && d3 != d4 && d1 != d4);
    let mut l1 = LockdownProposal::new("QA", s(&["ab", "c"]));
    let mut l2 = LockdownProposal::new("QA", s(&["a", "bc"]));
    l1.id = "fixed".into();
    l2.id = "fixed".into();
    l2.proposed_unix = l1.proposed_unix;
    assert_ne!(l1.binding_digest(), l2.binding_digest());
    // Digest is deterministic and 256-bit hex.
    assert_eq!(d1, mk(vec![s(&["ab", "c"])]).binding_digest());
    assert_eq!(d1.len(), 64);
}

/// A consumed token is refused on the second call (in-place replay).
#[test]
fn guard_in_place_replay_is_refused() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("replay");
    let mut p = LockdownProposal::new("QA", vec!["true".into()]);
    p.proposal_only = true;
    let mut tok = approve(&dir, &p);
    assert_eq!(execute_with_token(&p, &mut tok), Ok(Vec::new()));
    assert_eq!(
        execute_with_token(&p, &mut tok),
        Err(LockdownError::TokenConsumed)
    );
    assert!(!tok.matches(&p));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Argv proposals never use a shell: metacharacters in an operand stay one
/// literal argument at execution (checked by a real, temp-only spawn).
#[test]
fn guard_argv_metacharacters_are_literal_at_execution() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("argv");
    let evil = dir.join("x; touch PWNED; $(touch PWNED2) `touch PWNED3`");
    let mut p = LockdownProposal::from_argv(
        "QA argv",
        vec![vec!["touch".into(), evil.display().to_string()]],
    );
    p.proposal_only = false;
    let mut tok = approve(&dir, &p);
    let outs = execute_with_token(&p, &mut tok).unwrap();
    assert!(outs[0].status.success());
    assert!(evil.exists(), "literal file name created");
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(!names.iter().any(|n| n.starts_with("PWNED")), "{names:?}");
    assert!(!Path::new("PWNED").exists() && !Path::new("PWNED2").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A legacy LOCAL SIMULATION string line with shell metacharacters is refused
/// before any spawn; a catalog line with metacharacters is only echoed.
#[test]
fn guard_legacy_sim_metachar_line_never_reaches_shell() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("sim");
    let marker = dir.join("SIM_RAN");
    let line = format!("echo 'ok' ; touch '{}'", marker.display());
    let mut p = LockdownProposal::new("QA sim", vec![line.clone()]);
    p.local_simulation = true;
    let mut tok = approve(&dir, &p);
    assert!(matches!(
        execute_with_token(&p, &mut tok),
        Err(LockdownError::UnsafeCommand(_))
    ));
    assert!(!marker.exists());
    assert!(!tok.is_consumed());

    let mut item = teams::default_catalog()
        .into_iter()
        .find(|i| i.local_simulation)
        .unwrap();
    item.commands = vec![line];
    let p = item.as_proposal();
    let mut tok = approve(&dir, &p);
    let outs = execute_with_token(&p, &mut tok).unwrap();
    assert!(!marker.exists(), "catalog sim line must only be echoed");
    assert!(outs
        .iter()
        .any(|o| String::from_utf8_lossy(&o.stdout).contains("(shown, not run)")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Mismatch checks run before the consumed check only for the id; a token
/// for proposal A that is consumed still reports ConsentRequired for B.
#[test]
fn guard_wrong_proposal_reports_consent_required() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("order");
    let mut a = LockdownProposal::new("A", vec!["true".into()]);
    a.proposal_only = true;
    let b = a.clone();
    let mut b = LockdownProposal {
        id: "other".into(),
        ..b
    };
    b.proposal_only = true;
    let mut tok = approve(&dir, &a);
    execute_with_token(&a, &mut tok).unwrap();
    assert_eq!(
        execute_with_token(&b, &mut tok),
        Err(LockdownError::ConsentRequired)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------- findings closed by this branch

/// Was FINDING (replay via Clone): `ConsentToken` no longer implements
/// `Clone`, so a copy of a seal cannot exist. `approve` hands out exactly one
/// token; after it runs, the same token is refused.
#[test]
fn guard_token_is_not_cloneable_and_single_use() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Probe<T: ?Sized>(std::marker::PhantomData<T>);
    trait MaybeClone {
        fn is_clone(&self) -> bool {
            false
        }
    }
    impl<T: ?Sized> MaybeClone for Probe<T> {}
    impl<T: Clone> Probe<T> {
        fn is_clone(&self) -> bool {
            true
        }
    }
    // Inherent methods win over trait defaults, so this is true only if
    // the type implements Clone.
    assert!(Probe::<LockdownProposal>(std::marker::PhantomData).is_clone());
    assert!(!Probe::<ConsentToken>(std::marker::PhantomData).is_clone());

    let dir = tempdir("clone");
    let mut p = LockdownProposal::new("QA", vec!["true".into()]);
    p.proposal_only = true;
    let mut tok = approve(&dir, &p);
    assert_eq!(execute_with_token(&p, &mut tok), Ok(Vec::new()));
    assert!(tok.is_consumed());
    assert!(!tok.matches(&p));
    assert_eq!(
        execute_with_token(&p, &mut tok),
        Err(LockdownError::TokenConsumed)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Was FINDING (no expiry): `approved_unix` is private (callers cannot push
/// it forward), readable only through the getter, and the TTL is bounded.
/// Expiry itself is exercised by the unit test `expired_token_is_rejected`
/// inside `lockdown.rs`, which can set the private field.
#[test]
fn guard_token_has_bounded_ttl_and_private_approval_time() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("expiry");
    let mut p = LockdownProposal::new("QA", vec!["true".into()]);
    p.proposal_only = true;
    let mut tok = approve(&dir, &p);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(tok.approved_unix() <= now && now - tok.approved_unix() <= 5);
    const { assert!(CONSENT_TOKEN_TTL_SECS > 0 && CONSENT_TOKEN_TTL_SECS <= 300) };
    assert!(tok.matches(&p));
    assert_eq!(execute_with_token(&p, &mut tok), Ok(Vec::new()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The token's proposal id is readable but private, so it cannot be
/// rewritten to another proposal's id.
#[test]
fn guard_token_proposal_id_is_readable() {
    let dir = tempdir("pid");
    let mut p = LockdownProposal::new("QA", vec!["true".into()]);
    p.proposal_only = true;
    let tok = approve(&dir, &p);
    assert_eq!(tok.proposal_id(), p.id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Was FINDING (partial run is re-runnable): the token is spent before any
/// step runs, so when step 2 fails to spawn, a retry is refused and step 1
/// does not run again.
#[test]
fn guard_partial_spawn_failure_spends_token() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("partial");
    let (script, counter) = counter_script(&dir);
    let missing = dir.join("no-such-binary");
    let mut p = LockdownProposal::from_argv(
        "QA partial",
        vec![
            vec![script.display().to_string()],
            vec![missing.display().to_string()],
        ],
    );
    p.proposal_only = false;
    let mut tok = approve(&dir, &p);
    assert!(matches!(
        execute_with_token(&p, &mut tok),
        Err(LockdownError::Spawn(_))
    ));
    assert_eq!(runs(&counter), 1);
    assert!(tok.is_consumed());
    assert_eq!(
        execute_with_token(&p, &mut tok),
        Err(LockdownError::TokenConsumed)
    );
    assert_eq!(runs(&counter), 1, "step 1 ran once on one seal");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Was FINDING (environment not bound): if `PATH` changes between the seal
/// and execution, the seal is refused and nothing runs; the token is not
/// spent, so it still works once the sealed environment is back.
#[test]
fn guard_path_change_after_seal_is_refused() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("path");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let marker = dir.join("FAKE_ECHO_RAN");
    let fake = bin.join("echo");
    std::fs::write(&fake, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old = std::env::var_os("PATH");
    let mut path = bin.clone().into_os_string();
    if let Some(o) = &old {
        path.push(":");
        path.push(o);
    }
    let p = LockdownProposal::local_simulation_default();
    let mut tok = approve(&dir, &p);
    std::env::set_var("PATH", &path);
    let changed = tok.matches(&p);
    let r = execute_with_token(&p, &mut tok);
    match old {
        Some(o) => std::env::set_var("PATH", o),
        None => std::env::remove_var("PATH"),
    }
    assert!(!changed, "matches() must notice the PATH change");
    assert_eq!(
        r,
        Err(LockdownError::EnvironmentChanged("PATH".into())),
        "PATH-resolved echo must not run on a changed PATH"
    );
    assert!(!marker.exists());
    assert!(!tok.is_consumed());
    // Environment restored: the same seal runs once.
    assert!(execute_with_token(&p, &mut tok).is_ok());
    assert!(!marker.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `HOME` changed after the seal: refused (a leading `~/` would expand
/// differently from what the card meant).
#[test]
fn guard_home_change_after_seal_is_refused() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("home");
    let mut p = LockdownProposal::new("QA", vec!["true".into()]);
    p.proposal_only = true;
    let mut tok = approve(&dir, &p);
    let old = std::env::var_os("HOME");
    std::env::set_var("HOME", dir.join("other-home"));
    let r = execute_with_token(&p, &mut tok);
    match old {
        Some(o) => std::env::set_var("HOME", o),
        None => std::env::remove_var("HOME"),
    }
    assert_eq!(r, Err(LockdownError::EnvironmentChanged("HOME".into())));
    assert!(!tok.is_consumed());
    assert_eq!(execute_with_token(&p, &mut tok), Ok(Vec::new()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Was FINDING (display spoofing): control characters and bidi overrides in
/// a command are shown as visible escapes, so every displayed line keeps its
/// `$ ` prefix and nothing can erase or reorder the card.
#[test]
fn guard_detail_block_escapes_control_chars() {
    let p = LockdownProposal::new(
        "QA",
        vec![
            "true\nprintf HIDDEN_SECOND_CMD".into(),
            "true\r\u{1b}[2K\u{202e}x".into(),
        ],
    );
    let d = p.detail_block();
    assert!(!d.contains("\nprintf HIDDEN_SECOND_CMD"), "{d:?}");
    assert!(d.contains("$ true\\nprintf HIDDEN_SECOND_CMD"), "{d:?}");
    assert!(!d.contains('\r') && !d.contains('\u{1b}') && !d.contains('\u{202e}'));
    assert!(d.contains("$ true\\r\\u{1b}[2K\\u{202e}x"), "{d:?}");
    for line in d.lines().skip(1) {
        assert!(line.starts_with("$ ") || line.starts_with("# "), "{line:?}");
    }
    let q = LockdownProposal::from_argv(
        "QA",
        vec![s(&["echo", "ok\n$ systemctl --user disable everything"])],
    );
    let d = q.detail_block();
    assert!(!d.contains("\n$ systemctl"), "{d:?}");
    assert!(
        d.contains("ok\\n$ systemctl --user disable everything"),
        "{d:?}"
    );
    // Plain commands are shown verbatim.
    let plain = LockdownProposal::from_argv("QA", vec![s(&["echo", "a b"]), s(&["true"])]);
    assert_eq!(
        plain.detail_block(),
        "# REAL COMMANDS — review carefully\n$ echo 'a b'\n$ true"
    );
}

// ------------------------------------------------------------ open findings

/// Legacy sh -c (kept on purpose, now labelled): a REAL legacy string line is
/// shown verbatim and hash-bound, then run by `sh -c` with full shell meaning
/// (here `;` runs a second command). The card shows the exact line, shell
/// syntax included, under a LEGACY SHELL note saying it is passed to sh -c.: a REAL legacy string line is shown
/// verbatim and hash-bound, then run by `sh -c` with full shell meaning
/// (here `;` runs a second command). The card shows the exact line, shell
/// syntax included. Temp files only.
#[test]
fn guard_legacy_real_string_card_shows_exact_line_and_shell_note() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("legacy");
    let a = dir.join("A");
    let b = dir.join("B");
    let line = format!("touch '{}'; touch '{}'", a.display(), b.display());
    let p = LockdownProposal::new("QA legacy", vec![line.clone()]);
    assert!(!p.local_simulation && !p.proposal_only && p.argv.is_empty());
    assert_eq!(p.seal_banner(), "REAL COMMANDS — review carefully");
    assert!(p.detail_block().contains(&format!("$ {line}")));
    assert!(p
        .detail_block()
        .contains("# LEGACY SHELL: each line below is passed verbatim to sh -c"));
    let mut tok = approve(&dir, &p);
    execute_with_token(&p, &mut tok).unwrap();
    assert!(a.exists() && b.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Was OPEN FINDING (catalog can define REAL items): the first default item
/// is a Red simulation. Even if `catalog.json` sets `local_simulation=false`
/// and `proposal_only=false`, it stays a LOCAL SIMULATION card whose lines
/// are only echoed (argv), never run by `sh -c`.
#[test]
fn guard_catalog_red_item_cannot_be_real_shell() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("catalog");
    let mut item = teams::default_catalog().remove(0);
    item.local_simulation = false;
    item.proposal_only = false;
    item.commands = vec!["printf 'QA'; printf ' SECOND'".into()];
    teams::save_catalog(&dir, &[item]).unwrap();
    let loaded = teams::load_catalog(&dir);
    let p = loaded[0].as_proposal();
    assert_eq!(p.seal_banner(), "LOCAL SIMULATION ONLY");
    assert!(p.local_simulation && !p.argv.is_empty());
    let mut tok = approve(&dir, &p);
    let outs = execute_with_token(&p, &mut tok).unwrap();
    let text: String = outs
        .iter()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .collect();
    assert!(!text.contains("QA SECOND"), "{text:?}");
    assert!(text.contains("(shown, not run)"), "{text:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The approval summary is shown with direction overrides and invisible
/// characters escaped; plain summaries are unchanged.
#[test]
fn guard_visible_summary_escapes_hidden_chars() {
    let p = LockdownProposal::new(
        "Safe check\u{202e}evil\u{200b}\nnext\u{feff}",
        vec!["true".into()],
    );
    let v = p.visible_summary();
    assert!(!v.contains('\u{202e}') && !v.contains('\u{200b}') && !v.contains('\u{feff}'));
    assert!(!v.contains('\n'));
    assert_eq!(v, "Safe check\\u{202e}evil\\u{200b}\\nnext\\u{feff}");
    let plain = LockdownProposal::new("Plain summary — ok", vec!["true".into()]);
    assert_eq!(plain.visible_summary(), "Plain summary — ok");
}

/// A refused (unsafe) plan runs nothing and leaves the approval unused.
#[test]
fn guard_refused_plan_leaves_token_unused() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("refused");
    let mut p = LockdownProposal::from_argv("QA", vec![s(&["echo", "hi"])]);
    p.commands[0] = "echo hello".into();
    let mut tok = approve(&dir, &p);
    assert!(matches!(
        execute_with_token(&p, &mut tok),
        Err(LockdownError::UnsafeCommand(_))
    ));
    assert!(!tok.is_consumed());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Loader variables are bound to the seal: changing LD_PRELOAD after the
/// seal refuses execution without spending the token.
#[test]
fn guard_loader_var_change_after_seal_is_refused() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("loader");
    let mut p = LockdownProposal::new("QA", vec!["true".into()]);
    p.proposal_only = true;
    let mut tok = approve(&dir, &p);
    let old = std::env::var_os("LD_PRELOAD");
    std::env::set_var("LD_PRELOAD", dir.join("inject.so"));
    let r = execute_with_token(&p, &mut tok);
    match old {
        Some(o) => std::env::set_var("LD_PRELOAD", o),
        None => std::env::remove_var("LD_PRELOAD"),
    }
    assert_eq!(
        r,
        Err(LockdownError::EnvironmentChanged("LD_PRELOAD".into()))
    );
    assert!(!tok.is_consumed());
    assert_eq!(execute_with_token(&p, &mut tok), Ok(Vec::new()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Loader variables present at seal time are removed from the approved
/// command's environment.
#[test]
fn guard_approved_command_does_not_inherit_loader_vars() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("loader-env");
    let old_pre = std::env::var_os("LD_PRELOAD");
    let old_lib = std::env::var_os("LD_LIBRARY_PATH");
    std::env::set_var("LD_PRELOAD", "");
    std::env::set_var("LD_LIBRARY_PATH", dir.join("libs"));
    let script = dir.join("show-env.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\necho \"pre=${LD_PRELOAD-unset} lib=${LD_LIBRARY_PATH-unset}\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut p = LockdownProposal::from_argv("QA", vec![vec![script.display().to_string()]]);
    p.proposal_only = false;
    let mut tok = approve(&dir, &p);
    let r = execute_with_token(&p, &mut tok);
    match old_pre {
        Some(o) => std::env::set_var("LD_PRELOAD", o),
        None => std::env::remove_var("LD_PRELOAD"),
    }
    match old_lib {
        Some(o) => std::env::set_var("LD_LIBRARY_PATH", o),
        None => std::env::remove_var("LD_LIBRARY_PATH"),
    }
    let outs = r.unwrap();
    assert_eq!(
        String::from_utf8_lossy(&outs[0].stdout).trim(),
        "pre=unset lib=unset"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A program file replaced between the seal and execution is refused; the
/// replacement never runs and the token is not spent.
#[test]
fn guard_replaced_program_after_seal_is_refused() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("replaced");
    let marker = dir.join("REPLACED_RAN");
    let script = dir.join("prog.sh");
    std::fs::write(&script, "#!/bin/sh\necho original\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut p = LockdownProposal::from_argv("QA", vec![vec![script.display().to_string()]]);
    p.proposal_only = false;
    let mut tok = approve(&dir, &p);
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    let r = execute_with_token(&p, &mut tok);
    assert!(
        matches!(&r, Err(LockdownError::EnvironmentChanged(m)) if m.starts_with("program file changed")),
        "{r:?}"
    );
    assert!(!marker.exists());
    assert!(!tok.is_consumed());
    // Restoring the sealed contents lets the same seal run once.
    std::fs::write(&script, "#!/bin/sh\necho original\n").unwrap();
    let outs = execute_with_token(&p, &mut tok).unwrap();
    assert_eq!(String::from_utf8_lossy(&outs[0].stdout).trim(), "original");
    let _ = std::fs::remove_dir_all(&dir);
}

/// catalog.json cannot turn a Red item, or a shipped default simulation
/// item, into a real one.
#[test]
fn guard_catalog_cannot_make_red_or_default_simulation_real() {
    let dir = tempdir("catalog-red");
    let mut items = teams::default_catalog();
    for i in items.iter_mut() {
        if i.local_simulation {
            i.local_simulation = false;
            i.proposal_only = false;
            i.commands = vec!["printf 'QA'; printf ' SECOND'".into()];
        }
    }
    let mut red = items[0].clone();
    red.id = "red-custom".into();
    red.team = teams::TeamColor::Red;
    red.local_simulation = false;
    items.push(red);
    teams::save_catalog(&dir, &items).unwrap();
    let loaded = teams::load_catalog(&dir);
    let mut checked = 0;
    for item in &loaded {
        if item.team == teams::TeamColor::Red
            || teams::default_catalog()
                .iter()
                .any(|d| d.id == item.id && d.local_simulation)
        {
            let p = item.as_proposal();
            assert!(p.local_simulation, "{}", item.id);
            assert_eq!(p.seal_banner(), "LOCAL SIMULATION ONLY", "{}", item.id);
            assert!(
                !p.argv.is_empty(),
                "{}: simulation runs echo argv only",
                item.id
            );
            checked += 1;
        }
    }
    assert!(checked >= 3, "{checked}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// catalog.json cannot turn a shipped "PROPOSAL, not run" item into a real
/// command that runs.
#[test]
fn guard_catalog_cannot_make_default_proposal_run() {
    let dir = tempdir("catalog-blue");
    let mut items = teams::default_catalog();
    for i in items.iter_mut() {
        if i.proposal_only {
            i.proposal_only = false;
        }
    }
    teams::save_catalog(&dir, &items).unwrap();
    for item in teams::load_catalog(&dir) {
        if teams::default_catalog()
            .iter()
            .any(|d| d.id == item.id && d.proposal_only)
        {
            let p = item.as_proposal();
            assert!(p.proposal_only, "{}", item.id);
            assert_eq!(p.seal_banner(), "PROPOSAL, not run");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
