//! The fields artemis reads, pinned against the fixtures, so a rename in
//! the portal's answers fails here instead of quietly emptying a record.

mod common;

use artemis::model::{self, CurrentCycle, Cycle, MedicationInstructions, Preference};
use common::fixture;
use serde_json::Value;

fn json(name: &str) -> Value {
    serde_json::from_str(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn the_account() {
    let p: Preference = model::read(json("preference.json"), "x").unwrap();
    assert_eq!(p.patient_id, Some(101));
    assert_eq!(p.db_id, Some(1));
}

#[test]
fn cycles_and_their_monitoring_days() {
    let cycles: Vec<Cycle> = model::read(json("cycles.json"), "x").unwrap();
    assert_eq!(cycles.len(), 2);
    assert!(cycles
        .iter()
        .all(|c| c.id.is_some() && c.cycle_number.is_some() && c.create_date.is_some()));
    let current: CurrentCycle = model::read(json("current-cycle.json"), "x").unwrap();
    assert_eq!(current.id, Some(202));
    assert_eq!(current.stim_rows.len(), 3);
    let first = &current.stim_rows[0];
    assert_eq!(first.cycle_id, Some(202));
    assert_eq!(first.stim_row_date.as_deref(), Some("2030-03-02"));
    let fields: Vec<&str> = first.values().iter().map(|(f, _, _)| *f).collect();
    assert_eq!(fields, ["e2", "lh", "fsh"]);
    assert!(current.stim_rows[2].values().is_empty());
}

#[test]
fn documents_keep_the_object_their_download_posts() {
    let docs = model::documents(json("documents.json")).unwrap();
    assert_eq!(docs.len(), 2);
    let d = &docs[0];
    assert_eq!(d.id, Some(401));
    assert_eq!(d.category.as_deref(), Some("Lab Results"));
    assert_eq!(d.mime.as_deref(), Some("application/pdf"));
    assert!(d.created_time.is_some() && d.name.is_some());
    assert_eq!(d.raw["path"], "docs/401");
}

#[test]
fn messages_are_json_text_in_the_body() {
    let threads = model::threads(json("messages.json")).unwrap();
    let ids: Vec<(Option<i64>, Option<i64>)> = threads.iter().map(|(m, p)| (m.id, *p)).collect();
    assert_eq!(ids, [(Some(501), None), (Some(502), Some(501)), (Some(503), None)]);
    let (m, _) = &threads[0];
    assert!(m.msg_subject.is_some() && m.text_only_content.is_some());
    assert_eq!(m.sender_type.as_deref(), Some("PATIENT"));
    assert_eq!(m.msg_date_time, Some(2_222_222_222_222));
}

#[test]
fn medication_instructions_are_by_day_then_group() {
    let m: MedicationInstructions = model::read(json("medications.json"), "x").unwrap();
    let days = m.upcoming_instructions.as_object().unwrap();
    assert_eq!(days.len(), 1);
    let (_, groups) = days.iter().next().unwrap();
    for items in groups.as_object().unwrap().values() {
        for item in items.as_array().unwrap() {
            assert!(item["medicationName"].is_string() && item["id"].is_number());
        }
    }
    let empty: MedicationInstructions = model::read(json("medications-empty.json"), "x").unwrap();
    assert!(empty.upcoming_instructions.as_object().unwrap().is_empty());
}
