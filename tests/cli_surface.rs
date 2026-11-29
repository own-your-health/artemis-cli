//! The installed binary's surface: help, exit codes, the error document,
//! `info`, completions. Offline and hermetic: each test has its own config
//! folder, `ARTEMIS_KEYCHAIN_SERVICE` names a keychain service that holds
//! nothing, and nothing is ever stored, so no keychain item is read.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use assert_cmd::Command;
use common::{Scenario, Stub};
use predicates::prelude::*;
use serde_json::Value;

/// A write the portal's app sends, which artemis refuses.
const JOURNAL_WRITE: &str = "patient/submitCycleJournal";
static N: AtomicUsize = AtomicUsize::new(0);

struct T {
    dir: PathBuf,
}

impl T {
    fn new() -> T {
        let dir = std::env::temp_dir().join(format!(
            "artemis-surface-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        T { dir }
    }

    fn cmd(&self) -> Command {
        let mut c = Command::cargo_bin("artemis").unwrap();
        c.env("ARTEMIS_KEYCHAIN_SERVICE", "piekstra.artemis.hermetic-tests")
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .env("HOME", self.dir.join("home"))
            .env_remove("ARTEMIS_PROFILE")
            .arg("--config")
            .arg(self.dir.join("config.json"));
        c
    }

    fn json(&self, args: &[&str]) -> (i32, Value) {
        let out = self.cmd().args(args).arg("--json").output().unwrap();
        let v = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        (out.status.code().unwrap_or(-1), v)
    }
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn every_command_has_help() {
    let t = T::new();
    for c in [
        &[][..],
        &["auth"],
        &["auth", "login"],
        &["auth", "status"],
        &["auth", "logout"],
        &["auth", "reset"],
        &["profiles"],
        &["profiles", "list"],
        &["profiles", "add"],
        &["profiles", "remove"],
        &["orgs", "list"],
        &["orgs", "show"],
        &["patients", "list"],
        &["records", "export"],
        &["documents", "list"],
        &["documents", "download"],
        &["api"],
        &["self-update"],
        &["completions"],
        &["info"],
    ] {
        t.cmd().args(c).arg("--help").assert().success();
    }
    t.cmd()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::starts_with("artemis "));
}

#[test]
fn info_names_the_profiles_and_the_login() {
    let t = T::new();
    let (code, v) = t.json(&["info"]);
    assert_eq!(code, 0);
    assert_eq!(v["schema"], "cli-info/v1");
    assert_eq!(v["name"], "artemis");
    let text = v.to_string();
    for want in ["health-records/v1", "documents/v1", "login-profiles"] {
        assert!(text.contains(want), "{want}: {text}");
    }
    assert!(!text.contains("records-files"), "artemis reads no record files");
}

#[test]
fn completions_and_no_color() {
    let t = T::new();
    for shell in ["bash", "zsh", "fish"] {
        t.cmd().args(["completions", shell]).assert().success();
    }
    t.cmd().env("NO_COLOR", "1").arg("info").assert().success();
}

#[test]
fn usage_errors_are_exit_2_with_the_error_document() {
    let t = T::new();
    // Where the records go is checked before anything is read.
    let (code, v) = t.json(&["records", "export", "--profile", "adult1"]);
    assert_eq!(code, 2);
    assert_eq!(v["error"]["code"], "usage", "{v}");
    t.cmd()
        .args(["records", "export", "--profile", "adult1", "--ndjson", "--json"])
        .assert()
        .code(2);
    t.cmd()
        .args([
            "records",
            "export",
            "--profile",
            "adult1",
            "--ndjson",
            "--since",
            "yesterday",
        ])
        .assert()
        .code(2);
    t.cmd().args(["profiles", "add", "Not A Name"]).assert().code(2);
    t.cmd().args(["api", JOURNAL_WRITE]).assert().code(2);
    t.cmd().args(["api", "patient/deletePortalAccount"]).assert().code(2);
    t.cmd()
        .args(["documents", "list", "--since", "2025-02-30"])
        .assert()
        .code(2);
    t.cmd().args(["info", "--profile", "adult1"]).assert().code(2);
}

#[test]
fn there_is_no_default_profile() {
    let t = T::new();
    // None configured: the remedy names `profiles add`.
    t.cmd()
        .args(["patients", "list"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("profiles add"));
    t.cmd().args(["-q", "profiles", "add", "adult1"]).assert().success();
    // One configured is still not picked.
    t.cmd()
        .args(["patients", "list"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("configured: adult1"));
    t.cmd()
        .args(["patients", "list", "--profile", "adult2"])
        .assert()
        .code(2);
    // The environment's fallback is read.
    t.cmd()
        .env("ARTEMIS_PROFILE", "adult1")
        .args(["patients", "list"])
        .assert()
        .code(3);
}

#[test]
fn a_profile_with_no_session_is_exit_3() {
    let t = T::new();
    t.cmd().args(["-q", "profiles", "add", "adult1"]).assert().success();
    let (code, v) = t.json(&["auth", "status", "--profile", "adult1"]);
    assert_eq!(code, 0);
    assert_eq!(v["schema"], "auth-status/v1");
    assert_eq!(v["authenticated"], false);
    assert_eq!(v["method"], "browser-session");
    for c in [
        &["patients", "list"][..],
        &["documents", "list"],
        &["documents", "download", "doc-1"],
        &["api", "patient/listPatientCycles"],
    ] {
        let mut args = c.to_vec();
        args.extend(["--profile", "adult1"]);
        let (code, v) = t.json(&args);
        assert_eq!(code, 3, "{c:?}");
        assert_eq!(v["error"]["code"], "auth", "{c:?}: {v}");
    }
    // The stream's failure before its header is the error document.
    t.cmd()
        .args(["records", "export", "--profile", "adult1", "--ndjson"])
        .assert()
        .code(3)
        .stdout(predicate::str::is_empty());
    // Logging out with nothing stored is fine.
    t.cmd()
        .args(["-q", "auth", "logout", "--profile", "adult1"])
        .assert()
        .success();
}

#[test]
fn destructive_commands_ask_or_need_force() {
    let t = T::new();
    t.cmd().args(["-q", "profiles", "add", "adult1"]).assert().success();
    t.cmd().args(["profiles", "remove", "adult1"]).assert().code(6);
    t.cmd().args(["auth", "reset"]).assert().code(6);
    t.cmd()
        .args(["-q", "profiles", "remove", "adult1", "--force"])
        .assert()
        .success();
    t.cmd()
        .args(["profiles", "remove", "adult1", "--force"])
        .assert()
        .code(4);
}

#[test]
fn the_sign_in_is_checked_before_anything_is_read() {
    let stub = Stub::start(Scenario::default());
    let t = T::new();
    t.cmd().args(["-q", "profiles", "add", "adult1"]).assert().success();
    // Without --browser: the portal signs in on its own page only.
    t.cmd()
        .args(["auth", "login", "--profile", "adult1", "--portal", &stub.origin()])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--browser"));
    // A password source is no flag of artemis's.
    t.cmd()
        .args(["auth", "login", "--profile", "adult1", "--stdin"])
        .assert()
        .code(2);
    // No portal on a first sign-in.
    t.cmd()
        .args(["auth", "login", "--browser", "--profile", "adult1"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--portal"));
    // A portal that is not https.
    t.cmd()
        .args([
            "auth",
            "login",
            "--browser",
            "--profile",
            "adult1",
            "--portal",
            "http://portal.example.org",
        ])
        .assert()
        .code(2);
    // A label that is not one.
    t.cmd()
        .args([
            "auth",
            "login",
            "--browser",
            "--profile",
            "adult1",
            "--portal",
            &stub.origin(),
            "--label",
            "two words",
        ])
        .assert()
        .code(2);
    assert!(stub.log().is_empty(), "{:?}", stub.log());
}

#[test]
fn a_stub_session_is_for_a_stub_only() {
    let stub = Stub::start(Scenario::default());
    let t = T::new();
    t.cmd().args(["-q", "profiles", "add", "adult1"]).assert().success();
    // A real portal is refused before stdin is read or anything is sent.
    t.cmd()
        .args([
            "auth",
            "login",
            "--session-stdin",
            "--profile",
            "adult1",
            "--portal",
            "portal.example.org",
        ])
        .write_stdin("{}")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("stub"));
    // Not with --browser.
    t.cmd()
        .args([
            "auth",
            "login",
            "--session-stdin",
            "--browser",
            "--profile",
            "adult1",
            "--portal",
            &stub.origin(),
        ])
        .assert()
        .code(2);
    // Nothing on stdin.
    t.cmd()
        .args([
            "auth",
            "login",
            "--session-stdin",
            "--profile",
            "adult1",
            "--portal",
            &stub.origin(),
        ])
        .write_stdin("")
        .assert()
        .code(2);
    // A shape that is not a session is the caller's input: exit 2, not echoed.
    t.cmd()
        .args([
            "auth",
            "login",
            "--session-stdin",
            "--profile",
            "adult1",
            "--portal",
            &stub.origin(),
        ])
        .write_stdin("not-a-session-secret")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("not-a-session").not());
    assert!(stub.log().is_empty(), "{:?}", stub.log());
}

#[test]
fn orgs_show_reads_the_front_page_with_no_credential() {
    let stub = Stub::start(Scenario::default());
    let t = T::new();
    let (code, v) = t.json(&["orgs", "show", &stub.origin()]);
    assert_eq!(code, 0);
    assert_eq!(v["schema"], "org-list/v1");
    assert_eq!(v["items"][0]["vendor"], "artemis");
    assert_eq!(stub.log(), ["GET /"]);
}

#[test]
fn auth_key_reads_the_key_once_and_takes_no_profile() {
    let t = T::new();
    let out = t.cmd().args(["auth", "key", "--no-dialog", "--json"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        // HOME is a scratch directory, so there is no keychain to read from:
        // the report says nothing was read, and the command fails.
        assert_eq!(v["schema"], "auth-key/v1");
        assert_eq!(v["service"], "piekstra.artemis.hermetic-tests");
        assert_eq!(v["read"], false);
        assert_ne!(out.status.code(), Some(0));
    } else {
        // No read without a dialog here: --no-dialog is a usage error.
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(v["error"]["code"], "usage");
    }
    t.cmd().args(["auth", "key", "--profile", "adult1"]).assert().code(2);
}
