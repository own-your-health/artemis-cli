//! The portal's records as FHIR R4 resources (records-stream/v1, method
//! `portal`).
//!
//! The portal is not a FHIR server, so every resource here is mapped, and
//! says so: `meta.source` is `artemis:portal` and `meta.tag` carries
//! [`TAG_MAPPED`]. Ids are the portal's own record numbers with a prefix per
//! kind (`cycle-`, `stim-`, `doc-`, `msg-`, ...), so a resource keeps its id
//! across runs and the store's same-resource merge works. Nothing claims a
//! profile (`meta.profile`).
//!
//! A result value the portal gives as a number keeps its spelling (`1.50`
//! stays `1.50`): see [`Doc`].

use base64::Engine;
use pk_cli_core::CliError;
use pk_med_records::RawResource;
use serde_json::{json, Map, Value};

use crate::model::{Cycle, Message, PortalDocument, StimRow};

pub const TAG_SYSTEM: &str = "https://github.com/own-your-health/artemis-cli/fhir/tag";
pub const TAG_MAPPED: &str = "mapped-from-artemis-portal";
pub const META_SOURCE: &str = "artemis:portal";
const CATEGORY_SYSTEM: &str = "http://terminology.hl7.org/CodeSystem/observation-category";
const LOINC: &str = "http://loinc.org";
const UCUM: &str = "http://unitsofmeasure.org";
/// The extension a cycle's lab value names its cycle with (medrec reads
/// it as the value's episode).
pub const EXT_EPISODE: &str = "http://hl7.org/fhir/StructureDefinition/workflow-episodeOfCare";

/// What every mapped resource of one pull shares.
pub struct Ctx {
    /// The portal's web address, the base of its local code systems.
    pub origin: String,
    /// `Patient/<id>`.
    pub patient: String,
    /// The clinic's name, in the user's own words, else the portal's host.
    pub clinic: String,
}

fn meta() -> Value {
    json!({
        "source": META_SOURCE,
        "tag": [{ "system": TAG_SYSTEM, "code": TAG_MAPPED, "display": "Mapped by artemis from an Artemis patient portal" }],
    })
}

/// A resource in the making. A decimal goes in as a token ([`Doc::decimal`])
/// that [`Doc::finish`] swaps for the number as the portal spelled it, since
/// `serde_json` would respell `1.50` as `1.5`.
pub struct Doc {
    token: String,
}

impl Default for Doc {
    fn default() -> Self {
        Doc::new()
    }
}

impl Doc {
    pub fn new() -> Doc {
        Doc {
            token: format!("\u{1}{}:", uuid::Uuid::new_v4().simple()),
        }
    }

    /// The JSON number `text`, when it is one FHIR's decimal allows.
    pub fn decimal(&self, text: &str) -> Option<Value> {
        is_decimal(text).then(|| Value::String(format!("{}{text}\u{1}", self.token)))
    }

    /// The resource's JSON text, its tokens replaced by their numbers.
    pub fn finish(&self, value: &Value) -> Result<RawResource, CliError> {
        let text = serde_json::to_string(value).map_err(|e| CliError::Other(format!("writing a resource: {e}")))?;
        let open = format!("\"{}", escaped(&self.token));
        let close = "\\u0001\"";
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(start) = rest.find(&open) {
            out.push_str(&rest[..start]);
            let after = &rest[start + open.len()..];
            let end = after
                .find(close)
                .ok_or_else(|| CliError::Other("a decimal token was cut short".into()))?;
            out.push_str(&after[..end]);
            rest = &after[end + close.len()..];
        }
        out.push_str(rest);
        RawResource::parse(&out).map_err(|e| CliError::Other(format!("a mapped resource does not read back: {e}")))
    }
}

/// `serde_json`'s spelling of the token's control character.
fn escaped(token: &str) -> String {
    token.replace('\u{1}', "\\u0001")
}

/// FHIR's decimal: `-?(0|[1-9][0-9]*)(\.[0-9]+)?`, at most 30 characters.
fn is_decimal(s: &str) -> bool {
    let body = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    s.len() <= 30
        && !int.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && (int == "0" || !int.starts_with('0'))
        && frac.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

// ------------------------------------------------------------------ dates

/// A FHIR `dateTime` from the portal's date text: kept with its time when
/// it carries an offset (ISO 8601), the day alone when it does not (a time
/// without a zone is not a FHIR dateTime), and `M/D/YYYY` as the day. The
/// .NET and portal placeholders (years before 1902) are no date.
pub fn datetime(s: &str) -> Option<String> {
    let s = s.trim();
    if let Some(day) = us_day(s) {
        return Some(day);
    }
    let day = s.get(..10)?;
    if !is_day(day) || day < "1902-01-01" {
        return None;
    }
    let Some(rest) = s.get(10..).filter(|r| !r.is_empty()) else {
        return Some(day.to_string());
    };
    let time = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' '))?;
    let (clock, zone) = split_zone(time);
    let Some(zone) = zone else {
        return Some(day.to_string());
    };
    let (hms, frac) = match clock.split_once('.') {
        Some((h, f)) => (h, Some(f)),
        None => (clock, None),
    };
    let hms = match hms.len() {
        5 => format!("{hms}:00"),
        8 => hms.to_string(),
        _ => return Some(day.to_string()),
    };
    let ok = hms.bytes().enumerate().all(|(i, b)| {
        if i == 2 || i == 5 {
            b == b':'
        } else {
            b.is_ascii_digit()
        }
    });
    if !ok || &hms[..2] > "23" || &hms[3..5] > "59" || &hms[6..8] > "60" {
        return Some(day.to_string());
    }
    let frac = frac
        .filter(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
        .map(|f| format!(".{}", &f[..f.len().min(9)]))
        .unwrap_or_default();
    Some(format!("{day}T{hms}{frac}{zone}"))
}

/// A FHIR `instant`: a [`datetime`] with its time and zone, else none.
pub fn instant(s: &str) -> Option<String> {
    datetime(s).filter(|d| d.len() > 10)
}

/// The day (`YYYY-MM-DD`) a date text names.
pub fn day(s: &str) -> Option<String> {
    datetime(s).map(|d| d[..10].to_string())
}

fn is_day(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        && ("01"..="12").contains(&&s[5..7])
        && ("01"..="31").contains(&&s[8..10])
}

/// `M/D/YYYY`, with anything after a space ignored.
fn us_day(s: &str) -> Option<String> {
    let date = s.split_whitespace().next()?;
    let mut parts = date.split('/');
    let (m, d, y) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || y.len() != 4 || m.is_empty() || m.len() > 2 || d.is_empty() || d.len() > 2 {
        return None;
    }
    let all_digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    if !(all_digits(m) && all_digits(d) && all_digits(y)) {
        return None;
    }
    let day = format!("{y}-{m:0>2}-{d:0>2}");
    (is_day(&day) && day.as_str() >= "1902-01-01").then_some(day)
}

/// A clock time and its zone (`Z`, `+hh:mm`, `-hh:mm`, `+hhmm`), the zone
/// normalized to `+hh:mm`.
fn split_zone(time: &str) -> (&str, Option<String>) {
    if let Some(clock) = time.strip_suffix('Z') {
        return (clock, Some("Z".into()));
    }
    let Some(pos) = time.rfind(['+', '-']) else {
        return (time, None);
    };
    let (clock, zone) = time.split_at(pos);
    let digits: String = zone[1..].chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) || &digits[..2] > "14" {
        return (time, None);
    }
    (clock, Some(format!("{}{}:{}", &zone[..1], &digits[..2], &digits[2..])))
}

// --------------------------------------------------------------- resources

fn set(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(v) = value {
        map.insert(key.to_string(), v);
    }
}

fn text_of(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The patient, with the name the sign-in answered.
pub fn patient(ctx: &Ctx, id: &str, full: Option<&str>, first: Option<&str>, last: Option<&str>) -> Value {
    let mut p = Map::new();
    p.insert("resourceType".into(), json!("Patient"));
    p.insert("id".into(), json!(id));
    p.insert("meta".into(), meta());
    p.insert(
        "identifier".into(),
        json!([{ "system": format!("{}/patient-id", ctx.origin), "value": id }]),
    );
    let mut name = Map::new();
    set(&mut name, "text", full.map(|s| json!(s)));
    set(&mut name, "family", last.map(|s| json!(s)));
    set(&mut name, "given", first.map(|s| json!([s])));
    if !name.is_empty() {
        p.insert("name".into(), json!([Value::Object(name)]));
    }
    Value::Object(p)
}

/// A time in epoch milliseconds as a FHIR `instant` (UTC).
pub fn from_millis(ms: i64) -> Option<String> {
    (ms > 0).then(|| pk_cli_core::dates::fmt_rfc3339(ms / 1000))
}

/// A treatment cycle as an EpisodeOfCare.
pub fn cycle_episode(ctx: &Ctx, c: &Cycle) -> Option<Value> {
    let id = c.id?;
    let mut e = Map::new();
    e.insert("resourceType".into(), json!("EpisodeOfCare"));
    e.insert("id".into(), json!(format!("cycle-{id}")));
    e.insert("meta".into(), meta());
    e.insert("status".into(), json!("active"));
    e.insert(
        "type".into(),
        json!([{ "text": match c.cycle_number { Some(n) => format!("Treatment cycle {n}"), None => "Treatment cycle".into() } }]),
    );
    e.insert("patient".into(), json!({ "reference": ctx.patient }));
    e.insert("managingOrganization".into(), json!({ "display": ctx.clinic }));
    set(
        &mut e,
        "period",
        c.create_date
            .as_deref()
            .and_then(datetime)
            .map(|d| json!({ "start": d })),
    );
    Some(Value::Object(e))
}

/// The LOINC code of an analyte the portal charts, where one is plain.
fn loinc(field: &str) -> Option<(&'static str, &'static str)> {
    Some(match field {
        "fsh" => ("15067-2", "Follitropin [Units/volume] in Serum or Plasma"),
        "lh" => ("10501-5", "Lutropin [Units/volume] in Serum or Plasma"),
        "e2" => ("2243-4", "Estradiol (E2) [Mass/volume] in Serum or Plasma"),
        "p4" => ("2839-9", "Progesterone [Mass/volume] in Serum or Plasma"),
        "tsh" => ("3016-3", "Thyrotropin [Units/volume] in Serum or Plasma"),
        "bhcg" => (
            "21198-7",
            "Choriogonadotropin.beta subunit [Units/volume] in Serum or Plasma",
        ),
        _ => return None,
    })
}

/// A unit as written after a value, as UCUM.
fn ucum(unit: &str) -> Option<&'static str> {
    Some(match unit.trim().to_ascii_lowercase().as_str() {
        "miu/ml" => "m[IU]/mL",
        "uiu/ml" | "µiu/ml" | "μiu/ml" => "u[IU]/mL",
        "iu/l" => "[IU]/L",
        "miu/l" => "m[IU]/L",
        "pg/ml" => "pg/mL",
        "ng/ml" => "ng/mL",
        "pmol/l" => "pmol/L",
        "nmol/l" => "nmol/L",
        _ => return None,
    })
}

/// One lab value of a monitoring day as an Observation: the analyte's
/// LOINC code, the value as the portal spelled it (with its unit when it
/// gives one), the day, and the cycle.
pub fn stim_observation(
    ctx: &Ctx,
    doc: &Doc,
    cycle: Option<i64>,
    row: &StimRow,
    field: &str,
    name: &str,
    text: &str,
) -> Option<Value> {
    let row_id = row.id?;
    let mut o = Map::new();
    o.insert("resourceType".into(), json!("Observation"));
    o.insert("id".into(), json!(format!("stim-{row_id}-{field}")));
    o.insert("meta".into(), meta());
    o.insert("status".into(), json!("final"));
    o.insert(
        "category".into(),
        json!([{ "coding": [{ "system": CATEGORY_SYSTEM, "code": "laboratory", "display": "Laboratory" }] }]),
    );
    let local = json!({ "system": format!("{}/analyte", ctx.origin), "code": field, "display": name });
    let coding = match loinc(field) {
        Some((code, display)) => json!([{ "system": LOINC, "code": code, "display": display }, local]),
        None => json!([local]),
    };
    o.insert("code".into(), json!({ "coding": coding, "text": name }));
    o.insert("subject".into(), json!({ "reference": ctx.patient }));
    set(
        &mut o,
        "effectiveDateTime",
        row.stim_row_date.as_deref().and_then(datetime).map(|d| json!(d)),
    );
    let (number, unit) = match text.split_once(char::is_whitespace) {
        Some((n, u)) => (n.trim(), Some(u.trim())),
        None => (text.trim(), None),
    };
    match doc.decimal(number) {
        Some(value) => {
            let mut q = Map::new();
            q.insert("value".into(), value);
            if let Some(u) = unit.filter(|u| !u.is_empty()) {
                q.insert("unit".into(), json!(u));
                if let Some(code) = ucum(u) {
                    q.insert("system".into(), json!(UCUM));
                    q.insert("code".into(), json!(code));
                }
            }
            o.insert("valueQuantity".into(), Value::Object(q));
        }
        None => {
            o.insert("valueString".into(), json!(text.trim()));
        }
    }
    if let Some(c) = cycle.or(row.cycle_id) {
        o.insert(
            "extension".into(),
            json!([{ "url": EXT_EPISODE, "valueReference": { "reference": format!("EpisodeOfCare/cycle-{c}") } }]),
        );
    }
    Some(Value::Object(o))
}

/// A document the portal lists, as a DocumentReference naming its Binary.
pub fn portal_document(ctx: &Ctx, d: &PortalDocument, binary: Option<(&str, &str)>) -> Option<Value> {
    let id = d.id?;
    let name = text_of(&d.name);
    let mut r = Map::new();
    r.insert("resourceType".into(), json!("DocumentReference"));
    r.insert("id".into(), json!(format!("doc-{id}")));
    r.insert("meta".into(), meta());
    r.insert("status".into(), json!("current"));
    set(&mut r, "type", text_of(&d.category).map(|c| json!({ "text": c })));
    r.insert("subject".into(), json!({ "reference": ctx.patient }));
    set(
        &mut r,
        "date",
        d.created_time.as_deref().and_then(instant).map(|s| json!(s)),
    );
    r.insert("custodian".into(), json!({ "display": ctx.clinic }));
    set(
        &mut r,
        "description",
        text_of(&d.description).or_else(|| name.clone()).map(|n| json!(n)),
    );
    let mut a = Map::new();
    if let Some((binary, ctype)) = binary {
        a.insert("contentType".into(), json!(ctype));
        a.insert("url".into(), json!(format!("Binary/{binary}")));
    }
    set(&mut a, "title", name.map(|n| json!(n)));
    set(
        &mut a,
        "creation",
        d.created_time.as_deref().and_then(datetime).map(|s| json!(s)),
    );
    r.insert("content".into(), json!([{ "attachment": Value::Object(a) }]));
    Some(Value::Object(r))
}

/// A message as a Communication: when it was sent, who sent it (the
/// patient, or the clinic's staff by name), the other side, and its words.
/// A reply names the message it answers (`inResponseTo`).
pub fn communication(ctx: &Ctx, m: &Message, parent: Option<i64>) -> Option<Value> {
    let id = m.id?;
    let mut c = Map::new();
    c.insert("resourceType".into(), json!("Communication"));
    c.insert("id".into(), json!(format!("msg-{id}")));
    c.insert("meta".into(), meta());
    c.insert("status".into(), json!("completed"));
    c.insert("subject".into(), json!({ "reference": ctx.patient }));
    set(&mut c, "topic", text_of(&m.msg_subject).map(|t| json!({ "text": t })));
    set(&mut c, "sent", m.msg_date_time.and_then(from_millis).map(|t| json!(t)));
    let from: Vec<String> = [&m.sender_first_name, &m.sender_last_name]
        .into_iter()
        .filter_map(text_of)
        .collect();
    let by_patient = m
        .sender_type
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("patient"));
    let clinic = json!({ "display": ctx.clinic });
    let patient = json!({ "reference": ctx.patient });
    let staff = if from.is_empty() {
        clinic.clone()
    } else {
        json!({ "display": from.join(" ") })
    };
    let (sender, recipient) = if by_patient {
        (patient, clinic)
    } else {
        (staff, patient)
    };
    c.insert("sender".into(), sender);
    c.insert("recipient".into(), json!([recipient]));
    if let Some(p) = parent {
        c.insert(
            "inResponseTo".into(),
            json!([{ "reference": format!("Communication/msg-{p}") }]),
        );
    }
    let mut payload = vec![json!({ "contentString": text_of(&m.text_only_content).unwrap_or_default() })];
    if !m.attachments.is_empty() {
        payload.push(json!({ "contentString": format!("{} attachment(s), not downloaded", m.attachments.len()) }));
    }
    c.insert("payload".into(), Value::Array(payload));
    Some(Value::Object(c))
}

/// One stored unit of the cryo inventory as a Specimen. The portal's item
/// fields are not documented, so the item is kept whole as its note.
pub fn specimen(ctx: &Ctx, list: &str, kind: &str, index: usize, item: &Value) -> Value {
    let pid = match item.get("id") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => format!("{index}"),
    };
    json!({
        "resourceType": "Specimen",
        "id": format!("cryo-{list}-{pid}"),
        "meta": meta(),
        "identifier": [{ "system": format!("{}/cryo-{list}", ctx.origin), "value": pid }],
        "type": { "text": kind },
        "subject": { "reference": ctx.patient },
        "note": [{ "text": item.to_string() }],
    })
}

/// The medication instructions as MedicationRequests. The portal answers
/// `{ <day>: { <group>: [ <instruction> ] } }`, as its medication page
/// reads it; each instruction names `medicationName` and an `id`, and
/// `am` or `pm` when it is for a time of day. Its other fields are kept in
/// the instructions' JSON document beside these.
pub fn medication_requests(ctx: &Ctx, upcoming: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let Some(days) = upcoming.as_object() else {
        return out;
    };
    for (day, groups) in days {
        let Some(groups) = groups.as_object() else { continue };
        for (group, items) in groups {
            let Some(items) = items.as_array() else { continue };
            for item in items {
                let Some(name) = item
                    .get("medicationName")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let item_id = match item.get("id") {
                    Some(Value::Number(n)) => n.to_string(),
                    Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                    _ => format!("{:x}", stable_hash(&format!("{group}|{item}"))),
                };
                let flag = |k: &str| item.get(k).and_then(Value::as_bool) == Some(true);
                let text = if flag("am") {
                    format!("{group}, AM")
                } else if flag("pm") {
                    format!("{group}, PM")
                } else {
                    group.clone()
                };
                let on = datetime(day);
                let mut m = Map::new();
                m.insert("resourceType".into(), json!("MedicationRequest"));
                m.insert(
                    "id".into(),
                    json!(format!("med-{:x}-{item_id}", stable_hash(day) & 0xffff_ffff)),
                );
                m.insert("meta".into(), meta());
                m.insert("status".into(), json!("active"));
                m.insert("intent".into(), json!("order"));
                m.insert("medicationCodeableConcept".into(), json!({ "text": name }));
                m.insert("subject".into(), json!({ "reference": ctx.patient }));
                set(&mut m, "authoredOn", on.clone().map(|d| json!(d)));
                let mut dose = Map::new();
                dose.insert("text".into(), json!(text));
                set(&mut dose, "timing", on.map(|d| json!({ "event": [d] })));
                m.insert("dosageInstruction".into(), json!([Value::Object(dose)]));
                out.push(Value::Object(m));
            }
        }
    }
    out
}

/// A document of the portal's own JSON, naming its Binary of the same id.
pub fn json_document(ctx: &Ctx, id: &str, title: &str, date: Option<&str>) -> Value {
    let mut d = Map::new();
    d.insert("resourceType".into(), json!("DocumentReference"));
    d.insert("id".into(), json!(id));
    d.insert("meta".into(), meta());
    d.insert("status".into(), json!("current"));
    d.insert("type".into(), json!({ "text": title }));
    d.insert("subject".into(), json!({ "reference": ctx.patient }));
    set(&mut d, "date", date.and_then(datetime).map(|s| json!(s)));
    d.insert("custodian".into(), json!({ "display": ctx.clinic }));
    d.insert("description".into(), json!(title));
    d.insert(
        "content".into(),
        json!([{ "attachment": { "contentType": "application/json", "url": format!("Binary/{id}"), "title": title } }]),
    );
    Value::Object(d)
}

/// FNV-1a: a stable id for an item the portal gives none.
fn stable_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A file's content type: from its name, else from its first bytes.
pub fn content_type(name: Option<&str>, bytes: Option<&[u8]>) -> &'static str {
    let ext = name
        .and_then(|n| n.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "tif" | "tiff" => "image/tiff",
        "heic" => "image/heic",
        "txt" => "text/plain",
        "htm" | "html" => "text/html",
        "rtf" => "application/rtf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        _ => match bytes.and_then(pk_cli_documents::sniff) {
            Some("pdf") => "application/pdf",
            Some("png") => "image/png",
            Some("jpg") | Some("jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("tiff") => "image/tiff",
            _ => "application/octet-stream",
        },
    }
}

/// A Binary: the file's bytes, base64.
pub fn binary(id: &str, content_type: &str, bytes: &[u8]) -> Value {
    json!({
        "resourceType": "Binary",
        "id": id,
        "meta": meta(),
        "contentType": content_type,
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}
