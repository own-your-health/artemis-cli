//! artemis end to end against a stub portal (`common::Stub`), in process,
//! with the sessions in an in-memory vault (`Vault::new(MemoryKeys, dir)`):
//! no keychain item is read and no real portal is reached.
//!
//! The sign-in itself happens in Chrome on the portal's page, which no test
//! opens; each test stores the session a sign-in would, then drives the
//! commands that read with it.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use artemis::app::{self, Config, Env};
use artemis::auth::LoginSettings;
use artemis::cli::Cli;
use artemis::session::{Key, Session, SessionStore};
use base64::{engine::general_purpose::STANDARD, Engine};
use clap::Parser;
use common::{Scenario, Stub, EARLIER, LATER};
use pk_cli_auth::vault::{KeyStore, MemoryKeys, Refusal, Vault};
use pk_cli_config::profile::{ProfileName, StoredProfile};
use pk_cli_config::ConfigStore;
use pk_cli_core::{CliError, Reason};
use pk_cli_secrets::Secret;
use serde_json::Value;

static LOCK: Mutex<()> = Mutex::new(());
/// A write the portal's app sends, which artemis refuses.
const JOURNAL_WRITE: &str = "patient/submitCycleJournal";
static N: AtomicUsize = AtomicUsize::new(0);

/// The calls artemis may send; anything else would be a write.
const READS: &[&str] = &[
    "GET /",
    "POST patient/getPatientPreference",
    "GET patient/listPatientCycles",
    "GET patient/getPatientCurrentCycle",
    "POST patient/getPatientDocuments",
    "POST patient/getDocumentContent",
    "GET message/getMyMessage",
    "POST patient/getPatientMedicationInstructions",
    "GET patient/listPatientInHouseEmbryoInventory",
    "GET patient/listPatientOutsideEmbryoInventory",
    "GET patient/listPatientSpermInventory",
    "GET artemisUser/getMyTeam",
];

struct H {
    dir: PathBuf,
    keys: Arc<MemoryKeys>,
    stub: Stub,
    _lock: MutexGuard<'static, ()>,
}

impl H {
    fn new(scenario: Scenario) -> H {
        let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "artemis-e2e-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        H {
            dir,
            keys: Arc::new(MemoryKeys::new()),
            stub: Stub::start(scenario),
            _lock: lock,
        }
    }

    fn config(&self) -> PathBuf {
        self.dir.join("config.json")
    }

    /// One command's exit code.
    fn run(&self, args: &[&str]) -> i32 {
        self.outcome(args).unwrap_or_else(|e| e.exit_code())
    }

    /// The same, with its error. Nothing is on stdin.
    fn outcome(&self, args: &[&str]) -> Result<i32, CliError> {
        self.reading(args, &|| Err(CliError::Usage("stdin was read".into())))
    }

    /// The same, with `input` as what `--session-stdin` reads.
    fn reading(&self, args: &[&str], input: &dyn Fn() -> Result<Secret, CliError>) -> Result<i32, CliError> {
        let config = self.config().display().to_string();
        let mut full = vec!["artemis", "-q", "--config", &config];
        full.extend_from_slice(args);
        let cli = Cli::try_parse_from(&full).unwrap_or_else(|e| panic!("{full:?}: {e}"));
        let env = Env {
            sessions: &|| Ok(self.store()),
            hermetic: true,
            stub_session: input,
            lock_dir: Some(self.dir.clone()),
        };
        app::run(&cli, &env)
    }

    fn config_store(&self) -> ConfigStore {
        let store = ConfigStore::new("artemis").with_override(Some(self.config()));
        store.with_lock_dir(&self.dir)
    }

    fn stored(&self, profile: &str) -> StoredProfile {
        let profiles = self.config_store().load::<Config>().unwrap().profiles;
        profiles.stored(&name(profile)).unwrap()
    }

    /// The vault's entry files with their bytes.
    fn entries(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let Ok(all) = std::fs::read_dir(self.dir.join("vault")) else {
            return Vec::new();
        };
        let mut all: Vec<PathBuf> = all.map(|f| f.unwrap().path()).collect();
        all.retain(|f| f.extension().is_some_and(|e| e == "pkv"));
        all.sort();
        let read = |f: PathBuf| (f.clone(), std::fs::read(f).unwrap());
        all.into_iter().map(read).collect()
    }

    fn store(&self) -> SessionStore {
        SessionStore::with_vault(Vault::new(self.keys.clone(), self.dir.join("vault")))
    }

    fn key(&self, profile: &str) -> Key {
        Key {
            profile: self.stored(profile),
            org: format!("127-0-0-1-{}", self.stub.port),
            patient: profile.into(),
        }
    }

    /// The profile, configured and holding the session a sign-in stores,
    /// its token ending at `exp`.
    fn signed_in_until(&self, profile: &str, exp: i64) {
        assert_eq!(self.run(&["profiles", "add", profile]), 0);
        let store = self.config_store();
        let mut cfg: Config = store.load().unwrap();
        let settings = LoginSettings {
            portal: Some(self.stub.origin()),
            clinic: Some("Example Clinic".into()),
            label: Some(profile.into()),
        };
        cfg.profiles.set_settings(&name(profile), &settings).unwrap();
        store.save(&cfg).unwrap();
        let session =
            artemis::auth::session_from(&self.stub.origin(), &handed_over(exp), "2030-01-01T00:00:00Z").unwrap();
        self.store().put(&self.key(profile), &session).unwrap();
    }

    fn signed_in(&self, profile: &str) {
        self.signed_in_until(profile, LATER);
    }

    fn session(&self, profile: &str) -> Option<Session> {
        self.store().get(&self.key(profile)).unwrap()
    }

    fn login<'a>(&self, profile: &'a str, portal: &'a str) -> Vec<&'a str> {
        vec![
            "auth",
            "login",
            "--session-stdin",
            "--profile",
            profile,
            "--portal",
            portal,
        ]
    }

    /// The export, written with `-o` (a stub portal on this machine).
    fn export(&self, profile: &str, extra: &[&str]) -> (i32, Vec<Value>) {
        let out = self.dir.join(format!("out-{}", N.fetch_add(1, Ordering::SeqCst)));
        let out_s = out.display().to_string();
        let mut args = vec!["records", "export", "--profile", profile, "-o", &out_s];
        args.extend_from_slice(extra);
        let code = self.run(&args);
        let file = std::fs::read_dir(&out)
            .ok()
            .and_then(|mut d| d.find_map(|e| e.ok().map(|e| e.path())));
        (code, file.map(|f| lines(&f)).unwrap_or_default())
    }

    fn only_reads(&self) {
        for line in self.stub.log() {
            assert!(READS.contains(&line.as_str()), "artemis sent `{line}`");
        }
    }
}

impl Drop for H {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn name(profile: &str) -> ProfileName {
    ProfileName::parse(profile).unwrap()
}

/// What the portal's page hands over once signed in.
fn handed_over(exp: i64) -> Secret {
    let patient = serde_json::json!({ "firstName": "Jane", "lastName": "Example" }).to_string();
    Secret::new(serde_json::json!({ "t": common::token(exp), "d": common::DB_ID, "p": patient }).to_string())
}

fn lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn ids(stream: &[Value], kind: &str) -> Vec<String> {
    stream
        .iter()
        .filter(|v| v["resourceType"] == kind)
        .map(|v| v["id"].as_str().unwrap().to_string())
        .collect()
}

fn find<'a>(stream: &'a [Value], kind: &str, id: &str) -> &'a Value {
    stream
        .iter()
        .find(|v| v["resourceType"] == kind && v["id"] == id)
        .unwrap_or_else(|| panic!("no {kind}/{id}"))
}

fn trailer(stream: &[Value]) -> &Value {
    stream
        .last()
        .filter(|v| v["schema"] == "records-stream-end/v1")
        .expect("a trailer")
}

#[test]
fn the_export_writes_every_record_the_portal_shows() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    let (code, stream) = h.export("adult1", &[]);
    assert_eq!(code, 0);
    assert_eq!(stream[0]["schema"], "records-stream/v1");
    assert_eq!(stream[0]["method"], "portal");
    assert_eq!(trailer(&stream)["complete"], true);

    let p = find(&stream, "Patient", "101");
    assert_eq!(p["name"][0]["text"], "Jane Example");

    assert_eq!(ids(&stream, "EpisodeOfCare"), ["cycle-201", "cycle-202"]);

    // Five values over two monitoring days; the day with none adds nothing.
    let obs = ids(&stream, "Observation");
    assert_eq!(
        obs,
        [
            "stim-301-e2",
            "stim-301-lh",
            "stim-301-fsh",
            "stim-302-e2",
            "stim-302-p4"
        ]
    );
    let e2 = find(&stream, "Observation", "stim-301-e2");
    assert_eq!(e2["code"]["coding"][0]["code"], "2243-4");
    assert_eq!(e2["valueQuantity"]["value"], 45);
    assert_eq!(e2["valueQuantity"]["code"], "pg/mL");
    assert_eq!(e2["effectiveDateTime"], "2030-03-02");
    assert_eq!(
        e2["extension"][0]["valueReference"]["reference"],
        "EpisodeOfCare/cycle-202"
    );
    let fsh = find(&stream, "Observation", "stim-301-fsh");
    assert!(fsh["valueQuantity"].get("unit").is_none(), "no unit is invented");
    let below = find(&stream, "Observation", "stim-302-e2");
    assert_eq!(below["valueString"], "<5");

    // Documents with their files.
    assert_eq!(
        ids(&stream, "DocumentReference"),
        ["doc-401", "doc-402", "medication-instructions"]
    );
    let d = find(&stream, "DocumentReference", "doc-401");
    assert_eq!(d["type"]["text"], "Lab Results");
    assert_eq!(d["content"][0]["attachment"]["url"], "Binary/doc-401");
    assert_eq!(d["content"][0]["attachment"]["contentType"], "application/pdf");
    assert_eq!(
        ids(&stream, "Binary"),
        ["doc-401", "doc-402", "medication-instructions"]
    );

    // Messages, a reply naming what it answers.
    assert_eq!(ids(&stream, "Communication"), ["msg-501", "msg-502", "msg-503"]);
    let ask = find(&stream, "Communication", "msg-501");
    assert_eq!(ask["sender"]["reference"], "Patient/101");
    assert_eq!(ask["payload"][0]["contentString"], "An invented question.");
    assert_eq!(ask["sent"], "2040-06-02T03:57:02Z");
    let reply = find(&stream, "Communication", "msg-502");
    assert_eq!(reply["inResponseTo"][0]["reference"], "Communication/msg-501");
    assert_eq!(reply["sender"]["display"], "Main Example");
    assert_eq!(reply["recipient"][0]["reference"], "Patient/101");

    // Medication instructions.
    let meds = ids(&stream, "MedicationRequest");
    assert_eq!(meds.len(), 2);
    let names: Vec<&str> = stream
        .iter()
        .filter(|v| v["resourceType"] == "MedicationRequest")
        .map(|v| v["medicationCodeableConcept"]["text"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Example medication A") && names.contains(&"Example medication B"));
    let a = stream
        .iter()
        .find(|v| v["medicationCodeableConcept"]["text"] == "Example medication A")
        .unwrap();
    assert_eq!(a["authoredOn"], "2030-03-07");
    assert_eq!(a["dosageInstruction"][0]["text"], "Take, AM");

    // The cryo inventory.
    assert_eq!(ids(&stream, "Specimen"), ["cryo-embryo-in-house-701"]);
    assert_eq!(
        find(&stream, "Specimen", "cryo-embryo-in-house-701")["type"]["text"],
        "Embryo"
    );

    h.only_reads();
    // Every call carried the session, and the download posted the listed
    // object back whole.
    let posted = h.stub.bodies("patient/getDocumentContent");
    assert_eq!(posted.len(), 2);
    assert_eq!(posted[0]["category"], "Lab Results");
    let med = h.stub.bodies("patient/getPatientMedicationInstructions");
    let day = med[0]["startDateStr"].as_str().unwrap();
    assert_eq!(day.len(), 10);
    assert_eq!((&day[4..5], &day[7..8]), ("-", "-"));
}

#[test]
fn since_leaves_out_what_is_dated_before() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    let (code, stream) = h.export("adult1", &["--since", "2030-03-05"]);
    assert_eq!(code, 0);
    assert_eq!(stream[0]["since"], "2030-03-05");
    assert_eq!(ids(&stream, "Observation"), ["stim-302-e2", "stim-302-p4"]);
    assert_eq!(ids(&stream, "Communication"), ["msg-501", "msg-502"]);
    assert_eq!(ids(&stream, "DocumentReference"), ["medication-instructions"]);
    // Cycles stay, since their values name them.
    assert_eq!(ids(&stream, "EpisodeOfCare").len(), 2);
}

#[test]
fn a_session_the_portal_ends_mid_export_ends_the_stream_incomplete() {
    let h = H::new(Scenario {
        expire_after: Some(3),
        ..Scenario::default()
    });
    h.signed_in("adult1");
    let (code, stream) = h.export("adult1", &[]);
    assert_eq!(code, 3);
    let end = trailer(&stream);
    assert_eq!(end["complete"], false);
    assert_eq!(end["error"]["exit_code"], 3);
}

#[test]
fn what_the_portal_does_not_serve_is_a_skip() {
    let h = H::new(Scenario {
        bad_pdf: true,
        ..Scenario::default()
    });
    h.signed_in("adult1");
    let (code, stream) = h.export("adult1", &[]);
    assert_eq!(code, 0);
    assert_eq!(ids(&stream, "Binary"), ["doc-401", "medication-instructions"]);
    let skipped = trailer(&stream)["skipped"].as_array().unwrap().clone();
    assert!(skipped.iter().any(|s| s["id"] == "doc-402"), "{skipped:?}");
    drop(h);

    let h = H::new(Scenario {
        documents_fail: true,
        no_medications: true,
        ..Scenario::default()
    });
    h.signed_in("adult1");
    let (code, stream) = h.export("adult1", &[]);
    assert_eq!(code, 0);
    assert!(ids(&stream, "DocumentReference").is_empty());
    assert!(ids(&stream, "MedicationRequest").is_empty());
    let skipped = trailer(&stream)["skipped"].as_array().unwrap().clone();
    assert!(skipped.iter().any(|s| s["code"] == "upstream"), "{skipped:?}");
}

#[test]
fn an_ended_token_is_exit_3_before_any_request() {
    let h = H::new(Scenario::default());
    h.signed_in_until("adult1", EARLIER);
    let (code, _) = h.export("adult1", &[]);
    assert_eq!(code, 3);
    assert_eq!(h.run(&["documents", "list", "--profile", "adult1"]), 3);
    assert_eq!(h.run(&["api", "patient/listPatientCycles", "--profile", "adult1"]), 3);
    assert!(h.stub.log().is_empty(), "{:?}", h.stub.log());
    // Status reads no portal without --check, and says it has ended.
    assert_eq!(h.run(&["auth", "status", "--profile", "adult1"]), 0);
}

#[test]
fn a_session_the_portal_dropped_reads_as_signed_out() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    assert_eq!(h.run(&["auth", "status", "--check", "--profile", "adult1"]), 0);
    h.stub.end_session();
    assert_eq!(h.run(&["documents", "list", "--profile", "adult1"]), 3);
    assert_eq!(h.run(&["auth", "status", "--check", "--profile", "adult1"]), 0);
    assert!(h.session("adult1").is_some(), "a refused read removes nothing");
}

#[test]
fn documents_list_and_download() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    assert_eq!(h.run(&["documents", "list", "--profile", "adult1"]), 0);
    let out = h.dir.join("docs");
    let out_s = out.display().to_string();
    assert_eq!(
        h.run(&["documents", "download", "doc-401", "--profile", "adult1", "-o", &out_s]),
        0
    );
    assert_eq!(std::fs::read(&out).unwrap(), common::pdf("lab report"));
    // A second write needs --overwrite.
    assert_eq!(
        h.run(&["documents", "download", "doc-401", "--profile", "adult1", "-o", &out_s]),
        2
    );
    let all = h.dir.join("all");
    let all_s = all.display().to_string();
    assert_eq!(
        h.run(&["documents", "download", "--all", "--profile", "adult1", "-o", &all_s]),
        0
    );
    let mut names: Vec<String> = std::fs::read_dir(&all)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["Example andrology report.pdf", "Example lab report.pdf"]);
    assert_eq!(h.run(&["documents", "download", "doc-999", "--profile", "adult1"]), 4);
    h.only_reads();
}

#[test]
fn api_sends_only_reads() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    assert_eq!(h.run(&["api", "patient/listPatientCycles", "--profile", "adult1"]), 0);
    assert_eq!(
        h.run(&["api", "/portal/patient/getPatientDocuments", "--profile", "adult1"]),
        0
    );
    for refused in [
        vec!["api", JOURNAL_WRITE, "--profile", "adult1"],
        vec!["api", "patient/deletePortalAccount", "--profile", "adult1"],
        vec!["api", "patient/getDocumentContent", "--profile", "adult1"],
        vec![
            "api",
            "patient/listPatientCycles",
            "--data",
            "{}",
            "--profile",
            "adult1",
        ],
        vec![
            "api",
            "patient/getPatientDocuments",
            "--data",
            "[1]",
            "--profile",
            "adult1",
        ],
    ] {
        assert_eq!(h.run(&refused), 2, "{refused:?}");
    }
    assert_eq!(h.stub.log().len(), 2);
    h.only_reads();
}

#[test]
fn orgs_show_checks_the_front_page_only() {
    let h = H::new(Scenario::default());
    let origin = h.stub.origin();
    assert_eq!(h.run(&["orgs", "show", &origin]), 0);
    assert_eq!(h.stub.log(), ["GET /"]);
    drop(h);
    let other = H::new(Scenario {
        not_artemis: true,
        ..Scenario::default()
    });
    assert_eq!(other.run(&["orgs", "show", &other.stub.origin()]), 4);
}

#[test]
fn a_sign_in_needs_the_browser_and_reaches_nothing_without_it() {
    let h = H::new(Scenario::default());
    assert_eq!(h.run(&["profiles", "add", "adult1"]), 0);
    let origin = h.stub.origin();
    assert_eq!(h.run(&["auth", "login", "--profile", "adult1", "--portal", &origin]), 2);
    assert!(h.stub.log().is_empty());
}

/// `auth reset`'s document is the family's `auth-reset/v1`: `entries_removed`,
/// with `sessions_removed` kept for this version (deprecated),
/// `ended_at_provider`, and the command to sign in again, which its text says
/// too.
#[test]
fn a_reset_says_the_shared_fields() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    h.signed_in("adult2");
    let v = artemis::auth::reset_done(&h.store()).unwrap();
    assert_eq!(v["schema"], "auth-reset/v1", "{v}");
    assert_eq!(v["entries_removed"], 2, "{v}");
    assert_eq!(v["sessions_removed"], v["entries_removed"], "{v}");
    assert_eq!(v["ended_at_provider"], false, "{v}");
    let remedy = "sign in again: `artemis auth login --browser --profile <NAME>`";
    assert_eq!(v["remedy"], remedy, "{v}");
    assert!(h.entries().is_empty());
    assert_eq!(
        artemis::auth::reset_text(&v),
        format!("reset: 2 stored session(s) and the vault's key removed, and the portal was not told; {remedy}")
    );
}

/// `auth key` returns its report's exit code through `run`: 0 for the key, 1
/// for a vault whose key is gone. It takes no `--profile`.
#[test]
fn auth_key_returns_its_code_through_run() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    assert_eq!(h.outcome(&["auth", "key", "--no-dialog"]).unwrap(), 0);
    h.keys.forget();
    assert_eq!(h.outcome(&["auth", "key", "--no-dialog"]).unwrap(), 1);
    let e = h.outcome(&["auth", "key", "--profile", "adult1"]).unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(e.to_string().contains("--profile"), "{e}");
}

#[test]
fn logout_profiles_and_reset() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    h.signed_in("adult2");
    assert_eq!(h.run(&["auth", "logout", "--profile", "adult1"]), 0);
    assert!(h.session("adult1").is_none());
    assert!(h.session("adult2").is_some());
    assert_eq!(h.run(&["profiles", "remove", "adult2", "--force"]), 0);
    assert!(h.entries().is_empty());
    h.signed_in("adult3");
    assert_eq!(h.run(&["auth", "reset", "--force"]), 0);
    assert!(h.session("adult3").is_none());
    assert!(
        h.stub.log().is_empty(),
        "logout and reset send nothing: {:?}",
        h.stub.log()
    );
}

/// A keychain that does not give the vault's key has lost nothing. A sign-in
/// stops before the session is read, also for a profile that has none beside
/// another's, and so does the removal of a leftover; `auth status` and a read
/// have the error, and nothing changes. `auth logout` and `profiles remove`
/// read no key, and stop only where nothing can be deleted.
#[test]
fn a_keychain_that_does_not_give_the_key_stops_with_nothing_changed() {
    let h = H::new(Scenario::default());
    for profile in ["adult1", "adult2"] {
        h.signed_in(profile);
    }
    let left = h.stored("adult2").storage().to_string();
    let gone = |c: &mut Config| Ok(c.profiles.remove(&name("adult2")));
    assert!(h.config_store().update(gone).unwrap());
    assert_eq!(h.run(&["profiles", "add", "adult3"]), 0);
    let portal = h.stub.origin();
    let commands = [
        [&h.login("adult1", &portal)[..], &["--overwrite"]].concat(),
        h.login("adult3", &portal),
        vec!["auth", "status", "--profile", "adult1"],
        vec!["patients", "list", "--profile", "adult1"],
        vec!["profiles", "leftovers"],
        vec!["profiles", "leftovers", "--remove", &left, "--force"],
    ];
    let logout = ["auth", "logout", "--profile", "adult1"];
    let remove = ["profiles", "remove", "adult1", "--force"];
    let state = || (h.entries(), std::fs::read(h.config()).unwrap(), h.stub.log().len());
    let before = state();
    let refusals = Refusal::ALL.map(Some).into_iter().chain([None]);
    for (how, code) in refusals.zip([1, 3, 3, 5]) {
        match how {
            Some(how) => h.keys.refuse(how),
            None => h.keys.cut_off(),
        }
        for command in &commands {
            let e = h.outcome(command).unwrap_err();
            assert_eq!(e.exit_code(), code, "{command:?}: {e}");
            assert!(e.key_not_given(), "{command:?}: {e}");
            assert_eq!(state(), before, "{command:?}");
        }
        if how.is_none() {
            assert_eq!((h.run(&logout), h.run(&remove)), (5, 5));
            assert_eq!(state(), before);
        }
        h.keys.reconnect();
    }
    h.keys.refuse(Refusal::Denied);
    let reads = h.keys.reads();
    assert_eq!((h.run(&logout), h.run(&remove)), (0, 0));
    assert_eq!(h.keys.reads(), reads, "a dialog");
    assert_eq!(h.entries().len(), 1);
    h.keys.reconnect();
    // The key read for the listing, bounded by `--wait`, serves the removal.
    let remove = ["profiles", "leftovers", "--remove", &left, "--force", "--wait", "5"];
    assert_eq!(h.run(&remove), 0);
    assert_eq!(h.keys.reads(), reads + 1);
    assert!(h.entries().is_empty());
}

/// With the vault's key lost, a sign-in and `auth status` name `auth reset`.
/// `auth logout` and `profiles remove` still work.
#[test]
fn a_lost_key_stops_a_sign_in_and_names_the_way_out() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    h.signed_in("adult2");
    h.keys.forget();
    let portal = h.stub.origin();
    let again = [&h.login("adult1", &portal)[..], &["--overwrite"]].concat();
    for command in [&again[..], &["auth", "status", "--profile", "adult1"]] {
        let e = h.outcome(command).unwrap_err();
        assert!(
            e.remedy().unwrap().starts_with("artemis auth reset"),
            "{command:?}: {e}"
        );
    }
    assert_eq!(h.run(&["auth", "logout", "--profile", "adult1"]), 0);
    assert_eq!(h.run(&["profiles", "remove", "adult2", "--force"]), 0);
    assert!(h.entries().is_empty());
}

/// A sign-in stores its session and the profile's settings together, and only
/// for the profile it started for: renamed meanwhile it is still that one,
/// and removed meanwhile, or added again under its name, nothing is stored.
#[test]
fn a_sign_in_stores_only_for_the_profile_it_started_for() {
    let h = H::new(Scenario::default());
    assert_eq!(h.run(&["profiles", "add", "adult1"]), 0);
    let portal = h.stub.origin();
    let meanwhile = |commands: &[&[&str]]| {
        for command in commands {
            assert_eq!(h.run(command), 0, "{command:?}");
        }
        Ok(handed_over(LATER))
    };
    let code = h.reading(&h.login("adult1", &portal), &|| {
        meanwhile(&[&["profiles", "rename", "adult1", "home"]])
    });
    assert_eq!(code.unwrap(), 0);
    assert_eq!(h.run(&["patients", "list", "--profile", "home"]), 0);
    let kept = h.entries();

    assert_eq!(h.run(&["profiles", "add", "adult1"]), 0);
    let again: &[&[&str]] = &[
        &["profiles", "remove", "adult1", "--force"],
        &["profiles", "add", "adult1"],
    ];
    let e = h.reading(&h.login("adult1", &portal), &|| meanwhile(again));
    assert!(e.is_err());
    assert_eq!(h.entries(), kept);
    assert_eq!(h.run(&["patients", "list", "--profile", "adult1"]), 3);
}

/// A label that has a session stays until a sign-out; without one it can
/// change.
#[test]
fn a_label_changes_after_a_sign_out_only() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    let portal = h.stub.origin();
    let other = [&h.login("adult1", &portal)[..], &["--overwrite", "--label", "kid1"]].concat();
    let sign_in = || h.reading(&other, &|| Ok(handed_over(LATER)));
    assert_eq!(sign_in().unwrap_err().exit_code(), 2);
    assert_eq!(h.run(&["auth", "logout", "--profile", "adult1"]), 0);
    assert_eq!(sign_in().unwrap(), 0);
    assert_eq!(h.entries().len(), 1);
}

/// What v0.1.3 stored (`fixtures/written-by-v0.1.3.json`) is read with no
/// sign-in and no new key. A rename moves none of it, and the config keeps the
/// shape v0.1.3 reads until then.
#[test]
fn what_v0_1_3_stored_works_without_a_new_sign_in() {
    let h = H::new(Scenario::default());
    let old: Value = serde_json::from_str(include_str!("fixtures/written-by-v0.1.3.json")).unwrap();
    std::fs::write(h.config(), old["config"].to_string()).unwrap();
    std::fs::create_dir_all(h.dir.join("vault")).unwrap();
    for (file, sealed) in old["vault"].as_object().unwrap() {
        let bytes = STANDARD.decode(sealed.as_str().unwrap()).unwrap();
        std::fs::write(h.dir.join("vault").join(file), bytes).unwrap();
    }
    let key = Secret::new(old["vault_key"].as_str().unwrap());
    h.keys.set("vault-key", &key).unwrap();
    let before = h.entries();
    assert_eq!(before.len(), 2);
    assert_eq!(h.run(&["patients", "list", "--profile", "adult1"]), 0);
    let raw = || std::fs::read_to_string(h.config()).unwrap();
    assert!(!raw().contains("storage_name"), "{}", raw());
    assert_eq!(h.run(&["profiles", "rename", "adult1", "home"]), 0);
    assert_eq!(h.run(&["patients", "list", "--profile", "home"]), 0);
    assert_eq!(h.entries(), before);
    assert_eq!(h.keys.writes(), 1, "the key stays the one that was there");
    // A profile added under the old name is another one, with no session.
    assert_eq!(h.run(&["profiles", "add", "adult1"]), 0);
    let e = h.outcome(&["patients", "list", "--profile", "adult1"]).unwrap_err();
    assert_eq!(e.reason(), Some(Reason::NoCredential));
}

#[test]
fn a_session_from_stdin_is_checked_and_kept() {
    let h = H::new(Scenario::default());
    assert_eq!(h.run(&["profiles", "add", "adult1"]), 0);
    let portal = h.stub.origin();
    let login = h.login("adult1", &portal);
    // A token the portal refuses is not kept, nor a shape that is no session,
    // which from stdin is the caller's: exit 2.
    let sign_in = |raw: &str| h.reading(&login, &|| Ok(Secret::new(raw)));
    let refused = serde_json::json!({ "t": common::token(EARLIER + 1), "d": common::DB_ID, "p": null });
    assert_eq!(sign_in(&refused.to_string()).unwrap_err().exit_code(), 3);
    assert_eq!(sign_in("{}").unwrap_err().exit_code(), 2);
    assert!(h.entries().is_empty());
    assert_eq!(h.stub.log(), ["POST patient/getPatientPreference"]);

    assert_eq!(sign_in(handed_over(LATER).expose()).unwrap(), 0);
    let stored = h.session("adult1").expect("stored");
    assert_eq!(stored.patient_id, Some(common::PATIENT_ID));
    assert_eq!(stored.db_id, common::DB_ID);
    assert_eq!(stored.expires_at.as_deref(), Some("2100-01-01T00:00:00Z"));
    // Another sign-in needs --overwrite, said before the session is read.
    assert_eq!(h.run(&login), 2);
}
