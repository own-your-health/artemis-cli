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

use std::io::Write;

use base64::Engine;
use pk_cli_auth::profile::{browser_signin, remove_with_browser, store_signin};
use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::vault::{Held, KEY_UNUSABLE};
use pk_cli_auth::{AuthLogin, AuthMethod, AuthStatus};
use pk_cli_browser::{BrowserError, Capture, HostRule, Launch};
use pk_cli_config::profile::command::DropEntry;
use pk_cli_config::profile::leftovers::{Leftover, Leftovers, LeftoversArgs};
use pk_cli_config::profile::{ProfileName, Profiles, StorageName, StoredProfile};
use pk_cli_config::ConfigStore;
use pk_cli_core::{dates, output, CliError};
use pk_cli_secrets::Secret;
use serde_json::{json, Value};

use crate::app::{configured, Config, Env};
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
    /// A sign-in saves its label; settings without one are read as an entry
    /// under the name the profile was added with, which a rename keeps.
    pub fn key(&self, profile: &StoredProfile) -> Option<Key> {
        let portal = PortalAddress::parse(self.portal.as_deref()?).ok()?;
        Some(Key {
            profile: profile.clone(),
            org: portal.slug,
            patient: self.label.clone().unwrap_or_else(|| profile.storage().to_string()),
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

/// `auth login`: sign in, then store the session and the profile's settings
/// together under the refresh lock, unless the profile was removed
/// meanwhile. The settings go first: they name the session's entry, so
/// whatever is stored can be found and removed without the vault's key.
pub fn login(
    cmd: &LoginCmd,
    signed_in: &StoredProfile,
    stored: &LoginSettings,
    config: &ConfigStore,
    env: &Env,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    let profile = signed_in.name();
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
    let key = Key {
        profile: signed_in.clone(),
        org: address.slug.clone(),
        patient: label.clone(),
    };
    let store = (env.sessions)()?;
    one_entry(&store, stored, signed_in, &key)?;
    // Before the window opens or stdin is read, so no one-time code is spent on
    // a session that would not be stored: without the vault's key nothing can
    // be, for a profile that has no session yet either.
    store.before_signin()?;
    if matches!(store.held(&key)?, Held::Is(_)) && !cmd.overwrite {
        return Err(CliError::Usage(format!(
            "a portal session is already stored for profile `{profile}`; pass --overwrite to sign in again \
             (`{BIN} auth status --check --profile {profile}` says whether the portal still accepts it)"
        )));
    }
    let check = |raw: Secret| {
        check_session(&address.origin, &raw, cmd.session_stdin).inspect_err(|e| {
            // Exit 3 here is the portal refusing artemis's check of the session.
            if e.exit_code() == 3 && !quiet {
                say_why_refused(&raw);
            }
        })
    };
    let load = || configured(config);
    let keep = |session: Session| -> Result<Session, CliError> {
        config.update(|cfg: &mut Config| {
            let name = cfg.profiles.holder(signed_in)?;
            let now: LoginSettings = cfg.profiles.settings(&name)?;
            one_entry(&store, &now, signed_in, &key)?;
            cfg.profiles.set_settings(
                &name,
                &LoginSettings {
                    portal: Some(address.origin.clone()),
                    clinic: cmd.clinic.clone().or(now.clinic),
                    label: Some(label.clone()),
                },
            )
        })?;
        store.put(&key, &session)?;
        Ok(session)
    };
    let session = if cmd.session_stdin {
        let session = check((env.stub_session)()?)?;
        store_signin(&store.lock, load, signed_in, |_| keep(session))?
    } else {
        browser_signin(
            &store.lock,
            load,
            signed_in,
            || {
                check(browser_session(
                    signed_in,
                    &address,
                    cmd.browser.fresh_profile,
                    env.hermetic,
                    quiet,
                )?)
            },
            |_, session| keep(session),
            |storage| forget_browser(env, storage),
        )?
    };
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
    Ok(())
}

/// Refuses a sign-in stored as `key` when `now`, the profile's settings, name
/// another portal, or another label that has a session: that entry would stay
/// in the vault with nothing naming it.
fn one_entry(store: &SessionStore, now: &LoginSettings, profile: &StoredProfile, key: &Key) -> Result<(), CliError> {
    let Some(kept) = now.key(profile).filter(|kept| kept != key) else {
        return Ok(());
    };
    let name = profile.name();
    if kept.org != key.org {
        return Err(CliError::Usage(format!(
            "profile `{name}` signs in to {}; a login at another portal is another profile (`{BIN} profiles add \
             <NAME>`)",
            now.portal.as_deref().unwrap_or_default()
        )));
    }
    if store.contains(&kept)? {
        return Err(CliError::Usage(format!(
            "profile `{name}` keeps its sign-in as `{}`; `{BIN} auth logout --profile {name}` first to change the \
             label",
            kept.patient
        )));
    }
    Ok(())
}

/// What a refused check of the session `raw` holds says of it, on stderr.
fn say_why_refused(raw: &Secret) {
    if let Some(note) = capture_note(raw) {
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
    signed_in: &StoredProfile,
    address: &PortalAddress,
    fresh: bool,
    hermetic: bool,
    quiet: bool,
) -> Result<Secret, CliError> {
    let profile = signed_in.name();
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
        .profile_name(signed_in.storage())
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
/// with one read of the portal. Nothing is stored yet. A shape artemis
/// does not read is the caller's input when it came from stdin (exit 2), and
/// the portal page's otherwise (exit 5).
pub fn check_session(origin: &str, raw: &Secret, from_stdin: bool) -> Result<Session, CliError> {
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

/// Whether the profile has an entry, and the session in it. A key that was not
/// given or is lost is an error: neither says the profile is signed out. A
/// damaged entry is there, with no session to read and a warning on `say`.
fn held_by(store: &SessionStore, key: &Key, say: &mut dyn Write) -> Result<(bool, Option<Session>), CliError> {
    Ok(match store.held(key)? {
        Held::Nothing => (false, None),
        Held::Is(session) => (true, Some(session)),
        Held::Lost(e) if e.reason() == Some(KEY_UNUSABLE) => return Err(e),
        Held::Lost(e) => {
            let name = key.profile.name();
            let _ = writeln!(say, "warning: the session stored for profile `{name}`: {e}");
            (true, None)
        }
    })
}

/// `auth status`: local facts, and with `check` one read of the portal.
pub fn status(
    stored_profile: &StoredProfile,
    settings: &LoginSettings,
    check: bool,
    env: &Env,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    let profile = stored_profile.name();
    let mut say: Box<dyn Write> = match quiet {
        true => Box::new(std::io::sink()),
        false => Box::new(std::io::stderr()),
    };
    let (stored, session) = match settings.key(stored_profile) {
        None => (false, None),
        Some(key) => held_by(&(env.sessions)()?, &key, &mut *say)?,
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
        match pk_cli_browser::named_profile_exists(BIN, stored_profile.storage()) {
            Ok(kept) => status.browser_profile = Some(kept),
            Err(e) => {
                let _ = writeln!(say, "warning: {e}");
            }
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
    /// `None` when the browser profile was left alone ([`KEYCHAIN_SERVICE_ENV`]).
    pub browser_profile_removed: Option<bool>,
}

impl LoggedOut {
    pub fn to_json(&self) -> Value {
        let mut v = json!({ "schema": "auth-logout/v1", "session_removed": self.session_removed });
        if let Some(removed) = self.browser_profile_removed {
            v["browser_profile_removed"] = removed.into();
        }
        v
    }

    pub fn line(&self) -> String {
        format!(
            "logged out: {}; {}",
            session_said(self.session_removed),
            profile_said(self.browser_profile_removed)
        )
    }
}

fn session_said(removed: bool) -> &'static str {
    match removed {
        true => "the session was removed from the vault",
        false => "no session was stored",
    }
}

fn profile_said(removed: Option<bool>) -> String {
    match removed {
        Some(true) => "the browser profile was removed".into(),
        Some(false) => "no browser profile was kept".into(),
        None => format!("{KEYCHAIN_SERVICE_ENV} is set, so the kept browser profile was left alone"),
    }
}

pub fn logout(
    profile: &StoredProfile,
    config: &ConfigStore,
    env: &Env,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    let done = forget_login(profile, config, env)?;
    if json {
        output::json(&done.to_json());
    } else if !quiet {
        eprintln!("{}", done.line());
    }
    Ok(())
}

/// What a login keeps, removed: the profile's session, then the browser
/// profile its sign-in keeps, which a hermetic run ([`Env::hermetic`]) leaves
/// alone. The portal's app has no sign-out call artemis has seen: the token
/// ends on its own (`exp`), so the portal is not told.
fn forget_login(profile: &StoredProfile, config: &ConfigStore, env: &Env) -> Result<LoggedOut, CliError> {
    let store = (env.sessions)()?;
    let forget = (!env.hermetic).then_some(|| pk_cli_browser::forget_named_profile(BIN, profile.storage()));
    run_logout(
        &store.lock,
        || delete_session(&store, profile, config),
        forget,
        profile.name(),
    )
}

/// Delete the profile's session, which the settings it has now name. Whether
/// there was one.
fn delete_session(store: &SessionStore, profile: &StoredProfile, config: &ConfigStore) -> Result<bool, CliError> {
    let profiles = configured(config)?;
    let Ok(name) = profiles.holder(profile) else {
        // Another removal took the profile, and its session with it.
        return Ok(false);
    };
    match profiles.settings::<LoginSettings>(&name)?.key(profile) {
        Some(key) => store.delete(&key),
        None => Ok(false),
    }
}

/// `auth logout`'s two removals: the session first, under `lock`, then the
/// browser profile (`None` leaves it alone). A session that could not be
/// deleted stops it, with the browser profile left too. One that was deleted
/// while another process kept the lock does not: the browser profile goes as
/// well, and the error is then the lock's, since a command that is finishing
/// can store the session again. The removals are passed in, so a test never
/// removes the owner's session or profile.
fn run_logout(
    lock: &RefreshLock,
    delete_session: impl Fn() -> Result<bool, CliError>,
    forget_profile: Option<impl FnOnce() -> Result<bool, BrowserError>>,
    who: &ProfileName,
) -> Result<LoggedOut, CliError> {
    let again = format!("run `{BIN} auth logout --profile {who}` again");
    let gone = lock
        .forget_settling(delete_session, || Ok(()))
        .map_err(|e| match e.remedy() {
            None => e
                .with_note("the browser profile was left in place")
                .with_remedy(again.clone()),
            // That remedy is for the cause: what is left to do goes before it.
            Some(_) => e.with_note(format_args!("the browser profile was left in place; {again}")),
        })?;
    let session_removed = gone.found || gone.again.unwrap_or(false);
    let browser = forget_profile.map(|forget| forget()).transpose();
    match (gone.unsettled, browser) {
        (None, Ok(browser_profile_removed)) => Ok(LoggedOut {
            session_removed,
            browser_profile_removed,
        }),
        (None, Err(e)) => Err(CliError::from(e).with_remedy(format!(
            "{}; the browser profile is all that is left: {again}",
            session_said(session_removed)
        ))),
        (Some(e), Ok(browser)) => Err(e.with_remedy(format!("{}; {again}", profile_said(browser)))),
        (Some(e), Err(browser)) => Err(e
            .with_note(format_args!(
                "the browser profile is still on this machine and may hold its session: {browser}"
            ))
            .with_remedy(again)),
    }
}

/// `profiles remove`: refused while Chrome is open on the profile or the
/// keychain is out of reach, with everything in place; `drop_entry` takes the
/// profile out of the config under the lock.
pub fn remove_login(
    store: &SessionStore,
    gone: &StoredProfile,
    config: &ConfigStore,
    env: &Env,
    drop_entry: DropEntry<'_>,
) -> Result<(), CliError> {
    let forget = |storage: &StorageName| forget_browser(env, storage);
    remove_from(store, gone, config, forget, drop_entry)
}

/// [`remove_login`] with `forget_browser` passed in. It reads no keychain item.
pub(crate) fn remove_from(
    store: &SessionStore,
    gone: &StoredProfile,
    config: &ConfigStore,
    forget_browser: impl Fn(&StorageName) -> Result<bool, BrowserError>,
    drop_entry: DropEntry<'_>,
) -> Result<(), CliError> {
    let check = || store.reachable();
    remove_with_browser(
        &store.lock,
        gone,
        check,
        forget_browser,
        || delete_session(store, gone, config),
        drop_entry,
    )
    .map(drop)
}

/// What `profiles leftovers` looks at: the vault, and the browser profiles
/// unless the run is hermetic.
pub fn leftovers(store: &SessionStore, env: &Env, args: &LeftoversArgs, found: &mut Leftovers) -> Result<(), CliError> {
    store.leftovers(args, found)?;
    if !env.hermetic {
        for storage in pk_cli_browser::named_profiles(BIN)? {
            found.browser_profile(storage);
        }
    }
    Ok(())
}

/// The steps that can refuse come first, with everything then left in place:
/// the keychain, then the browser profile (a Chrome still open on it).
pub fn remove_leftover(store: &SessionStore, env: &Env, left: &Leftover) -> Result<(), CliError> {
    if left.entries > 0 {
        store.read_key()?;
    }
    forget_browser(env, &left.storage_name)?;
    store.remove_leftover(left)
}

/// The kept browser profile, which a hermetic run ([`Env::hermetic`]) leaves
/// alone.
fn forget_browser(env: &Env, storage: &StorageName) -> Result<bool, BrowserError> {
    if env.hermetic {
        return Ok(false);
    }
    pk_cli_browser::forget_named_profile(BIN, storage)
}

// ----------------------------------------------------------------- reset

/// What `auth reset` asks. One vault serves every `--config`, so it names
/// how many sessions no profile of this one has, when the vault can be
/// listed without a keychain dialog; its key is often why one resets it.
fn reset_question(store: &SessionStore, load: impl FnOnce() -> Result<Profiles, CliError>) -> String {
    let quietly = LeftoversArgs {
        no_dialog: true,
        ..Default::default()
    };
    let others = load().and_then(|profiles| {
        let mut found = Leftovers::new(BIN, &profiles)?;
        store.leftovers(&quietly, &mut found)?;
        Ok(found.list().leftovers.iter().map(|l| l.entries).sum::<usize>())
    });
    let others = match others {
        Ok(0) | Err(_) => String::new(),
        Ok(1) => ", 1 of them of no profile in this config".into(),
        Ok(n) => format!(", {n} of them of no profile in this config"),
    };
    format!(
        "Remove every portal session in {BIN}'s vault{others}, and the vault's key? The portal is not told. \
         Every --config shares the vault. Each profile signs in again after"
    )
}

/// `auth reset`: every session in the vault and its key, whichever `--config`
/// they are of, removed under the refresh lock and the vault's key lock
/// ([`SessionStore::clear`]). For a key that is lost or damaged, when no
/// session reads; the profiles and the kept browser profiles stay.
/// Destructive, so it asks on a terminal and needs `--force` otherwise
/// (exit 6), decided before the vault is opened.
pub fn reset(
    force: bool,
    interactive: bool,
    json: bool,
    quiet: bool,
    env: &Env,
    load: impl FnOnce() -> Result<Profiles, CliError>,
) -> Result<(), CliError> {
    let what = "remove every --config's portal sessions and the vault's key";
    pk_cli_core::confirm::require_confirmable(force, interactive, what)?;
    let store = (env.sessions)()?;
    if !force {
        pk_cli_core::confirm::confirm(force, &reset_question(&store, load))?;
    }
    let v = reset_done(&store)?;
    if json {
        output::json(&v);
    } else if !quiet {
        eprintln!("{}", reset_text(&v));
    }
    Ok(())
}

/// The reset itself, once asked, and its `auth-reset/v1` document: the
/// family's (cli-common DESIGN §2.5), `entries_removed` and
/// `ended_at_provider`. `sessions_removed` is v0.2's name for the count,
/// deprecated, and goes at the next minor.
pub fn reset_done(store: &SessionStore) -> Result<Value, CliError> {
    let removed = store.clear()?;
    Ok(json!({
        "schema": "auth-reset/v1",
        "entries_removed": removed,
        "sessions_removed": removed,
        "ended_at_provider": false,
        "remedy": "sign in again: `artemis auth login --browser --profile <NAME>`",
    }))
}

/// What `auth reset` says on stderr without `--json`.
pub fn reset_text(v: &Value) -> String {
    format!(
        "reset: {} stored session(s) and the vault's key removed, and the portal was not told; {}",
        v["entries_removed"],
        v["remedy"].as_str().unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use pk_cli_auth::vault::{MemoryKeys, Refusal, Vault};
    use std::cell::Cell;
    use std::sync::Arc;
    use std::time::Duration;

    /// A vault folder of the test's own, not made yet.
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("artemis-auth-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A profile a release from before storage names added.
    fn stored(name: &str) -> StoredProfile {
        let profiles: Profiles = serde_json::from_str(&format!(r#"{{"{name}":{{}}}}"#)).unwrap();
        profiles.stored(&ProfileName::parse(name).unwrap()).unwrap()
    }

    fn key(name: &str) -> Key {
        Key {
            profile: stored(name),
            org: "someclinic".into(),
            patient: name.into(),
        }
    }

    fn dummy_session() -> Session {
        let raw = json!({ "t": jwt(json!({ "patientId": 4242 })), "d": "1", "p": null });
        session_from(
            "https://portal.example.org",
            &Secret::new(raw.to_string()),
            "2030-01-01T00:00:00Z",
        )
        .unwrap()
    }

    /// One vault serves every `--config`: the question says so, with how many
    /// sessions are of no profile here. Counting them asks the person nothing:
    /// with a keychain that would show a dialog, the number is left out.
    #[test]
    fn a_reset_says_what_it_takes_from_other_configs() {
        let dir = temp_dir("reset");
        let keys = Arc::new(MemoryKeys::new());
        let open = || SessionStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
        let profiles = |names: &str| -> Profiles { serde_json::from_str(names).unwrap() };
        for name in ["adult1", "adult2"] {
            open().put(&key(name), &dummy_session()).unwrap();
        }
        let both = profiles(r#"{"adult1":{},"adult2":{}}"#);
        let asked = reset_question(&open(), || Ok(both));
        assert!(!asked.contains("of them"), "{asked}");
        let one = || Ok(profiles(r#"{"adult1":{}}"#));
        let asked = reset_question(&open(), one);
        assert!(asked.contains("vault, 1 of them of no profile"), "{asked}");

        keys.refuse(Refusal::Denied);
        let reads = keys.reads();
        let asked = reset_question(&open(), one);
        assert!(!asked.contains("of them"), "{asked}");
        assert!(asked.contains("Every --config shares the vault"), "{asked}");
        assert_eq!(keys.reads(), reads, "a dialog");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `auth status` of an entry that does not read: it is there, and not signed
    /// in. A key that is lost or not given is an error. Another profile's entry
    /// is not touched by it.
    #[test]
    fn a_damaged_entry_is_stored_and_not_signed_in() {
        let dir = temp_dir("damaged");
        let keys = Arc::new(MemoryKeys::new());
        let open = || SessionStore::with_vault(Vault::new(keys.clone(), dir.join("vault")));
        for name in ["adult1", "adult2"] {
            open().put(&key(name), &dummy_session()).unwrap();
        }
        let vault = Vault::new(keys.clone(), dir.join("vault"));
        vault
            .put("adult1/someclinic/adult1", &Secret::new("not-a-session"))
            .unwrap();
        let of = |name: &str| {
            let mut said = Vec::new();
            let held = held_by(&open(), &key(name), &mut said).unwrap();
            (held, String::from_utf8(said).unwrap())
        };
        let (held, said) = of("adult1");
        assert!(matches!(held, (true, None)));
        assert!(
            said.starts_with("warning: the session stored for profile `adult1`: "),
            "{said}"
        );
        assert!(said.contains("artemis auth logout --profile adult1"), "{said}");
        assert!(!said.contains("not-a-session"), "{said}");
        let (held, said) = of("adult2");
        assert!(matches!(held, (true, Some(_))) && said.is_empty());
        assert!(matches!(of("adult3").0, (false, None)));
        for how in Refusal::ALL {
            keys.refuse(how);
            assert!(held_by(&open(), &key("adult2"), &mut Vec::new())
                .err()
                .unwrap()
                .key_not_given());
        }
        keys.reconnect();
        keys.forget();
        let e = held_by(&open(), &key("adult2"), &mut Vec::new()).err().unwrap();
        assert!(e.remedy().unwrap().starts_with("artemis auth reset"), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A session that was deleted while another process kept the refresh lock:
    /// the browser profile goes too, and the error is the lock's, also when a
    /// Chrome open on the browser profile keeps that. A session that stayed
    /// keeps the browser profile, and the error names the command to run again.
    #[test]
    fn a_logout_without_the_lock_removes_the_browser_profile_too() {
        let lock = RefreshLock::for_test().wait_at_most(Duration::from_millis(50));
        let adult1 = ProfileName::parse("adult1").unwrap();
        let again = format!("{BIN} auth logout --profile adult1");
        let forgotten = Cell::new(false);
        let browser = || {
            forgotten.set(true);
            Ok(true)
        };
        let held = |f: &dyn Fn() -> Result<LoggedOut, CliError>| RefreshLock::at(lock.path()).hold(|| Ok(f())).unwrap();
        let e = held(&|| run_logout(&lock, || Ok(true), Some(browser), &adult1)).unwrap_err();
        assert_eq!(e.exit_code(), 5, "{e}");
        assert!(forgotten.replace(false), "the browser profile stayed");
        let remedy = e.remedy().unwrap();
        assert!(
            remedy.contains("the browser profile was removed") && remedy.contains(&again),
            "{remedy}"
        );

        let in_use = || Err(BrowserError::ProfileInUse("a Chrome has it".into()));
        let e = held(&|| run_logout(&lock, || Ok(true), Some(in_use), &adult1)).unwrap_err();
        assert_eq!(e.exit_code(), 5, "{e}");
        assert!(e.message().contains("still on this machine"), "{e}");
        assert!(e.remedy().unwrap().contains(&again), "{e}");

        // A cause with a remedy of its own keeps it, and what is left is said too.
        for own in [None, Some("unlock the keychain")] {
            let stays = || {
                let e = CliError::Other("deleting the entry: no".into());
                Err(own.into_iter().fold(e, |e, own| e.with_remedy(own)))
            };
            let e = run_logout(&lock, stays, Some(browser), &adult1).unwrap_err();
            assert!(!forgotten.get());
            assert!(e.message().contains("the browser profile was left in place"), "{e}");
            assert!(e.to_string().contains(&again), "{e}");
            assert!(own.is_none_or(|own| e.remedy() == Some(own)), "{e}");
        }
    }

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
        let p = stored("adult1");
        assert_eq!(LoginSettings::default().key(&p), None);
        let s = LoginSettings {
            portal: Some("https://portal.example.org".into()),
            clinic: None,
            label: None,
        };
        assert_eq!(s.key(&p).unwrap().to_string(), "adult1/portal-example-org/adult1");
    }
}
