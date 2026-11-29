//! The portal API's answers, as far as artemis reads them.
//!
//! Answers are plain JSON, a list or an object. Field names are the portal's
//! own (camelCase). Every field is optional and lenient about
//! its JSON type (a number where a string was seen, or the reverse), so a
//! field the portal drops or retypes empties one value instead of failing
//! the whole read; `tests/fixture_shapes.rs` pins the fields read here.

use serde::de::{self, Deserializer};
use serde::Deserialize;
use serde_json::Value;

/// A string, number or boolean as text; null and absent are `None`, and so
/// is an empty or all-blank string.
pub fn text<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) if s.trim().is_empty() => None,
        Value::String(s) => Some(s),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    })
}

/// A whole number, from a number or a numeric string.
pub fn int<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

/// A boolean, from a boolean, `0`/`1` or `"true"`/`"false"`.
pub fn flag<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Bool(b) => Some(b),
        Value::Number(n) => n.as_i64().map(|i| i != 0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

/// A list, empty when null or absent.
pub fn list<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

/// `patient/getPatientPreference`: the signed-in account.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preference {
    #[serde(default, deserialize_with = "int")]
    pub patient_id: Option<i64>,
    #[serde(default, deserialize_with = "int")]
    pub db_id: Option<i64>,
    #[serde(default, deserialize_with = "text")]
    pub username: Option<String>,
}

/// `patient/listPatientCycles`: one treatment cycle.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cycle {
    #[serde(default, deserialize_with = "int")]
    pub id: Option<i64>,
    #[serde(default, deserialize_with = "int")]
    pub cycle_number: Option<i64>,
    #[serde(default, deserialize_with = "text")]
    pub create_date: Option<String>,
}

/// `patient/getPatientCurrentCycle`: the current cycle with its monitoring
/// days.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentCycle {
    #[serde(default, deserialize_with = "int")]
    pub id: Option<i64>,
    #[serde(default, deserialize_with = "int")]
    pub cycle_number: Option<i64>,
    #[serde(default, deserialize_with = "text")]
    pub create_date: Option<String>,
    #[serde(default, deserialize_with = "list")]
    pub stim_rows: Vec<StimRow>,
    #[serde(default, deserialize_with = "list")]
    pub portal_embryo_results: Vec<Value>,
}

/// The lab values a monitoring day can carry, as the portal's app charts
/// them: the field, and what it measures.
pub const ANALYTES: &[(&str, &str)] = &[
    ("e2", "Estradiol"),
    ("lh", "Luteinizing hormone"),
    ("fsh", "Follicle stimulating hormone"),
    ("tsh", "Thyroid stimulating hormone"),
    ("p4", "Progesterone"),
    ("bhcg", "Beta hCG"),
];

/// One monitoring day of a cycle: its date, and a field per lab value
/// measured that day ([`ANALYTES`]).
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StimRow {
    #[serde(default, deserialize_with = "int")]
    pub id: Option<i64>,
    #[serde(default, deserialize_with = "int")]
    pub cycle_id: Option<i64>,
    #[serde(default, deserialize_with = "text")]
    pub stim_row_day: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub stim_row_date: Option<String>,
    /// Every other field, lab values among them.
    #[serde(flatten)]
    pub rest: serde_json::Map<String, Value>,
}

impl StimRow {
    /// The day's lab values: each analyte field with a value, as text.
    pub fn values(&self) -> Vec<(&'static str, &'static str, String)> {
        ANALYTES
            .iter()
            .filter_map(|(field, name)| {
                let text = match self.rest.get(*field)? {
                    Value::String(s) if !s.trim().is_empty() => s.trim().to_string(),
                    Value::Number(n) => n.to_string(),
                    _ => return None,
                };
                Some((*field, *name, text))
            })
            .collect()
    }
}

/// `patient/getPatientDocuments`: one document. The download call takes
/// the listed object back whole, so it is kept as read.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortalDocument {
    #[serde(default, deserialize_with = "int")]
    pub id: Option<i64>,
    #[serde(default, deserialize_with = "text")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub category: Option<String>,
    /// A MIME type (`application/pdf`).
    #[serde(default, rename = "type", deserialize_with = "text")]
    pub mime: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub created_time: Option<String>,
    #[serde(skip)]
    pub raw: Value,
}

/// The documents list, each with the object it was listed as.
pub fn documents(value: Value) -> Result<Vec<PortalDocument>, pk_cli_core::CliError> {
    let items: Vec<Value> = read(value, "documents")?;
    items
        .into_iter()
        .map(|raw| {
            let mut d: PortalDocument = read(raw.clone(), "a document")?;
            d.raw = raw;
            Ok(d)
        })
        .collect()
}

/// `message/getMyMessage`: `{"body", "apiVersion", "metadata"}`, `body`
/// being the message list as JSON text.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageEnvelope {
    #[serde(default, deserialize_with = "text")]
    pub body: Option<String>,
}

/// One portal message.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    #[serde(default, deserialize_with = "int")]
    pub id: Option<i64>,
    #[serde(default, deserialize_with = "text")]
    pub msg_subject: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub text_only_content: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub sender_first_name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub sender_last_name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub sender_type: Option<String>,
    /// Epoch milliseconds.
    #[serde(default, deserialize_with = "int")]
    pub msg_date_time: Option<i64>,
    #[serde(default, deserialize_with = "list")]
    pub sub_messages: Vec<Message>,
    #[serde(default, deserialize_with = "list")]
    pub attachments: Vec<Value>,
}

/// The messages in a `getMyMessage` answer, replies flattened after their
/// message.
/// The messages with the message each answers: the list's messages, then
/// each one's replies (`subMessages`), at any depth.
pub fn threads(value: Value) -> Result<Vec<(Message, Option<i64>)>, pk_cli_core::CliError> {
    let env: MessageEnvelope = read(value, "messages")?;
    let Some(body) = env.body.filter(|b| !b.trim().is_empty()) else {
        return Ok(Vec::new());
    };
    let list: Value = serde_json::from_str(&body)
        .map_err(|_| pk_cli_core::CliError::Upstream("the portal's message list is not JSON text".into()))?;
    let top: Vec<Message> = read(list, "messages")?;
    fn walk(mut m: Message, parent: Option<i64>, out: &mut Vec<(Message, Option<i64>)>) {
        let subs = std::mem::take(&mut m.sub_messages);
        let id = m.id;
        out.push((m, parent));
        for s in subs {
            walk(s, id.or(parent), out);
        }
    }
    let mut out = Vec::new();
    for m in top {
        walk(m, None, &mut out);
    }
    Ok(out)
}

/// The messages, replies flattened after the message they answer.
pub fn messages(value: Value) -> Result<Vec<Message>, pk_cli_core::CliError> {
    Ok(threads(value)?.into_iter().map(|(m, _)| m).collect())
}

/// `patient/getPatientMedicationInstructions`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MedicationInstructions {
    #[serde(default)]
    pub upcoming_instructions: Value,
}

pub fn read<T: de::DeserializeOwned>(value: Value, what: &str) -> Result<T, pk_cli_core::CliError> {
    serde_json::from_value(value).map_err(|e| {
        pk_cli_core::CliError::Upstream(format!(
            "the portal's answer for {what} is not the shape artemis reads ({})",
            fault(&e)
        ))
    })
}

/// What kind of fault a serde error is, without the value serde quotes.
fn fault(e: &serde_json::Error) -> &'static str {
    use serde_json::error::Category;
    match e.classify() {
        Category::Io => "an I/O error",
        Category::Syntax => "not JSON",
        Category::Data => "a field of another type",
        Category::Eof => "cut short",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_stim_row_names_its_lab_values_only() {
        let row: StimRow = serde_json::from_value(json!({
            "id": 1, "cycleId": 2, "stimRowDay": "3", "stimRowDate": "2030-01-05",
            "called": true, "x": 0, "fsh": "6.1", "e2": "", "lh": 4, "p4": null
        }))
        .unwrap();
        let v = row.values();
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].0, v[0].2.as_str()), ("lh", "4"));
        assert_eq!((v[1].0, v[1].2.as_str()), ("fsh", "6.1"));
    }

    #[test]
    fn messages_come_as_json_text_with_replies_flattened() {
        let body = json!([{ "id": 1, "msgSubject": "a", "subMessages": [{ "id": 2 }] }]).to_string();
        let m = messages(json!({ "body": body, "apiVersion": "V2", "metadata": "" })).unwrap();
        assert_eq!(m.iter().map(|m| m.id.unwrap()).collect::<Vec<_>>(), [1, 2]);
        assert!(messages(json!({ "body": null })).unwrap().is_empty());
        assert_eq!(messages(json!({ "body": "not json" })).unwrap_err().exit_code(), 5);
    }

    #[test]
    fn a_document_keeps_the_object_it_was_listed_as() {
        let d = documents(json!([{ "id": 7, "name": "r.pdf", "type": "application/pdf", "path": "p" }])).unwrap();
        assert_eq!(d[0].mime.as_deref(), Some("application/pdf"));
        assert_eq!(d[0].raw["path"], "p");
    }
}
