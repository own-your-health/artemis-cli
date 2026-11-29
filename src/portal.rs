//! The portal's API: `<origin>/portal/<area>/<call>`, JSON in and out, as
//! the portal's web app calls it.
//!
//! A session is the JWT the sign-in leaves in the tab's `sessionStorage`
//! (`jwtToken`) and the account's database id (`dbId`), sent on every call
//! as `authorization: Bearer <jwt>` and `dbid`. `docs/api.md` has the calls
//! and their traps.
//!
//! Only the reads in [`READS`] are ever sent; everything else is refused
//! before a request is made. Each call is one request, never retried.

use std::time::Duration;

use base64::Engine;
use pk_cli_core::{transport, CliError, Reason};
use pk_cli_secrets::Secret;
use serde_json::Value;

use crate::cli::BIN;

/// The web app's version the calls name, as the app sends it.
pub const APP_VERSION: &str = "1.6.7";
const TIMEOUT: Duration = Duration::from_secs(60);

/// How a read is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    /// A POST whose body the caller gives (`{}` when the call takes none).
    Post,
}

/// A read the portal's app makes: its path under `/portal/`, its method,
/// and the page the app sends it from (the `screenname` header).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Read {
    pub path: &'static str,
    pub method: Method,
    pub screen: &'static str,
}

const fn get(path: &'static str, screen: &'static str) -> Read {
    Read {
        path,
        method: Method::Get,
        screen,
    }
}

const fn post(path: &'static str, screen: &'static str) -> Read {
    Read {
        path,
        method: Method::Post,
        screen,
    }
}

pub const PREFERENCE: Read = post("patient/getPatientPreference", "calendar");
pub const CYCLES: Read = get("patient/listPatientCycles", "results");
pub const CURRENT_CYCLE: Read = get("patient/getPatientCurrentCycle", "results");
pub const DOCUMENTS: Read = post("patient/getPatientDocuments", "docs-and-images");
pub const DOCUMENT_CONTENT: Read = post("patient/getDocumentContent", "docs-and-images");
pub const MESSAGES: Read = get("message/getMyMessage", "messages");
pub const MEDICATIONS: Read = post("patient/getPatientMedicationInstructions", "medication");
pub const APPOINTMENTS: Read = post("appointment/getPatientAppointments", "calendar");
pub const TEAM: Read = get("artemisUser/getMyTeam", "my-team");
pub const CONSENTS: Read = post("patient/listPatientUnsignedConsents", "docs-and-images");
pub const EMBRYOS_IN_HOUSE: Read = get("patient/listPatientInHouseEmbryoInventory", "cryo-inventory");
pub const EMBRYOS_OUTSIDE: Read = get("patient/listPatientOutsideEmbryoInventory", "cryo-inventory");
pub const SPERM: Read = get("patient/listPatientSpermInventory", "cryo-inventory");
pub const ULTRASOUND_IMAGES: Read = post("patient/getPatientUssImageCollections", "docs-and-images");
pub const TRANSFER_IMAGES: Read = post("patient/getPatientTransferImageCollections", "docs-and-images");
pub const INTAKES: Read = post("patient/getPatientIntakes", "patient-forms");
pub const JOURNALS: Read = post("patient/getCycleJournals", "cycle-journal");
pub const TODAY: Read = post("patient/getTodaysData", "todays");

/// Every read artemis may send. Writes (a journal entry, an upload, a
/// signature, a password or account change) are not here, so they are
/// refused.
pub const READS: &[Read] = &[
    PREFERENCE,
    CYCLES,
    CURRENT_CYCLE,
    DOCUMENTS,
    DOCUMENT_CONTENT,
    MESSAGES,
    MEDICATIONS,
    APPOINTMENTS,
    TEAM,
    CONSENTS,
    EMBRYOS_IN_HOUSE,
    EMBRYOS_OUTSIDE,
    SPERM,
    ULTRASOUND_IMAGES,
    TRANSFER_IMAGES,
    INTAKES,
    JOURNALS,
    TODAY,
];

/// The read a path names, with or without a leading `/portal/` or `/`.
pub fn check_read(path: &str) -> Result<Read, CliError> {
    let p = path.trim();
    let p = p.strip_prefix('/').unwrap_or(p);
    let p = p.strip_prefix("portal/").unwrap_or(p);
    READS.iter().copied().find(|r| r.path == p).ok_or_else(|| {
        CliError::Usage(format!(
            "`{p}` is not one of the portal reads artemis sends; `{BIN} api --help` lists them (writes are never sent)"
        ))
    })
}

/// The browser a portal token was made in: its `deviceId` claim, the user
/// agent the page sent. Every read with the token carries it.
pub fn device(token: &Secret) -> Option<String> {
    let claims = crate::auth::claims(token.expose())?;
    let agent = claims.get("deviceId")?.as_str()?.trim();
    (!agent.is_empty() && reqwest::header::HeaderValue::from_str(agent).is_ok()).then(|| agent.to_string())
}

/// `read` as the portal's page sends it, for a capture to run inside the
/// signed-in tab: once per page, asynchronously, with a 10-second limit.
/// `token` and `db` are names of JavaScript variables holding the session.
/// The script leaves the answer's status in `window.__artemisCheck` (`0`
/// when nothing answered) and is the same request `Api` sends, but from
/// the browser, which supplies its own user agent.
pub fn page_request(read: Read, token: &str, db: &str) -> String {
    let method = match read.method {
        Method::Get => "GET",
        Method::Post => "POST",
    };
    let body = match read.method {
        Method::Get => "null",
        Method::Post => "'{}'",
    };
    format!(
        "if (window.__artemisCheck === undefined) {{ window.__artemisCheck = null; \
         const x = new XMLHttpRequest(); x.open('{method}', '/portal/{path}', true); x.timeout = 10000; \
         x.setRequestHeader('authorization', 'Bearer ' + {token}); \
         x.setRequestHeader('dbid', {db}); \
         x.setRequestHeader('appversion', '{APP_VERSION}'); \
         x.setRequestHeader('screenname', '{screen}'); \
         x.setRequestHeader('content-type', 'application/json'); \
         x.setRequestHeader('accept', 'application/json, text/plain, */*'); \
         x.onloadend = () => {{ window.__artemisCheck = x.status; }}; \
         x.send({body}); }}",
        path = read.path,
        screen = read.screen,
    )
}

/// A session, as stored and sent.
pub struct Auth {
    pub token: Secret,
    pub db_id: String,
}

/// A portal by its web address: `https://<host>`, or `http` to this machine
/// (a test's stub).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalAddress {
    /// Scheme and host (and port), no trailing slash.
    pub origin: String,
    /// The host with `.` and `:` as `-`: the organization's id and the
    /// vault entry's middle part.
    pub slug: String,
}

impl PortalAddress {
    /// A portal from its host or URL.
    pub fn parse(input: &str) -> Result<PortalAddress, CliError> {
        let input = input.trim();
        if input.is_empty() {
            return Err(CliError::Usage("the portal is empty".into()));
        }
        let url = if input.contains("://") {
            input.to_string()
        } else if input.contains('.') || input.contains(':') {
            format!("https://{input}")
        } else {
            return Err(CliError::Usage(format!(
                "`{input}` is not a portal: give its host or its https URL"
            )));
        };
        transport::require_secure_url(&url)?;
        let (scheme, rest) = url.split_once("://").expect("checked above");
        let authority = rest
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if authority.is_empty() || authority.contains('@') {
            return Err(CliError::Usage("the portal's address has no host".into()));
        }
        Ok(PortalAddress {
            origin: format!("{}://{authority}", scheme.to_ascii_lowercase()),
            slug: authority.replace(['.', ':'], "-"),
        })
    }
}

fn client() -> Result<reqwest::blocking::Client, CliError> {
    reqwest::blocking::Client::builder()
        .timeout(TIMEOUT)
        .redirect(transport::same_host_redirects())
        .user_agent(format!("{BIN}/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| CliError::Other(format!("building the HTTP client: {e}")))
}

/// Whether the page at `address` is an Artemis patient portal: one GET of
/// its front page, no credential.
pub fn probe(address: &PortalAddress) -> Result<bool, CliError> {
    let resp = client()?
        .get(format!("{}/", address.origin))
        .send()
        .map_err(|e| net_error(&e))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(CliError::Upstream(format!("{} answered HTTP {status}", address.origin)));
    }
    let text = resp.text().unwrap_or_default();
    Ok(text.contains("Artemis Patient Portal") || text.contains("REACT_APP_API_URL"))
}

/// The portal, as a session reads it.
pub struct Api {
    origin: String,
    http: reqwest::blocking::Client,
}

impl Api {
    pub fn new(origin: &str) -> Result<Api, CliError> {
        transport::require_secure_url(origin)?;
        Ok(Api {
            origin: origin.trim_end_matches('/').to_string(),
            http: client()?,
        })
    }

    fn send(&self, auth: &Auth, read: Read, body: &Value) -> Result<(u16, String), CliError> {
        let url = format!("{}/portal/{}", self.origin, read.path);
        let req = match read.method {
            Method::Get => self.http.get(&url),
            Method::Post => self.http.post(&url).body(body.to_string()),
        };
        // The portal's token names the browser it was made in (`deviceId`, the
        // user agent), and a read must come from that same agent.
        let req = match device(&auth.token) {
            Some(agent) => req.header(reqwest::header::USER_AGENT, agent),
            None => req,
        };
        let resp = req
            .header("authorization", format!("Bearer {}", auth.token.expose()))
            .header("dbid", &auth.db_id)
            .header("appversion", APP_VERSION)
            .header("screenname", read.screen)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/plain, */*")
            .send()
            .map_err(|e| net_error(&e))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .map_err(|_| CliError::Upstream(format!("{} answered HTTP {status}, cut short", read.path)))?;
        Ok((status, text))
    }

    /// One read, its JSON answer.
    pub fn read(&self, auth: &Auth, read: Read, body: &Value) -> Result<Value, CliError> {
        let (status, text) = self.send(auth, read, body)?;
        answer(read.path, status, &text)
    }

    /// One document's bytes: the listed object posted back, answered as
    /// base64 text.
    pub fn download(&self, auth: &Auth, document: &Value) -> Result<Vec<u8>, CliError> {
        let (status, text) = self.send(auth, DOCUMENT_CONTENT, document)?;
        if !(200..300).contains(&status) {
            return Err(failure(DOCUMENT_CONTENT.path, status, &text));
        }
        decode_file(&text)
    }
}

/// A download's answer: base64 text, perhaps JSON-quoted.
pub fn decode_file(text: &str) -> Result<Vec<u8>, CliError> {
    let t = text.trim();
    let t = t.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(t);
    if t.is_empty() {
        return Err(CliError::NotFound("the portal served the document empty".into()));
    }
    let clean: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(clean.as_bytes())
        .map_err(|_| CliError::Upstream("the portal's document is not the base64 text artemis reads".into()))
}

/// A read's answer: the JSON, or the error its status says.
pub fn answer(path: &str, status: u16, text: &str) -> Result<Value, CliError> {
    if !(200..300).contains(&status) {
        return Err(failure(path, status, text));
    }
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text).map_err(|_| {
        if text.trim_start().starts_with('<') {
            // The app's page instead of JSON: the request did not reach the
            // API as signed in.
            signed_out()
        } else {
            CliError::Upstream(format!("{path} answered HTTP {status} with something that is not JSON"))
        }
    })
}

fn failure(path: &str, status: u16, text: &str) -> CliError {
    match status {
        401 | 403 => signed_out(),
        404 => CliError::NotFound(format!("{path} answered 404")),
        429 => CliError::Upstream(format!("{path} answered 429: the portal asks to slow down")),
        _ => {
            let said = one_line(text);
            if said.is_empty() || said.starts_with('<') {
                CliError::Upstream(format!("{path} answered HTTP {status}"))
            } else {
                CliError::Upstream(format!("{path} answered HTTP {status}: {said}"))
            }
        }
    }
}

/// The portal no longer accepts the session.
pub fn signed_out() -> CliError {
    CliError::Auth("the portal no longer accepts the stored session".into())
        .because(Reason::CredentialRefused)
        .with_remedy(format!(
            "sign in again: `{BIN} auth login --browser --overwrite --profile <NAME>`"
        ))
}

fn net_error(e: &reqwest::Error) -> CliError {
    let host = e.url().and_then(|u| u.host_str()).unwrap_or("the portal").to_string();
    let what = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect"
    } else if e.is_redirect() {
        "was redirected somewhere artemis does not follow"
    } else {
        "failed"
    };
    CliError::Upstream(format!("the request to {host} {what}"))
}

/// One line, at most 200 characters, of what the portal said.
fn one_line(s: &str) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 200 {
        format!("{}…", flat.chars().take(200).collect::<String>())
    } else {
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_names_the_agent_its_reads_carry() {
        let b = |v: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
        let with = format!("{}.{}.sig", b("{}"), b(r#"{"deviceId":"Mozilla/5.0 Example"}"#));
        assert_eq!(device(&Secret::new(with)).as_deref(), Some("Mozilla/5.0 Example"));
        let without = format!("{}.{}.sig", b("{}"), b(r#"{"patientId":1}"#));
        assert_eq!(device(&Secret::new(without)), None);
        let js = page_request(PREFERENCE, "t", "d");
        assert!(js.contains("'/portal/patient/getPatientPreference', true") && js.contains("x.timeout = 10000"));
    }

    #[test]
    fn a_portal_is_an_https_host() {
        let p = PortalAddress::parse("portal.example.org").unwrap();
        assert_eq!(p.origin, "https://portal.example.org");
        assert_eq!(p.slug, "portal-example-org");
        assert_eq!(
            PortalAddress::parse("https://Portal.Example.org/login").unwrap().origin,
            "https://portal.example.org"
        );
        assert_eq!(PortalAddress::parse("http://127.0.0.1:9").unwrap().slug, "127-0-0-1-9");
        for bad in ["", "portal", "http://portal.example.org", "https://someone@example.com"] {
            assert_eq!(PortalAddress::parse(bad).unwrap_err().exit_code(), 2, "{bad}");
        }
    }

    #[test]
    fn only_reads_are_sent() {
        assert_eq!(check_read("/portal/patient/getPatientDocuments").unwrap(), DOCUMENTS);
        assert_eq!(check_read("message/getMyMessage").unwrap().method, Method::Get);
        for write in [
            "patient/submitCycleJournal",
            "patient/fileUpload",
            "patient/deletePortalAccount",
            "patient/getDocusignUrl",
            "patient/changePatientPassword",
            "login/authenticate",
        ] {
            assert_eq!(check_read(write).unwrap_err().exit_code(), 2, "{write}");
        }
    }

    #[test]
    fn refused_and_ended_sessions_are_exit_3() {
        for status in [401, 403] {
            assert_eq!(answer("x", status, "").unwrap_err().exit_code(), 3);
        }
        assert_eq!(answer("x", 200, "<!doctype html>").unwrap_err().exit_code(), 3);
        assert_eq!(answer("x", 404, "").unwrap_err().exit_code(), 4);
        assert_eq!(answer("x", 500, "boom").unwrap_err().exit_code(), 5);
        assert!(answer("x", 200, "").unwrap().is_null());
    }

    #[test]
    fn a_document_is_base64_text() {
        assert_eq!(decode_file("JVBERi0=").unwrap(), b"%PDF-");
        assert_eq!(decode_file("\"JVBE\nRi0=\"").unwrap(), b"%PDF-");
        assert_eq!(decode_file("").unwrap_err().exit_code(), 4);
        assert_eq!(decode_file("{not base64}").unwrap_err().exit_code(), 5);
    }
}
