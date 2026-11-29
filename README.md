# artemis

Unofficial; not affiliated with or endorsed by the maker of Artemis or any
clinic.

`artemis` is for anyone whose fertility clinic gives its patients the
"Artemis Patient Portal", a web app on the clinic's own address. It signs
in to the portal as you, on the portal's own page, and reads your records:
your treatment cycles and each monitoring day's lab values, the report PDFs
the clinic shares, messages, medication instructions and the cryo
inventory. It writes them as FHIR (`records-stream/v1`), which
[medrec](https://github.com/own-your-health/medrec-cli) files
(`medrec import --from artemis`) and any other reader of the stream can use.
It is read-only: it sends the portal's own reads, and nothing that changes
anything there.

Artemis publishes no patient FHIR API and has no developer program, so
there is nothing to register. artemis reads the API the portal's own web app
calls, as the patient, with the patient's sign-in. `docs/api.md` records how
that was decided and every call artemis makes.

## The portal's terms

The sign-in page links no terms. The portal shows its terms to signed-in
patients; artemis does not read or accept them. artemis reads only your own
records, one request at a time, and changes nothing in the portal.

## Install

```sh
cargo install --git https://github.com/own-your-health/artemis-cli --locked
# or download a release: artemis-<target>.tar.gz, then `artemis self-update` later
```

## Quick start

```sh
artemis profiles add me
artemis orgs show <portal host>     # is it an Artemis portal? one request, no sign-in
artemis auth login --browser --profile me --portal <portal host> --clinic "My clinic"
artemis records export --profile me --ndjson | tail -1    # the trailer: what was read

# File the records with medrec (it runs the export itself):
medrec config set providers artemis
medrec import --from artemis --from-profile me --patient <ID> --profile <records folder>
```

`<portal host>` is the address you open the portal at. `<ID>` is the
patient id `artemis patients list --profile me` prints.

## What needs you

| Step | When | What you do |
| --- | --- | --- |
| The sign-in | every sign-in | in the Chrome window artemis opens: your user name and password, then the access code the portal emails or texts you |
| The macOS Keychain | the first run of a new or upgraded binary: run `artemis auth key` then | allow it to read artemis's one vault key ("Always Allow"); `auth key` says whether it was Always Allow |

## How long a sign-in lasts

A session lasts about three hours (the token's own end, which `auth status`
shows), and the portal offers no way to renew it, so a pull usually starts
with a sign-in. Once it has ended, every command that reads the portal is
exit 3, before any request, and names the sign-in to run.
`artemis auth status --profile <NAME> --check` asks the portal whether it
still takes the session.

## Use

One profile per portal account:

```sh
artemis profiles add me
artemis auth login --browser --profile me --portal <portal host>
artemis auth status --profile me --check    # one read: does the portal still accept the session?
artemis patients list --profile me
artemis documents list --profile me
artemis documents download --all --profile me -o ~/Archive/Clinic
artemis records export --profile me --ndjson | head -1    # the stream's header

# One read of the portal's API, printed as the JSON it answers (docs/api.md lists them):
artemis api patient/listPatientCycles --profile me
```

Every command that reads a portal takes `--profile <NAME>` (or
`ARTEMIS_PROFILE`). There is no default profile, and a lone profile is never
picked: without one, or with one not configured, the command is exit 2 and
lists the configured profiles. `profiles`, `orgs`, `auth key`, `auth reset`,
`info`, `self-update` and `completions` take no `--profile`.

Every command takes `--json` and prints one schema-tagged document, except
`records export --ndjson`, whose NDJSON stream is the output (`--json` with
it is exit 2).

| Command | Output schema |
| --- | --- |
| `patients list` | `patient-list/v1` |
| `records export` | `records-stream/v1` (NDJSON) |
| `documents list` / `download` | `document-list/v1` / `document-download/v1`, `document-download-batch/v1` |
| `orgs list` / `show` | `org-list/v1` |
| `api` | `api-response/v1`: the portal's answer as it gives it |
| `auth login` / `status` / `logout` / `reset` | `auth-login/v1` / `auth-status/v1` / `auth-logout/v1` / `auth-reset/v1` |
| `auth key` | `auth-key/v1`: whether the keychain gave the vault's key, whether it asked, and the grant |
| `profiles list` / `add` / `remove` | `profile-list/v1` / `profile-add/v1` / `profile-remove/v1` |
| `info` | `cli-info/v1`: profiles `health-records/v1` and `documents/v1`, capability `login-profiles` |

Exit codes: 0 ok, 2 usage, 3 not signed in or the session has ended, 4 not
found (a host that is not an Artemis portal, a document id the portal does
not list), 5 the portal's answer could not be read or it failed, 6 a
destructive command (`auth reset`, `profiles remove`) without a terminal to
ask on and without `--force`. `auth key` uses 3 for the keychain: a dialog
needed under `--no-dialog`, a read refused, or `--wait` run out. It uses 1
for a missing or unreadable vault key or another keychain failure, and 2
for `--no-dialog` where the platform cannot read without one (Linux).

## Signing in

`auth login --browser` opens the portal in Chrome, in a browser profile kept
for that artemis profile alone, so one account's window never opens signed
in as another. The password, the page's reCAPTCHA and the one-time access
code all stay on the portal's page; artemis never sees the password and
never stores it. Once the page shows a signed-in page (the calendar, today,
results or documents), artemis reads the session the page keeps in its tab
and, from that page, reads your account once. It then closes the window,
checks the session with a second account read of its own, and stores it.
Every read artemis sends carries the user agent of the browser that signed
in, which the portal's token names. `--fresh-profile` signs in from an empty browser profile.

With a session already stored for the profile, `auth login` is exit 2
unless `--overwrite`. A later sign-in reuses the profile's portal, so
`--portal` is needed only the first time.

| What | Where | Removed by |
| --- | --- | --- |
| The session: the portal, the token, the account's database id, the patient's id and name, when it was made and when it ends; one entry `<profile>/<portal>/<patient>` | artemis's vault: one encrypted, owner-only (`0600`) file per entry under `~/.config/artemis/vault/`, sealed with one key, the keychain item `vault-key` in service `piekstra.artemis` | `artemis auth logout --profile <NAME>`; `artemis auth reset` removes every entry and the key |
| The Chrome profile the sign-in uses, one per profile | `~/Library/Application Support/piekstra.artemis/browser-profile-<profile>`, owner-only (`0700`); under `$XDG_DATA_HOME` on Linux | `artemis auth logout --profile <NAME>`, after the session |
| The profile's portal, clinic name and label | artemis's config file | `artemis profiles remove <NAME>`, after its session and browser profile |

## What the export carries

| Portal | FHIR |
| --- | --- |
| The signed-in patient | `Patient` |
| Each treatment cycle | `EpisodeOfCare` |
| Each monitoring day's lab values (the current cycle's) | one `Observation` per value: LOINC for FSH, LH, estradiol, progesterone, TSH and beta hCG, the value spelled as the portal spells it, a UCUM unit only when the portal writes one, the day, and the cycle (extension `workflow-episodeOfCare`) |
| Documents (lab and andrology reports and the like) | `DocumentReference` and `Binary` |
| Messages, with their replies | `Communication`, a reply naming the message it answers |
| Medication instructions | one `MedicationRequest` per instruction, and the portal's JSON of them as a `DocumentReference` and `Binary` |
| The cryo inventory | one `Specimen` per stored unit, the portal's item kept whole as its note |

Every resource carries `meta.source` `artemis:portal`, a stable id, and a
tag saying it was mapped from the portal. A `Binary` follows the resource
that names it. What the portal does not serve the patient (a list that
fails, a file that is not the PDF it claims to be) is a skip in the stream's
trailer with its code, not an error. A session that ends mid-export ends the
stream incomplete (`complete: false`, exit 3), and medrec files nothing from
it.

`--since D` leaves out what is dated before D. The patient, the cycles, the
medication instructions and the inventory are always included; the header
lists their types in `since_unbounded`.

`-o DIR` writes the stream to a file in `DIR` instead (`0600`, under a
temporary name renamed into place). It is for a stub portal on this machine
only: against a real portal it is exit 2, and real records go straight into
medrec.

## Development

`make verify` runs fmt-check, clippy, the tests and the smoke test. The
tests are offline: a stub portal on 127.0.0.1 answers from synthetic
fixtures (`tests/fixtures/README.md`), and sessions live in an in-memory
vault. See `AGENTS.md` and `CONTRIBUTING.md`.

To try artemis by hand on synthetic data, run the same stub as a process and
point artemis at a scratch vault:

```sh
cargo run --example stub-portal        # prints its address, then a session line
export XDG_CONFIG_HOME=$(mktemp -d) ARTEMIS_KEYCHAIN_SERVICE=piekstra.artemis.stub
artemis profiles add test
printf '%s' '<the session line>' | artemis auth login --session-stdin --profile test --portal <address>
```

The browser sign-in reads https pages only, so it is not driven against the
stub. `--session-stdin` stores the session it would hand over, and is
refused for any portal but a stub on this machine.
`STUB_SCENARIO` (`documents-fail`, `bad-pdf`, `no-medications`,
`expire-after=N`) makes it answer the way the tests' cases do.

## License

Copyright (C) 2026 Caleb Piekstra. Licensed under the GNU Affero General
Public License, version 3 only (AGPL-3.0-only); see LICENSE.
