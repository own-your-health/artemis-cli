//! A stub Artemis portal on 127.0.0.1, answering from `tests/fixtures/portal`.
//!
//! It serves the portal's front page and every read artemis sends under
//! `/portal/`, and holds one session: the token [`token`] makes with
//! [`LATER`], and the database id [`DB_ID`]. A call without both answers
//! 403, as the real portal does. Every request is logged as `METHOD path`,
//! so a test can say what was and was not sent.

#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::Engine;
use serde_json::{json, Value};

pub const DB_ID: &str = "1";
pub const PATIENT_ID: i64 = 101;
/// 2100-01-01: a token that has not ended.
pub const LATER: i64 = 4_102_444_800;
/// 2001-01-01: a token that has.
pub const EARLIER: i64 = 978_307_200;

/// A JWT with the claims the portal's carry, unsigned (artemis never checks
/// the signature; the portal does).
/// The browser the stub's tokens name (`deviceId`): a read must carry it as
/// its user agent.
pub const DEVICE: &str = "dummy-device";

pub fn token(exp: i64) -> String {
    let b = |v: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
    let claims = json!({
        "sub": "jane@example.com",
        "aud": "portal",
        "iss": "artemis",
        "exp": exp,
        "patientId": PATIENT_ID,
        "dbId": 1,
        "tokenVersion": 1,
        "adminMode": false,
        "deviceId": DEVICE,
    });
    format!(
        "{}.{}.{}",
        b(br#"{"alg":"HS256","typ":"JWT"}"#),
        b(claims.to_string().as_bytes()),
        b(b"dummy-signature")
    )
}

/// A PDF small enough to read, whole enough to pass `verify_pdf`.
pub fn pdf(label: &str) -> Vec<u8> {
    format!("%PDF-1.4\n1 0 obj << /Type /Catalog >> endobj\n% {label}\ntrailer << /Root 1 0 R >>\n%%EOF\n").into_bytes()
}

pub fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/portal")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// What the stub answers, beyond the fixtures.
#[derive(Clone, Debug, Default)]
pub struct Scenario {
    /// The document list answers HTTP 500.
    pub documents_fail: bool,
    /// The second document is served as an HTML page instead of a PDF.
    pub bad_pdf: bool,
    /// The session ends after this many reads.
    pub expire_after: Option<usize>,
    /// The medication instructions are empty.
    pub no_medications: bool,
    /// The front page is not an Artemis portal's.
    pub not_artemis: bool,
}

#[derive(Default)]
struct State {
    held: bool,
    reads: usize,
    log: Vec<String>,
    bodies: Vec<(String, Value)>,
}

pub struct Stub {
    pub port: u16,
    state: Arc<Mutex<State>>,
}

impl Stub {
    pub fn start(scenario: Scenario) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            held: true,
            ..State::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let state = shared.clone();
                let scenario = scenario.clone();
                std::thread::spawn(move || {
                    let _ = serve(stream, &state, &scenario);
                });
            }
        });
        Stub { port, state }
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Every request, in order (`GET /`, `POST patient/getPatientDocuments`).
    pub fn log(&self) -> Vec<String> {
        self.state.lock().unwrap().log.clone()
    }

    pub fn bodies(&self, path: &str) -> Vec<Value> {
        self.state
            .lock()
            .unwrap()
            .bodies
            .iter()
            .filter(|(p, _)| p == path)
            .map(|(_, b)| b.clone())
            .collect()
    }

    /// The portal ends its session, as it does when the token is revoked.
    pub fn end_session(&self) {
        self.state.lock().unwrap().held = false;
    }
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &TcpStream) -> std::io::Result<Request> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h)?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body)?;
    Ok(Request {
        method,
        path,
        headers,
        body,
    })
}

fn respond(mut stream: &TcpStream, status: u16, ctype: &str, body: &[u8]) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

fn serve(stream: TcpStream, state: &Mutex<State>, scenario: &Scenario) -> std::io::Result<()> {
    let req = read_request(&stream)?;
    let json = "application/json";
    let call = req.path.strip_prefix("/portal/").map(str::to_string);
    let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    {
        let mut s = state.lock().unwrap();
        let shown = call.clone().unwrap_or_else(|| req.path.clone());
        s.log.push(format!("{} {shown}", req.method));
        s.bodies.push((shown, body.clone()));
    }
    let Some(call) = call else {
        if req.path == "/" && !scenario.not_artemis {
            return respond(&stream, 200, "text/html", fixture("front-page.html").as_bytes());
        }
        return respond(&stream, 200, "text/html", b"<html><title>Something else</title></html>");
    };
    let held = {
        let mut s = state.lock().unwrap();
        let want = format!("Bearer {}", token(LATER));
        let bearer = req.headers.get("authorization") == Some(&want);
        let db = req.headers.get("dbid").map(String::as_str) == Some(DB_ID);
        // The token names the browser it was made in; a read from another
        // agent is refused, as the portal does.
        let agent = req.headers.get("user-agent").map(String::as_str) == Some(DEVICE);
        s.reads += 1;
        if scenario.expire_after.is_some_and(|n| s.reads > n) {
            s.held = false;
        }
        s.held && bearer && db && agent
    };
    if !held {
        return respond(&stream, 403, json, br#"{"message":"Forbidden"}"#);
    }
    let answer = |name: &str| respond(&stream, 200, json, fixture(name).as_bytes());
    let file = |bytes: &[u8]| {
        let text = base64::engine::general_purpose::STANDARD.encode(bytes);
        respond(&stream, 200, json, text.as_bytes())
    };
    match (req.method.as_str(), call.as_str()) {
        ("POST", "patient/getPatientPreference") => answer("preference.json"),
        ("GET", "patient/listPatientCycles") => answer("cycles.json"),
        ("GET", "patient/getPatientCurrentCycle") => answer("current-cycle.json"),
        ("POST", "patient/getPatientDocuments") if scenario.documents_fail => {
            respond(&stream, 500, json, br#"{"message":"Internal error"}"#)
        }
        ("POST", "patient/getPatientDocuments") => answer("documents.json"),
        ("POST", "patient/getDocumentContent") if body["id"] == 401 => file(&pdf("lab report")),
        ("POST", "patient/getDocumentContent") if body["id"] == 402 && scenario.bad_pdf => {
            file(b"<html>an error page</html>")
        }
        ("POST", "patient/getDocumentContent") if body["id"] == 402 => file(&pdf("andrology report")),
        ("GET", "message/getMyMessage") => answer("messages.json"),
        // The portal reads the day as YYYY-MM-DD and fails on anything else.
        ("POST", "patient/getPatientMedicationInstructions")
            if !body["startDateStr"]
                .as_str()
                .is_some_and(|d| d.len() == 10 && &d[4..5] == "-" && &d[7..8] == "-") =>
        {
            respond(&stream, 500, json, br#"{"status":500,"error":"Internal Server Error"}"#)
        }
        ("POST", "patient/getPatientMedicationInstructions") if scenario.no_medications => {
            answer("medications-empty.json")
        }
        ("POST", "patient/getPatientMedicationInstructions") => answer("medications.json"),
        ("GET", "patient/listPatientInHouseEmbryoInventory") => answer("inventory.json"),
        ("GET", "patient/listPatientOutsideEmbryoInventory") | ("GET", "patient/listPatientSpermInventory") => {
            answer("empty-list.json")
        }
        ("GET", "artemisUser/getMyTeam") => answer("empty-list.json"),
        _ => respond(&stream, 404, json, br#"{"message":"Not found"}"#),
    }
}
