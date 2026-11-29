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

use artemis::app::{self, Config, Env, Given};
use artemis::auth::LoginSettings;
use artemis::cli::Cli;
use artemis::session::{Key, Session, SessionStore};
use clap::{CommandFactory, FromArgMatches};
use common::{Scenario, Stub, EARLIER, LATER};
use pk_cli_auth::vault::{MemoryKeys, Vault};
use pk_cli_config::profile::ProfileName;
use pk_cli_config::ConfigStore;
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
        // SAFETY: the tests in this file hold LOCK, so no other thread of
        // theirs reads the environment meanwhile.
        unsafe {
            std::env::remove_var("ARTEMIS_PROFILE");
        }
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
        let config = self.config().display().to_string();
        let mut full = vec!["artemis", "-q", "--config", &config];
        full.extend_from_slice(args);
        let m = Cli::command()
            .try_get_matches_from(&full)
            .unwrap_or_else(|e| panic!("{full:?}: {e}"));
        let cli = Cli::from_arg_matches(&m).unwrap();
        let vault_dir = self.dir.join("vault");
        let keys = self.keys.clone();
        let open = move || Ok(SessionStore::with_vault(Vault::new(keys.clone(), &vault_dir)));
        let env = Env {
            sessions: &open,
            hermetic: true,
        };
        match app::run(&cli, Given::of(&m), &env) {
            Ok(code) => code,
            Err(e) => e.exit_code(),
        }
    }

    fn store(&self) -> SessionStore {
        SessionStore::with_vault(Vault::new(self.keys.clone(), self.dir.join("vault")))
    }

    fn key(&self, profile: &str) -> Key {
        Key {
            profile: ProfileName::parse(profile).unwrap(),
            org: format!("127-0-0-1-{}", self.stub.port),
            patient: profile.into(),
        }
    }

    /// The profile, configured and holding the session a sign-in stores,
    /// its token ending at `exp`.
    fn signed_in_until(&self, profile: &str, exp: i64) {
        assert_eq!(self.run(&["profiles", "add", profile]), 0);
        let store = ConfigStore::new("artemis").with_override(Some(self.config()));
        let mut cfg: Config = store.load().unwrap();
        let name = ProfileName::parse(profile).unwrap();
        let settings = LoginSettings {
            portal: Some(self.stub.origin()),
            clinic: Some("Example Clinic".into()),
            label: Some(profile.into()),
        };
        cfg.profiles.set_settings(&name, &settings).unwrap();
        store.save(&cfg).unwrap();
        let session = artemis::auth::session_from(
            &self.stub.origin(),
            &Secret::new(
                serde_json::json!({
                    "t": common::token(exp),
                    "d": common::DB_ID,
                    "p": serde_json::json!({ "firstName": "Jane", "lastName": "Example" }).to_string(),
                })
                .to_string(),
            ),
            "2030-01-01T00:00:00Z",
        )
        .unwrap();
        self.store().put(&self.key(profile), &session).unwrap();
    }

    fn signed_in(&self, profile: &str) {
        self.signed_in_until(profile, LATER);
    }

    fn session(&self, profile: &str) -> Option<Session> {
        self.store().get(&self.key(profile)).unwrap()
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

#[test]
fn logout_profiles_and_reset() {
    let h = H::new(Scenario::default());
    h.signed_in("adult1");
    h.signed_in("adult2");
    assert_eq!(h.run(&["auth", "logout", "--profile", "adult1"]), 0);
    assert!(h.session("adult1").is_none());
    assert!(h.session("adult2").is_some());
    assert_eq!(h.run(&["profiles", "remove", "adult2", "--force"]), 0);
    assert!(h.session("adult2").is_none());
    h.signed_in("adult3");
    assert_eq!(h.run(&["auth", "reset", "--force"]), 0);
    assert!(h.session("adult3").is_none());
    assert!(
        h.stub.log().is_empty(),
        "logout and reset send nothing: {:?}",
        h.stub.log()
    );
}

#[test]
fn a_session_from_stdin_is_checked_and_kept() {
    let h = H::new(Scenario::default());
    assert_eq!(h.run(&["profiles", "add", "adult1"]), 0);
    let line = serde_json::json!({
        "t": common::token(LATER),
        "d": common::DB_ID,
        "p": serde_json::json!({ "firstName": "Jane", "lastName": "Example" }).to_string(),
    })
    .to_string();
    let raw = artemis::auth::read_stub_session(format!("{line}\n").as_bytes()).unwrap();
    let key = h.key("adult1");
    let kept = artemis::auth::keep_session(&h.store(), &key, &h.stub.origin(), &raw, true).unwrap();
    assert_eq!(kept.patient_id, Some(common::PATIENT_ID));
    assert_eq!(h.stub.log(), ["POST patient/getPatientPreference"]);
    let stored = h.session("adult1").expect("stored");
    assert_eq!(stored.db_id, common::DB_ID);
    assert_eq!(stored.expires_at.as_deref(), Some("2100-01-01T00:00:00Z"));

    // A token the portal refuses is not kept.
    let refused = serde_json::json!({ "t": common::token(EARLIER + 1), "d": common::DB_ID, "p": null }).to_string();
    let other = h.key("adult2");
    let e = artemis::auth::keep_session(&h.store(), &other, &h.stub.origin(), &Secret::new(refused), true)
        .err()
        .unwrap();
    assert_eq!(e.exit_code(), 3);
    assert!(h.store().get(&other).unwrap().is_none());
    // A shape that is not a session, from stdin, is the caller's: exit 2.
    let e = artemis::auth::keep_session(&h.store(), &other, &h.stub.origin(), &Secret::new("{}"), true)
        .err()
        .unwrap();
    assert_eq!(e.exit_code(), 2);
}
