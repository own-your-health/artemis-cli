# AGENTS.md — artemis-cli

`artemis` is a read-only CLI for the Artemis Patient Portal, the patient
portal fertility clinics on the Artemis EMR give their patients, each on the
clinic's own host. It signs in as the patient, reads the API
the portal's own web app calls, and emits FHIR for medrec, a
personal medical-records system (`records-stream/v1`, `medrec import --from
artemis`). It conforms to piekstra-cli/1 and the `health-records/v1` and
`documents/v1` profiles, on the `pk-cli-*` crates from
[cli-common](https://github.com/piekstra/cli-common) and `pk-med-records`
from [medical-common](https://github.com/own-your-health/medical-common), which
owns the records stream, the export file and the profile's DTOs. Every
`pk-cli-*` stays on the cli-common tag medical-common pins.

## Layout

| File | Owns |
|---|---|
| `src/cli.rs` | the clap tree |
| `src/app.rs` | the commands, argument checks, output; `Env` (where sessions are kept, and whether the run is hermetic) and `run`, which the in-process tests call |
| `src/auth.rs` | `auth login` (the portal's own page in Chrome, its session read from the tab), the token's claims, `status`, `logout`, `reset` (`reset_done`, `auth-reset/v1`'s shared fields); `LoginSettings`, the profile's portal, clinic and label in config |
| `src/session.rs` | `SessionStore`: a profile's session in the vault, keyed `<storage name>/<portal>/<patient>`; the only code that knows where it lives |
| `src/portal.rs` | the portal: `PortalAddress`, `probe` (the front page), `Api` (reads, downloads), `READS` and `check_read`, and how answers map to exit codes |
| `src/model.rs` | the portal's answers, every field optional and lenient about its JSON type |
| `src/pull.rs` | `Reader`, the documents listing and the export: every list in order, skips, `--since` |
| `src/fhir.rs` | the FHIR mapping, by hand |
| `docs/api.md` | the route decision, every call, and the traps |

## Medical data rules

These are the project's rules and are not negotiable.

- The repository carries no personal data, in code, fixtures, docs, commits,
  pull requests or issues: no names, clinics a user goes to, ids or real
  answers. Fixtures are synthetic (`tests/fixtures/README.md`);
  `tests/no_personal_data.rs` scans every tracked file and checks every
  identity field in the fixtures against its dummy value.
- Records and their contents are never sent to an outside service: no
  health-data aggregator, cloud OCR or other company's API. A Claude session
  is not one of these. A session may read records
  when the work needs it (debugging an export, mapping the portal's field
  names); real data stays out of tracked files, commits, pull requests and
  issues, and out of messages to other sessions unless they need it. A raw
  capture is deleted from `/tmp` once it has served.
- `records export -o DIR` is refused for a real portal (only a stub on this
  machine, `http://`, may write a file); real records go straight into
  medrec through a pipe.
- No FHIR, SMART or DICOM libraries, no aggregators, no one else's
  integration. The project's own crates (cli-common, medical-common) are
  not third party. General-purpose crates are fine.
- Read-only. artemis sends only the portal's reads (`portal::READS`); a
  write would need SPEC §1.3's confirmation gate and a change to this
  paragraph in the same commit.
- No credential, token or cookie is printed, logged or put on a command
  line. artemis never sees the password: the sign-in happens on the
  portal's page.

## Profiles and sessions

A profile is cli-common's (`pk_cli_config::profile`, DESIGN.md §2.5):
configured in artemis's config (`profiles add`) and named by `--profile` on
every command that uses a sign-in (`pk_med_records::require_profile`,
medical-common DESIGN.md §1.1; missing, malformed or unknown is exit 2 listing
the configured names; a lone profile is never picked). A profile's settings
(portal, clinic name, label) are saved by its first successful sign-in, before
the session: they name the vault entry, so a removal finds it without the
vault's key.

What is kept for a profile is named by `StoredProfile::storage()`, never by the
profile's name, which a rename changes. Every write and removal of a session
goes through `SessionStore::lock`, which is not re-entrant. `auth login`
stops with nothing changed when `held` returns an error: the keychain did not
give the key. `auth logout`, `profiles remove` and `auth reset` remove without
reading an entry and need no key; removing a leftover reads the key first.
A key read without a terminal ends after 60 seconds (exit 3, `key_not_read`):
stop calling the command and tell the owner, since each run raises another
dialog.

A session is one vault entry (`pk_cli_auth::vault::Vault::for_binary`: one
keychain item, `vault-key` in `piekstra.artemis`, and an encrypted file per
entry under `~/.config/artemis/vault/`). It holds the JWT the portal's page
keeps in `sessionStorage` (`jwtToken`), the account's `dbId`, and what the
token's claims say: the patient and its end (`exp`, about three hours). A
session past its end is exit 3 before any request. `profiles remove` removes
the browser profile and the session before the profile; `auth reset` is
`Vault::clear` under the lock.

## The portal

Read `docs/api.md` before changing a call. Every call artemis sends itself
is one request, never retried, 60 seconds at most, following only same-host
redirects, with `authorization: Bearer <jwt>`, `dbid` and the token's
`deviceId` as its user agent. The one exception is the sign-in capture's
account read (`portal::page_request`), which Chrome sends from the
signed-in page with a 10-second limit. A 401 or 403, or the app's HTML
where JSON was asked for, is an ended session (exit 3); a 404 is exit 4;
anything else exit 5. A list that fails during an export is a skip in the
trailer; an ended session ends the stream incomplete.

Every sign-in sends a one-time code to the account's email or phone. Tests
never sign in; a real sign-in is one attempt by the account's holder, never
retried.

Map a new call by reading the app's code and the requests it sends (the
`browser-explore` loop). Be gentle: one request at a time, no bulk
crawling.

## Tests are offline, always

`cargo test` reads no real keychain item or browser profile, contacts
nothing beyond loopback, and reads no real record.

- `tests/common/mod.rs`: a stub portal on 127.0.0.1, answering from
  `tests/fixtures/portal/`, holding one session (a test-made JWT and the
  database id), and logging every request.
- `tests/e2e.rs`: every command in process (`app::run`) against the stub,
  with sessions in `Vault::new(MemoryKeys, dir)` stored as a sign-in would:
  export, `--since`, skips, an ended token, a session the portal dropped,
  documents, the passthrough's refusals, sign-out, reset; a sign-in through
  `Env::stub_session`, a keychain that does not give the key, and what v0.1.3
  stored.
  It asserts no request outside the reads is ever sent.
- `tests/cli_surface.rs`: the binary, with `ARTEMIS_KEYCHAIN_SERVICE` set to
  an empty service and a per-test `XDG_CONFIG_HOME`; only paths that store no
  session: every `--help`, exit codes, the JSON error, `info`, completions,
  `NO_COLOR`, the sign-in's argument checks against the stub.
- `tests/fixture_shapes.rs`: the fixtures' keys against the portal's field
  names, and the models over the fixtures.
- `tests/profile_required.rs`: every command, with whether it needs a login
  (pk-med-records' `command_tests!`). A new command is added to its table.
- `tests/no_personal_data.rs`.

`examples/stub-portal.rs` runs the same stub as a process, for driving the
installed binary by hand (README § Development).

`make verify` = fmt-check, clippy, test, smoke.
