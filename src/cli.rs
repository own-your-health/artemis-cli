//! The command tree (piekstra-cli/1, health-records/v1, documents/v1).

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use clap_complete::Shell;
use pk_cli_browser::BrowserArgs;
use pk_cli_core::{CommonArgs, RangeArgs};
use pk_cli_selfupdate::SelfUpdateArgs;

pub const BIN: &str = "artemis";

/// The environment's fallback for --profile.
pub const PROFILE_ENV: &str = "ARTEMIS_PROFILE";

/// Artemis patient portals of fertility clinics: cycle monitoring lab
/// values, report PDFs, messages and medication instructions, as
/// health-records/v1 for a records store. Read-only; unofficial, not
/// affiliated with or endorsed by Artemis's maker or any clinic.
#[derive(Parser, Debug)]
#[command(name = BIN, version, long_version = pk_cli_core::version!(), about, long_about = None)]
pub struct Cli {
    #[command(flatten)]
    pub common: CommonArgs,

    /// Override the config file location.
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// The login to use: a profile added with `artemis profiles add <NAME>`
    /// and signed in with `artemis auth login --profile <NAME>`. There is no
    /// default profile.
    #[arg(long, global = true, env = PROFILE_ENV, value_name = "NAME")]
    pub profile: Option<String>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// The portal sign-in, one per --profile.
    #[command(subcommand)]
    Auth(AuthCmd),
    /// The logins: one profile per portal account (profile-list/v1).
    #[command(subcommand)]
    Profiles(ProfilesCmd),
    /// The portals the profiles sign in to (org-list/v1).
    #[command(subcommand)]
    Orgs(OrgsCmd),
    /// The patient a profile's login reads (patient-list/v1).
    #[command(subcommand)]
    Patients(PatientsCmd),
    /// The patient's records as records-stream/v1, for `medrec import --from artemis`.
    #[command(subcommand)]
    Records(RecordsCmd),
    /// The portal's documents: lab and andrology report PDFs and the like (documents/v1).
    #[command(subcommand)]
    Documents(DocumentsCmd),
    /// One read of the portal's API as --profile, printed as the JSON it
    /// answers: `artemis api patient/listPatientCycles`. Only the portal's
    /// reads are sent (`artemis api --help` lists them); a download goes
    /// through `documents download`, and anything else is refused before a
    /// request is made.
    Api(ApiArgs),
    /// Update to the latest release from GitHub.
    SelfUpdate(SelfUpdateArgs),
    /// Print a shell completion script.
    Completions { shell: Shell },
    /// Machine-readable capability discovery (cli-info/v1).
    Info,
}

#[derive(Subcommand, Debug)]
pub enum AuthCmd {
    /// Sign in to a portal as --profile on the portal's own page and keep
    /// the session in artemis's vault: encrypted files under
    /// ~/.config/artemis/vault/, sealed with a key held in the OS keychain
    /// (auth-login/v1).
    ///
    /// --browser opens the portal in the profile's own Chrome profile. The
    /// password, the page's reCAPTCHA and the one-time access code (by email
    /// or text) all happen on the portal's page; once it shows the calendar,
    /// artemis reads the session the page keeps and closes the window. The
    /// password never passes through artemis and is never stored. A session
    /// lasts about three hours (`auth status` shows when it ends).
    Login(LoginCmd),
    /// Whether the profile's session is stored and when it ends, and with
    /// --check whether the portal still accepts it (auth-status/v1).
    Status {
        /// Ask the portal (one read) whether the session is still good.
        #[arg(long)]
        check: bool,
    },
    /// Remove the profile's stored session, then the browser profile its
    /// sign-in keeps (auth-logout/v1).
    Logout,
    /// Read the vault's key from the OS keychain once and say what the
    /// keychain did (auth-key/v1). The first call after installing or
    /// upgrading artemis: macOS asks once for a new binary, and this says
    /// whether the answer was Always Allow. --no-dialog raises none and is
    /// exit 3 when one would be needed. Takes no --profile.
    Key(pk_cli_auth::KeyArgs),
    /// Remove every profile's stored session and the vault's key from the
    /// keychain (auth-reset/v1). Asks first; without a terminal it needs
    /// --force (exit 6).
    Reset {
        /// Do not ask.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Args, Debug)]
pub struct LoginCmd {
    /// The portal: its host or https URL. Needed for a profile's first
    /// sign-in; later ones reuse the profile's.
    #[arg(long, value_name = "PORTAL")]
    pub portal: Option<String>,
    /// Your own name for the clinic, kept in local config only and used as
    /// the organization's name in exports.
    #[arg(long, value_name = "NAME")]
    pub clinic: Option<String>,
    /// Your own name for the patient (`adult1`), kept in local config only.
    /// Defaults to the profile's name.
    #[arg(long, value_name = "WHO")]
    pub label: Option<String>,
    #[command(flatten)]
    pub browser: BrowserArgs,
    /// For a stub portal on this machine (`http://127.0.0.1:<port>`) only:
    /// read the session from stdin, in the shape the browser capture hands
    /// over (`cargo run --example stub-portal` prints one), instead of
    /// opening Chrome. Refused for any other portal.
    #[arg(long, conflicts_with = "browser")]
    pub session_stdin: bool,
    /// Replace the session already stored for the profile (sign in again
    /// once it has ended).
    #[arg(long)]
    pub overwrite: bool,
}

#[derive(Subcommand, Debug)]
pub enum ProfilesCmd {
    /// The configured profiles, by name (profile-list/v1).
    #[command(visible_alias = "ls")]
    List,
    /// Add a profile: 1 to 32 lowercase letters, digits, `-` or `_`,
    /// starting with a letter or a digit (profile-add/v1).
    Add { name: String },
    /// Remove a profile with its stored session and the browser profile its
    /// --browser sign-in keeps (profile-remove/v1). Asks first; without a
    /// terminal it needs --force (exit 6).
    Remove {
        name: String,
        /// Do not ask.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum OrgsCmd {
    /// The portals the configured profiles sign in to (org-list/v1). Reads
    /// the local config only.
    #[command(visible_alias = "ls")]
    List,
    /// Whether a host serves an Artemis patient portal (org-list/v1). Sends
    /// one request for its front page and no credential.
    Show {
        /// The portal: its host or https URL.
        portal: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum PatientsCmd {
    /// The profile's patient (patient-list/v1).
    #[command(visible_alias = "ls")]
    List,
}

#[derive(Subcommand, Debug)]
pub enum RecordsCmd {
    /// The patient's records as records-stream/v1: Patient, EpisodeOfCare
    /// (each treatment cycle), Observation (its monitoring-day lab values),
    /// DocumentReference and Binary (report PDFs; messages and the cryo
    /// inventory as text), and MedicationRequest (medication instructions).
    Export(ExportArgs),
}

#[derive(Args, Debug)]
pub struct ExportArgs {
    /// The patient: its id from `artemis patients list`, or its label. May be
    /// omitted: a login reads one patient.
    #[arg(long, value_name = "ID")]
    pub patient: Option<String>,
    /// Only what is dated on or after this day (YYYY-MM-DD). Undated
    /// records are always included (the stream header lists their types in
    /// since_unbounded).
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub since: Option<String>,
    /// Write the stream to stdout (`| medrec import --from artemis`). The
    /// stream is the output, so --json with it is a usage error.
    #[arg(long, conflicts_with = "output")]
    pub ndjson: bool,
    /// Write the stream to DIR/records.ndjson instead (synthetic data only:
    /// real records go straight into medrec).
    #[arg(short, long, value_name = "DIR")]
    pub output: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum DocumentsCmd {
    /// The documents the portal lists: lab and andrology reports and the
    /// like (document-list/v1).
    #[command(visible_alias = "ls")]
    List(RangeArgs),
    /// Save one document, or `--all` of them (document-download/v1,
    /// document-download-batch/v1).
    #[command(visible_alias = "get")]
    Download(DownloadArgs),
}

#[derive(Args, Debug)]
pub struct DownloadArgs {
    /// A document id from `artemis documents list`.
    #[arg(required_unless_present = "all", conflicts_with = "all")]
    pub id: Option<String>,
    /// Every document.
    #[arg(long)]
    pub all: bool,
    /// The file to write (`-` for stdout), or with --all the folder.
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<PathBuf>,
    /// Replace a file that is already there.
    #[arg(long)]
    pub overwrite: bool,
}

/// `artemis api <PATH> [--data JSON]`.
#[derive(Args, Debug, Clone)]
pub struct ApiArgs {
    /// A read under the portal's /portal/ path: patient/getPatientPreference,
    /// patient/listPatientCycles, patient/getPatientCurrentCycle,
    /// patient/getPatientDocuments, message/getMyMessage,
    /// patient/getPatientMedicationInstructions,
    /// appointment/getPatientAppointments, artemisUser/getMyTeam,
    /// patient/listPatientUnsignedConsents,
    /// patient/listPatientInHouseEmbryoInventory,
    /// patient/listPatientOutsideEmbryoInventory,
    /// patient/listPatientSpermInventory,
    /// patient/getPatientUssImageCollections,
    /// patient/getPatientTransferImageCollections, patient/getPatientIntakes,
    /// patient/getCycleJournals or patient/getTodaysData.
    pub path: String,
    /// The JSON body of a POST read; `{}` when absent.
    #[arg(long)]
    pub data: Option<String>,
}
