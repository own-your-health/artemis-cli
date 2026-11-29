//! `auth login`, `auth status`, `auth logout`, `auth reset`, and what
//! `profiles remove` removes: a portal session per profile, kept through
//! [`SessionStore`].
//!
//! The sign-in happens on the portal's own page, in Chrome with the
//! profile's own kept browser profile, so one account's window never opens
//! signed in as another: the password, the reCAPTCHA the page runs and the
//! one-time code all stay on the portal's page. Once the page has signed in,
//! the capture reads the session the page keeps in its tab's
//! `sessionStorage` and closes the window. Whoever fills the page (a person,
//! or an agent driving the window's DevTools port) never hands artemis the
//! password, and artemis never stores it. In a hermetic run
//! ([`Env::hermetic`]: `ARTEMIS_KEYCHAIN_SERVICE` set, or a test), nothing
//! touches the real browser profiles.

use base64::Engine;
use pk_cli_auth::{AuthLogin, AuthMethod, AuthStatus};
use pk_cli_browser::{BrowserError, Capture, HostRule, Launch};
use pk_cli_config::profile::ProfileName;
use pk_cli_core::{dates, output, CliError, Reason};
use pk_cli_secrets::Secret;
use serde_json::{json, Value};

use crate::app::Env;
use crate::cli::{LoginCmd, BIN};
use crate::portal::{self, Api, PortalAddress};
use crate::session::{Key, Session, SessionStore, KEYCHAIN_SERVICE_ENV};

/// What a profile's config says about its login.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct LoginSettings {
    /// The portal's web address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portal: Option<String>,
    /// The clinic's name, in the user's own words (`--clinic`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clinic: Option<String>,
    /// The user's own label for the patient.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl LoginSettings {
    /// The vault entry of the profile's session, once it has signed in.
    pub fn key(&self, profile: &ProfileName) -> Option<Key> {
        let portal = PortalAddress::parse(self.portal.as_deref()?).ok()?;
        Some(Key {
            profile: profile.clone(),
            org: portal.slug,
            patient: self.label.clone().unwrap_or_else(|| profile.to_string()),
        })
    }
}

/// A label names a person in the user's own words (`adult1`), never read from a
/// record: short, printable, no spaces.
pub fn check_label(label: &str) -> Result<(), CliError> {
    let ok =
        !label.is_empty() && label.len() <= 40 && label.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if ok {
        Ok(())
    } else {
        Err(CliError::Usage(
            "a label is up to 40 letters, digits, `-`, `_` or `.` (`adult1`, `child1`)".into(),
        ))
    }
}

/// The sign-in's outcome, for the caller to store with the profile.
pub struct LoggedIn {
    pub settings: LoginSettings,
}

pub fn login(
    cmd: &LoginCmd,
    profile: &ProfileName,
    stored: &LoginSettings,
    env: &Env,
    json: bool,
    quiet: bool,
) -> Result<LoggedIn, CliError> {
    // Flags first: a refused combination reaches neither the keychain nor
    // the portal.
    if !cmd.browser.browser && !cmd.session_stdin {
        return Err(CliError::Usage(format!(
            "the portal signs in on its own page (a reCAPTCHA and a one-time code): pass --browser; \
             `{BIN} auth login --help`"
        )));
    }
    if let Some(label) = &cmd.label {
        check_label(label)?;
    }
    let address = match (cmd.portal.as_deref(), stored.portal.as_deref()) {
        (Some(given), Some(kept)) => {
            let given = PortalAddress::parse(given)?;
            let kept = PortalAddress::parse(kept)?;
            if given != kept {
                return Err(CliError::Usage(format!(
                    "profile `{profile}` signs in to {}; a login at another portal is another profile \
                     (`{BIN} profiles add <NAME>`)",
                    kept.origin
                )));
            }
            given
        }
        (Some(given), None) => PortalAddress::parse(given)?,
        (None, Some(kept)) => PortalAddress::parse(kept)?,
        (None, None) => {
            return Err(CliError::Usage(format!(
                "profile `{profile}` has not signed in yet: pass --portal <PORTAL> (the portal's host)"
            )))
        }
    };
    if cmd.session_stdin && !address.origin.starts_with("http://") {
        return Err(CliError::Usage(
            "--session-stdin is for a stub portal on this machine only; a real portal signs in with --browser".into(),
        ));
    }
    let label = cmd
        .label
        .clone()
        .or_else(|| stored.label.clone())
        .unwrap_or_else(|| profile.to_string());
    check_label(&label)?;
    if stored.label.as_deref().is_some_and(|l| l != label) {
        return Err(CliError::Usage(format!(
            "profile `{profile}` keeps its sign-in as `{}`; `{BIN} auth logout --profile {profile}` first to \
             change the label",
            stored.label.as_deref().unwrap_or_default()
        )));
    }
    let key = Key {
        profile: profile.clone(),
        org: address.slug.clone(),
        patient: label.clone(),
    };
    let store = (env.sessions)()?;
    // Before the window opens, so no one-time code is spent on a session
    // that would not be stored.
    let previous = match store.get(&key) {
        Ok(found) => found,
        Err(e) if e.reason() == Some(Reason::CredentialUnreadable) => None,
        Err(e) => return Err(e),
    };
    if previous.is_some() && !cmd.overwrite {
        return Err(CliError::Usage(format!(
            "a portal session is already stored for profile `{profile}`; pass --overwrite to sign in again \
             (`{BIN} auth status --check --profile {profile}` says whether the portal still accepts it)"
        )));
    }
    let raw = if cmd.session_stdin {
        read_stub_session(std::io::stdin())?
    } else {
        browser_session(profile, &address, cmd.browser.fresh_profile, env.hermetic, quiet)?
    };
    let session = keep_session(&store, &key, &address.origin, &raw, cmd.session_stdin).inspect_err(|e| {
        // Exit 3 here is the portal refusing artemis's check of the session.
        if e.exit_code() == 3 && !quiet {
            if let Some(note) = capture_note(&raw) {
                eprintln!("the portal refused artemis's check of the session; {note}");
            }
            if let Ok(v) = serde_json::from_str::<Value>(raw.expose()) {
                let token = v["t"].as_str().map(|t| Secret::new(t.trim_matches('"').to_string()));
                if token.is_some_and(|t| portal::device(&t).is_none()) {
                    eprintln!(
                        "the session's token names no browser artemis can send as its user agent (`deviceId`), so the check went as `{BIN}/{}`",
                        env!("CARGO_PKG_VERSION")
                    );
                }
            }
        }
    })?;
    if !quiet {
        eprintln!(
            "portal session stored for profile `{profile}` ({}){}",
            address.origin,
            session
                .expires_at
                .as_deref()
                .map(|e| format!("; it ends {e}"))
                .unwrap_or_default()
        );
    }
    if json {
        output::json(&AuthLogin::stored(true).to_json());
    }
    Ok(LoggedIn {
        settings: LoginSettings {
            portal: Some(address.origin),
            clinic: cmd.clinic.clone().or_else(|| stored.clinic.clone()),
            label: Some(label),
        },
    })
}

/// The pages a signed-in patient lands on. The session is taken only on
/// one of them: on the way there the page passes through others (the
/// access code, the terms, an account choice) whose token is not yet the
/// session's.
const SIGNED_IN_PAGES: &str = "['/calendar', '/todays', '/results', '/docs-and-images']";

/// Read in the tab once it shows a signed-in page: the session, the page it
/// was taken on (`at`), and the status the page's own account read answered
/// (`inpage`, `0` when nothing answered). That read is `portal::PREFERENCE`
/// as `portal::page_request` sends it, once per page; the session is handed
/// over when its answer is in. It tells a refusal of artemis's own check
/// from a session that was not yet whole.
fn storage_expression() -> String {
    format!(
        "(() => {{ const at = location.pathname; \
         if (!{SIGNED_IN_PAGES}.includes(at)) return null; \
         const t = sessionStorage.getItem('jwtToken'); \
         const d = sessionStorage.getItem('dbId'); \
         if (!t || !d || t === 'null') return null; \
         {request} \
         if (window.__artemisCheck === null) return null; \
         return JSON.stringify({{ t: t, d: d, p: sessionStorage.getItem('patientData'), at: at, inpage: window.__artemisCheck }}); }})()",
        request = portal::page_request(portal::PREFERENCE, "t", "d"),
    )
}

/// What the capture says about where it took the session: the page and the
/// page's own account read. Neither is a secret.
pub fn capture_note(raw: &Secret) -> Option<String> {
    let v: Value = serde_json::from_str(raw.expose()).ok()?;
    let at = v.get("at")?.as_str()?;
    let inpage = v.get("inpage")?.as_i64()?;
    let read = if inpage > 0 {
        format!("the page's own account read answered HTTP {inpage}")
    } else {
        "the page's own account read got no answer".to_string()
    };
    Some(format!("the session was taken on {at}, where {read}"))
}

/// The session the portal's page keeps, from a Chrome window: the owner (or
/// an agent on the window's DevTools port) signs in on the portal's page.
fn browser_session(
    profile: &ProfileName,
    address: &PortalAddress,
    fresh: bool,
    hermetic: bool,
    quiet: bool,
) -> Result<Secret, CliError> {
    let scratch = fresh || hermetic;
    if scratch && !fresh && !quiet {
        eprintln!(
            "{KEYCHAIN_SERVICE_ENV} is set, so this sign-in uses a fresh browser profile and leaves the kept one alone"
        );
    }
    let host = address
        .origin
        .split_once("://")
        .map(|(_, h)| h.split(':').next().unwrap_or(h).to_string())
        .unwrap_or_default();
    let rule = HostRule::exact(&host).map_err(CliError::from)?;
    let capture = Capture::new("portal session", rule)
        .expression(storage_expression())
        .hint("sign in on the portal's page with the password and the access code; the window closes once the portal shows your calendar");
    let launch = Launch::new(BIN)
        .url(format!("{}/", address.origin))
        .profile_name(profile.as_str())
        .fresh_profile(scratch)
        .login_hint(format!("{BIN} auth login --browser --profile {profile}"))
        .quiet(quiet);
    let captured = pk_cli_browser::capture(launch, &capture, pk_cli_browser::DEFAULT_TIMEOUT).map_err(|e| match e {
        e @ BrowserError::ChromeNotFound(_) => {
            CliError::from(e).with_remedy("the portal signs in on its own page only; install Google Chrome")
        }
        e => e.into(),
    })?;
    captured
        .into_value()
        .ok_or_else(|| CliError::Other("the sign-in window handed over no session".into()))
}

/// The session the stub portal's example prints, read from `input` (stdin):
/// at most 64 KiB, trimmed.
pub fn read_stub_session(input: impl std::io::Read) -> Result<Secret, CliError> {
    use std::io::Read;
    let mut text = String::new();
    input
        .take(64 * 1024)
        .read_to_string(&mut text)
        .map_err(|e| CliError::Usage(format!("reading the session from stdin: {e}")))?;
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(CliError::Usage("--session-stdin read nothing from stdin".into()));
    }
    Ok(Secret::new(text))
}

/// The sign-in's end: the session from what was handed over (`raw`), proved
/// with one read of the portal, then stored under `key`. A shape artemis
/// does not read is the caller's input when it came from stdin (exit 2), and
/// the portal page's otherwise (exit 5).
pub fn keep_session(
    store: &SessionStore,
    key: &Key,
    origin: &str,
    raw: &Secret,
    from_stdin: bool,
) -> Result<Session, CliError> {
    let mut session = session_from(origin, raw, &crate::app::now_rfc3339()).map_err(|e| {
        if from_stdin {
            CliError::Usage(
                "stdin is not a session in the shape the stub portal prints (`{\"t\", \"d\", \"p\"}`)".into(),
            )
        } else {
            e
        }
    })?;
    // One read proves the portal takes the session before it is kept.
    let pref = Api::new(origin)?.read(&session.auth(), portal::PREFERENCE, &json!({}))?;
    if session.patient_id.is_none() {
        session.patient_id = pref.get("patientId").and_then(Value::as_i64);
    }
    if session.patient_id.is_none() {
        return Err(CliError::Upstream("the portal's session names no patient".into()));
    }
    store.put(key, &session)?;
    Ok(session)
}

/// A session from what the page keeps: `{"t": <jwt>, "d": <dbId>, "p":
/// <patientData as JSON text, or null>}`. The token's claims give the
/// patient and the end; the patient data, when it is an object, the name.
pub fn session_from(origin: &str, raw: &Secret, now: &str) -> Result<Session, CliError> {
    let shape = || CliError::Upstream("the portal's page keeps its session in a shape artemis does not read".into());
    let v: Value = serde_json::from_str(raw.expose()).map_err(|_| shape())?;
    let unquote = |v: &Value| -> Option<String> {
        let s = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        let s = serde_json::from_str::<String>(&s).unwrap_or(s);
        let s = s.trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    let token = unquote(&v["t"]).ok_or_else(shape)?;
    let db_id = unquote(&v["d"]).ok_or_else(shape)?;
    let claims = claims(&token).ok_or_else(shape)?;
    let patient: Value = v["p"]
        .as_str()
        .and_then(|p| serde_json::from_str(p).ok())
        .unwrap_or(Value::Null);
    let text = |k: &str| {
        patient
            .get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    Ok(Session {
        portal: origin.to_string(),
        token: Secret::new(token),
        db_id,
        patient_id: claims.get("patientId").and_then(Value::as_i64),
        first_name: text("firstName"),
        last_name: text("lastName"),
        birth_date: text("dateOfBirth").or_else(|| text("dob")),
        signed_in_at: now.to_string(),
        expires_at: claims.get("exp").and_then(Value::as_i64).map(dates::fmt_rfc3339),
    })
}

/// A JWT's claims, read without checking its signature: artemis only
/// learns the patient and the end from it, and the portal checks it.
pub fn claims(token: &str) -> Option<serde_json::Map<String, Value>> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    match serde_json::from_slice(&bytes).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// Whether a session's end has passed (both RFC 3339, UTC, so they compare
/// as text).
pub fn expired(expires_at: Option<&str>, now: &str) -> bool {
    expires_at.is_some_and(|e| e <= now)
}

// ---------------------------------------------------------------- status

/// `auth status`: local facts, and with `check` one read of the portal.
pub fn status(
    profile: &ProfileName,
    settings: &LoginSettings,
    check: bool,
    env: &Env,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    let (stored, session) = match settings.key(profile) {
        None => (false, None),
        Some(key) => match (env.sessions)()?.get(&key) {
            Ok(session) => (session.is_some(), session),
            Err(e) if e.reason() == Some(Reason::CredentialUnreadable) => {
                eprintln!("warning: {}", e.message());
                (true, None)
            }
            Err(e) => return Err(e),
        },
    };
    let valid = match (&session, check) {
        (Some(s), true) => match Api::new(&s.portal)?.read(&s.auth(), portal::PREFERENCE, &json!({})) {
            Ok(_) => Some(true),
            Err(e) if e.is_auth() => Some(false),
            Err(e) => return Err(e),
        },
        _ => None,
    };
    let lapsed = session
        .as_ref()
        .is_some_and(|s| expired(s.expires_at.as_deref(), &crate::app::now_rfc3339()));
    let mut status = AuthStatus::new(
        true,
        session.is_some() && valid != Some(false) && !lapsed,
        AuthMethod::BrowserSession,
    );
    status.account = Some(profile.as_str().to_string());
    status.credential_in_keychain = Some(stored);
    status.session_valid = valid;
    if env.hermetic {
        if !quiet {
            eprintln!("{KEYCHAIN_SERVICE_ENV} is set, so the kept browser profile is not reported");
        }
    } else {
        match pk_cli_browser::named_profile_exists(BIN, profile.as_str()) {
            Ok(kept) => status.browser_profile = Some(kept),
            Err(e) => eprintln!("warning: {e}"),
        }
    }
    if json {
        let mut v = status.to_json();
        if let Some(s) = &session {
            v["portal"] = json!(s.portal);
            v["signed_in_at"] = json!(s.signed_in_at);
            v["expires_at"] = json!(s.expires_at);
            v["expired"] = json!(lapsed);
        }
        output::json(&v);
    } else {
        status.render();
        if let Some(s) = &session {
            println!("Portal:        {}", s.portal);
            println!("Signed in:     {}", s.signed_in_at);
            if let Some(end) = &s.expires_at {
                println!("Ends:          {end}{}", if lapsed { " (ended)" } else { "" });
            }
        }
        if (valid == Some(false) || lapsed) && !quiet {
            eprintln!("the session has ended: `{BIN} auth login --browser --overwrite --profile {profile}`");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- logout

/// What `auth logout` did (`auth-logout/v1`).
#[derive(Debug, PartialEq, Eq)]
pub struct LoggedOut {
    pub session_removed: bool,
    /// Whether the portal was told; `None` with no session to end.
    pub signed_out_at_portal: Option<bool>,
    /// `None` when the browser profile was left alone ([`KEYCHAIN_SERVICE_ENV`]).
    pub browser_profile_removed: Option<bool>,
}

impl LoggedOut {
    pub fn to_json(&self) -> Value {
        let mut v = json!({ "schema": "auth-logout/v1", "session_removed": self.session_removed });
        if let Some(told) = self.signed_out_at_portal {
            v["signed_out_at_portal"] = told.into();
        }
        if let Some(removed) = self.browser_profile_removed {
            v["browser_profile_removed"] = removed.into();
        }
        v
    }

    pub fn line(&self) -> String {
        let session = match (self.session_removed, self.signed_out_at_portal) {
            (true, Some(true)) => "signed out at the portal and removed the session from the vault",
            (true, Some(false)) => "removed the session from the vault; the portal did not confirm the sign-out",
            (true, None) => "removed the session from the vault",
            (false, _) => "no session was stored",
        };
        let profile = match self.browser_profile_removed {
            Some(true) => "the browser profile was removed".to_string(),
            Some(false) => "no browser profile was kept".to_string(),
            None => format!("{KEYCHAIN_SERVICE_ENV} is set, so the kept browser profile was left alone"),
        };
        format!("logged out: {session}; {profile}")
    }
}

pub fn logout(
    profile: &ProfileName,
    settings: &LoginSettings,
    env: &Env,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    let done = forget_login(profile, settings, true, env)?;
    if json {
        output::json(&done.to_json());
    } else if !quiet {
        eprintln!("{}", done.line());
    }
    Ok(())
}

/// What a login keeps, removed: the session (ended at the portal first when
/// `at_portal`, which a failure to reach it does not stop), then the browser
/// profile, which a hermetic run ([`Env::hermetic`]) leaves alone.
pub fn forget_login(
    profile: &ProfileName,
    settings: &LoginSettings,
    at_portal: bool,
    env: &Env,
) -> Result<LoggedOut, CliError> {
    let told = None;
    let mut removed = false;
    if let Some(key) = settings.key(profile) {
        let store = (env.sessions)()?;
        let session = match store.get(&key) {
            Ok(s) => s,
            Err(e) if e.reason() == Some(Reason::CredentialUnreadable) => None,
            Err(e) => return Err(e),
        };
        // The portal's app has no sign-out call artemis has seen: the token
        // ends on its own (`exp`), so the portal is not told.
        let _ = (&session, at_portal);
        removed = store.delete(&key)?;
    }
    let browser = if env.hermetic {
        None
    } else {
        Some(pk_cli_browser::forget_named_profile(BIN, profile.as_str()).map_err(CliError::from)?)
    };
    Ok(LoggedOut {
        session_removed: removed,
        signed_out_at_portal: told,
        browser_profile_removed: browser,
    })
}

// ----------------------------------------------------------------- reset

/// `auth reset`: every profile's session and the vault's key, for a key
/// that is lost or damaged. Asks on a terminal and needs `--force`
/// otherwise (exit 6), decided before the vault is opened.
pub fn reset(force: bool, interactive: bool, env: &Env, json: bool, quiet: bool) -> Result<(), CliError> {
    pk_cli_core::confirm::require_confirmable(
        force,
        interactive,
        "remove every profile's portal session and the vault's key",
    )?;
    pk_cli_core::confirm::confirm(
        force,
        "Remove every profile's stored portal session and the vault's key? Each profile signs in again after",
    )?;
    let removed = (env.sessions)()?.clear()?;
    if json {
        output::json(&json!({ "schema": "auth-reset/v1", "sessions_removed": removed }));
    } else if !quiet {
        eprintln!("reset: {removed} stored session(s) and the vault's key removed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(claims: Value) -> String {
        let b = |v: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
        format!(
            "{}.{}.{}",
            b(b"{\"alg\":\"HS256\"}"),
            b(claims.to_string().as_bytes()),
            b(b"sig")
        )
    }

    #[test]
    fn the_capture_says_where_it_took_the_session() {
        let raw = Secret::new(r#"{"t":"a.b.c","d":"1","p":null,"at":"/calendar","inpage":200}"#);
        assert_eq!(
            capture_note(&raw).as_deref(),
            Some("the session was taken on /calendar, where the page's own account read answered HTTP 200")
        );
        let none = Secret::new(r#"{"t":"a.b.c","d":"1","at":"/todays","inpage":0}"#);
        assert_eq!(
            capture_note(&none).as_deref(),
            Some("the session was taken on /todays, where the page's own account read got no answer")
        );
        assert_eq!(capture_note(&Secret::new(r#"{"t":"a.b.c","d":"1"}"#)), None);
        let e = storage_expression();
        assert!(e.contains("'/calendar'") && e.contains("/portal/patient/getPatientPreference"));
        assert!(e.contains("x.open('POST'") && e.contains("'screenname', 'calendar'") && e.contains(", true)"));
        assert!(!e.contains("'/validate'"));
    }

    #[test]
    fn a_session_comes_from_the_tab() {
        let token = jwt(json!({ "patientId": 4242, "exp": 1_900_000_000_i64, "dbId": 1 }));
        let raw =
            json!({ "t": token, "d": "1", "p": json!({ "firstName": "Jane", "lastName": "Example" }).to_string() });
        let s = session_from(
            "https://portal.example.org",
            &Secret::new(raw.to_string()),
            "2030-01-01T00:00:00Z",
        )
        .unwrap();
        assert_eq!(s.patient_id, Some(4242));
        assert_eq!(s.db_id, "1");
        assert_eq!(s.full_name().as_deref(), Some("Jane Example"));
        assert_eq!(s.expires_at.as_deref(), Some("2030-03-17T17:46:40Z"));
        // A quoted value, as sessionStorage may keep it.
        let quoted = json!({ "t": format!("\"{token}\""), "d": "\"1\"", "p": null });
        let s = session_from("https://portal.example.org", &Secret::new(quoted.to_string()), "x").unwrap();
        assert_eq!(s.token.expose(), token);
        assert!(s.first_name.is_none());
    }

    #[test]
    fn a_session_in_another_shape_is_not_quoted() {
        for bad in ["", "{}", r#"{"t":"not-a-jwt","d":"1"}"#, r#"{"t":"a.b.c"}"#] {
            let e = session_from("https://portal.example.org", &Secret::new(bad), "x")
                .err()
                .unwrap();
            assert_eq!(e.exit_code(), 5, "{bad}");
            assert!(!e.message().contains("not-a-jwt"), "{bad}");
        }
    }

    #[test]
    fn a_stub_session_is_read_whole_and_trimmed() {
        let line = r#"{"t":"a.b.c","d":"1","p":null}"#;
        let got = read_stub_session(format!("  {line}\n").as_bytes()).unwrap();
        assert_eq!(got.expose(), line);
        assert_eq!(read_stub_session(&b" \n"[..]).unwrap_err().exit_code(), 2);
    }

    #[test]
    fn a_session_ends_at_its_exp() {
        assert!(expired(Some("2030-01-01T00:00:00Z"), "2030-01-01T00:00:01Z"));
        assert!(!expired(Some("2030-01-01T00:00:00Z"), "2029-12-31T23:59:59Z"));
        assert!(!expired(None, "2030-01-01T00:00:00Z"));
    }

    #[test]
    fn a_label_is_short_and_plain() {
        check_label("adult1").unwrap();
        check_label("child-2.b").unwrap();
        for bad in ["", "two words", "a/b", &"x".repeat(41)] {
            assert_eq!(check_label(bad).unwrap_err().exit_code(), 2, "{bad}");
        }
    }

    #[test]
    fn the_key_needs_a_portal() {
        let p = ProfileName::parse("adult1").unwrap();
        assert_eq!(LoginSettings::default().key(&p), None);
        let s = LoginSettings {
            portal: Some("https://portal.example.org".into()),
            clinic: None,
            label: None,
        };
        assert_eq!(s.key(&p).unwrap().to_string(), "adult1/portal-example-org/adult1");
    }
}
