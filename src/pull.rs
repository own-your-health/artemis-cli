//! Reading a patient's records from the portal, and writing them as a
//! records-stream.
//!
//! The portal is read through [`Reader`], one read or download per call, so
//! a test can answer from fixtures. Every list is one read: the portal's
//! own app asks for each list whole, with no date or page parameter.

use std::collections::BTreeSet;
use std::io::Write;

use pk_cli_core::CliError;
use pk_med_records::stream::skip;
use pk_med_records::{Finished, Header, RecordsWriter, Skip};
use serde_json::{json, Value};

use crate::fhir::{self, Ctx, Doc};
use crate::model::{self, CurrentCycle, Cycle, MedicationInstructions, PortalDocument};
use crate::portal::{self, Read};

/// The portal, as a pull reads it.
pub trait Reader {
    /// One read: its JSON answer.
    fn read(&self, read: Read, body: &Value) -> Result<Value, CliError>;
    /// One document's bytes, from the object the document list gave.
    fn download(&self, document: &Value) -> Result<Vec<u8>, CliError>;
}

/// The day the medication instructions start from, as the portal's app
/// writes dates (`MM/DD/YYYY`).
pub fn medication_body(today: &str) -> Value {
    let us = match (today.get(0..4), today.get(5..7), today.get(8..10)) {
        (Some(y), Some(m), Some(d)) => format!("{m}/{d}/{y}"),
        _ => today.to_string(),
    };
    json!({ "startDateStr": us })
}

/// A document the portal lists, and the object its download posts back.
#[derive(Debug, Clone)]
pub struct Fetchable {
    /// `doc-<id>`.
    pub id: String,
    pub name: String,
    pub category: Option<String>,
    /// The day it is dated, when the portal dates it.
    pub date: Option<String>,
    pub mime: Option<String>,
    pub doc: PortalDocument,
}

/// The documents the portal lists.
pub fn documents(r: &dyn Reader) -> Result<Vec<Fetchable>, CliError> {
    let list = model::documents(r.read(portal::DOCUMENTS, &json!({}))?)?;
    Ok(list
        .into_iter()
        .filter_map(|d| {
            let id = d.id?;
            Some(Fetchable {
                id: format!("doc-{id}"),
                name: d
                    .name
                    .clone()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| format!("document-{id}")),
                category: d.category.clone(),
                date: d.created_time.as_deref().and_then(fhir::day),
                mime: d.mime.clone(),
                doc: d,
            })
        })
        .collect())
}

/// The extension a document's content type names, for the download check.
pub fn extension(mime: Option<&str>, name: &str) -> Option<&'static str> {
    match fhir::content_type(Some(name), None) {
        "application/pdf" => return Some("pdf"),
        "image/png" => return Some("png"),
        "image/jpeg" => return Some("jpg"),
        _ => {}
    }
    match mime.map(str::to_ascii_lowercase).as_deref() {
        Some("application/pdf") => Some("pdf"),
        Some("image/png") => Some("png"),
        Some("image/jpeg") | Some("image/jpg") => Some("jpg"),
        _ => None,
    }
}

/// A document's bytes, checked against what it says it is.
pub fn fetch_checked(r: &dyn Reader, f: &Fetchable) -> Result<(Vec<u8>, &'static str), CliError> {
    let bytes = r.download(&f.doc.raw)?;
    if bytes.is_empty() {
        return Err(CliError::NotFound("the portal served an empty file".into()));
    }
    let ext = extension(f.mime.as_deref(), &f.name);
    if let Some(ext) = ext {
        pk_cli_documents::verify_download(&bytes, Some(ext))?;
    }
    let ctype = match ext {
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg") => "image/jpeg",
        _ => fhir::content_type(Some(&f.name), Some(&bytes)),
    };
    Ok((bytes, ctype))
}

/// The patient's name and ids, from the stored session.
pub struct Who {
    pub patient_id: String,
    pub full_name: Option<String>,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
}

/// What a pull found, for the trailer's counts and the stderr summary.
#[derive(Debug, Default)]
pub struct Tally {
    /// Records left out by `--since`.
    pub before_since: u64,
}

/// One list's outcome: written, not offered, or failed (a skip).
fn list_or_skip<W: Write>(
    w: &mut RecordsWriter<W>,
    answer: Result<Value, CliError>,
    resource_type: &str,
    search: &str,
) -> Result<Option<Value>, CliError> {
    match answer {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.exit_code() == 4 => {
            w.skip(Skip::search(
                search,
                skip::UNSUPPORTED,
                format!("the portal does not offer {resource_type} records to this patient"),
            ));
            Ok(None)
        }
        Err(e) if e.exit_code() == 5 => {
            w.skip(Skip::search(search, skip::UPSTREAM, e.message().to_string()));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Whether a dated record is kept under `--since`; an undated one always is.
fn keep(since: Option<&str>, day: Option<&str>) -> bool {
    match (since, day) {
        (Some(s), Some(d)) => d >= s,
        _ => true,
    }
}

/// One document, fetched and checked, as a Binary; a failure is a skip.
fn fetch<W: Write>(
    r: &dyn Reader,
    w: &mut RecordsWriter<W>,
    f: &Fetchable,
) -> Result<Option<(Vec<u8>, &'static str)>, CliError> {
    match fetch_checked(r, f) {
        Ok(got) => Ok(Some(got)),
        Err(e) if e.is_auth() => Err(e),
        Err(e) => {
            let code = match e.exit_code() {
                4 => skip::NO_FILE,
                5 => skip::UPSTREAM,
                _ => skip::VERIFY_FAILED,
            };
            w.skip(Skip::resource(
                "DocumentReference",
                &f.id,
                code,
                format!("its file was not served: {}", e.message()),
            ));
            Ok(None)
        }
    }
}

/// The pull: the stream's header, then each list's resources, then the
/// trailer. An error after the header ends the stream with `complete:
/// false` and is handed back beside it; `Err` is a failure to write.
pub fn export<W: Write>(
    r: &dyn Reader,
    out: W,
    header: &Header,
    ctx: &Ctx,
    who: &Who,
    today: &str,
) -> Result<(Finished, Tally, Option<CliError>), CliError> {
    let mut w = RecordsWriter::start(out, header)?;
    let mut tally = Tally::default();
    let result = write_all(r, &mut w, header.since.as_deref(), ctx, who, today, &mut tally);
    let finished_at = crate::app::now_rfc3339();
    let finished = w.finish(finished_at, result.as_ref().err())?;
    Ok((finished, tally, result.err()))
}

fn write_all<W: Write>(
    r: &dyn Reader,
    w: &mut RecordsWriter<W>,
    since: Option<&str>,
    ctx: &Ctx,
    who: &Who,
    today: &str,
    tally: &mut Tally,
) -> Result<(), CliError> {
    let doc = Doc::new();
    let put = |w: &mut RecordsWriter<W>, v: &Value| -> Result<(), CliError> {
        w.resource(&doc.finish(v)?)?;
        Ok(())
    };
    put(
        w,
        &fhir::patient(
            ctx,
            &who.patient_id,
            who.full_name.as_deref(),
            who.first_name.as_deref(),
            who.last_name.as_deref(),
        ),
    )?;

    // Treatment cycles, each an EpisodeOfCare; kept whatever --since says,
    // since their lab values reference them.
    let mut episodes = BTreeSet::new();
    if let Some(v) = list_or_skip(w, r.read(portal::CYCLES, &json!({})), "cycle", portal::CYCLES.path)? {
        let cycles: Vec<Cycle> = model::read(v, "cycles")?;
        for c in &cycles {
            if let Some(e) = fhir::cycle_episode(ctx, c) {
                episodes.extend(c.id);
                put(w, &e)?;
            }
        }
    }

    // The current cycle's monitoring days: an Observation per lab value.
    if let Some(v) = list_or_skip(
        w,
        r.read(portal::CURRENT_CYCLE, &json!({})),
        "cycle",
        portal::CURRENT_CYCLE.path,
    )? {
        if !v.is_null() {
            let current: CurrentCycle = model::read(v, "the current cycle")?;
            if let Some(id) = current.id.filter(|id| !episodes.contains(id)) {
                let c = Cycle {
                    id: Some(id),
                    cycle_number: current.cycle_number,
                    create_date: current.create_date.clone(),
                };
                if let Some(e) = fhir::cycle_episode(ctx, &c) {
                    episodes.insert(id);
                    put(w, &e)?;
                }
            }
            for row in &current.stim_rows {
                let day = row.stim_row_date.as_deref().and_then(fhir::day);
                let values = row.values();
                if !keep(since, day.as_deref()) {
                    tally.before_since += values.len() as u64;
                    continue;
                }
                for (field, name, text) in &values {
                    if let Some(o) = fhir::stim_observation(ctx, &doc, current.id, row, field, name, text) {
                        put(w, &o)?;
                    }
                }
            }
        }
    }

    // Documents, each with its file.
    match documents(r) {
        Ok(list) => {
            for f in &list {
                if !keep(since, f.date.as_deref()) {
                    tally.before_since += 1;
                    continue;
                }
                let fetched = fetch(r, w, f)?;
                let named = fetched.as_ref().map(|(_, ctype)| (f.id.as_str(), *ctype));
                if let Some(d) = fhir::portal_document(ctx, &f.doc, named) {
                    put(w, &d)?;
                }
                if let Some((bytes, ctype)) = &fetched {
                    put(w, &fhir::binary(&f.id, ctype, bytes))?;
                }
            }
        }
        Err(e) => {
            list_or_skip(w, Err(e), "document", portal::DOCUMENTS.path)?;
        }
    }

    // Messages, each a Communication; a reply names the message it answers.
    if let Some(v) = list_or_skip(
        w,
        r.read(portal::MESSAGES, &json!({})),
        "message",
        portal::MESSAGES.path,
    )? {
        let mut seen = BTreeSet::new();
        for (m, parent) in model::threads(v)? {
            let Some(id) = m.id else { continue };
            if !seen.insert(id) {
                continue;
            }
            let sent = m.msg_date_time.and_then(fhir::from_millis);
            if !keep(since, sent.as_deref().map(|s| &s[..10])) {
                tally.before_since += 1;
                continue;
            }
            if let Some(c) = fhir::communication(ctx, &m, parent) {
                put(w, &c)?;
            }
        }
    }

    // Medication instructions.
    if let Some(v) = list_or_skip(
        w,
        r.read(portal::MEDICATIONS, &medication_body(today)),
        "medication",
        portal::MEDICATIONS.path,
    )? {
        if !v.is_null() {
            let m: MedicationInstructions = model::read(v, "medication instructions")?;
            let upcoming = &m.upcoming_instructions;
            if upcoming.as_object().is_some_and(|o| !o.is_empty()) {
                for req in fhir::medication_requests(ctx, upcoming) {
                    put(w, &req)?;
                }
                let bytes = serde_json::to_vec_pretty(upcoming)
                    .map_err(|e| CliError::Other(format!("writing the medication instructions: {e}")))?;
                put(
                    w,
                    &fhir::json_document(ctx, "medication-instructions", "Medication instructions", Some(today)),
                )?;
                put(w, &fhir::binary("medication-instructions", "application/json", &bytes))?;
            }
        }
    }

    // The cryo inventory: a Specimen per stored unit.
    for (read, list, kind) in [
        (portal::EMBRYOS_IN_HOUSE, "embryo-in-house", "Embryo"),
        (portal::EMBRYOS_OUTSIDE, "embryo-outside", "Embryo"),
        (portal::SPERM, "sperm", "Sperm"),
    ] {
        if let Some(v) = list_or_skip(w, r.read(read, &json!({})), "inventory", read.path)? {
            for (i, item) in v.as_array().into_iter().flatten().enumerate() {
                put(w, &fhir::specimen(ctx, list, kind, i, item))?;
            }
        }
    }
    Ok(())
}

/// The resource types a pull writes undated, so `--since` leaves them in.
pub const SINCE_UNBOUNDED: &[&str] = &["Patient", "EpisodeOfCare", "MedicationRequest", "Specimen"];
