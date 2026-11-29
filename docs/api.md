# The Artemis patient portal API

Artemis is a fertility EMR. A clinic network on it gives its patients the
"Artemis Patient Portal": a React web app on the clinic's own host
(`https://<portal host>`, written `PORTAL` below) that calls a JSON API on
the same host under `/portal/`. artemis calls that API the way the app does.
Everything below was read from the app's code and the requests it sends,
except where it says otherwise.

## Route

| Question | Answer |
| --- | --- |
| A patient FHIR API (ONC certified, SMART on FHIR) | None found. ONC's Certified Health IT Product List (chpl.healthit.gov) has no listing under the name Artemis. On the portal host, `/.well-known/smart-configuration`, `/fhir/metadata`, `/fhir/r4/metadata`, `/metadata` and `/swagger` answer the web app's HTML page (its catch-all route), not FHIR |
| A developer program | None published |
| The portal's terms on automated access | The sign-in page links no terms. The portal serves its terms to signed-in patients (`location/getTermsAndConditionDoc`); artemis does not read or accept them |
| The route | The portal's own API, signed in as the patient, read-only |

artemis signs in as the patient and reads what the portal shows them, one
request at a time, each list read once.

## Sign-in

The sign-in happens on the portal's own page, in a Chrome window artemis
opens with the profile's own browser profile (`auth login --browser`):

1. User name and password. The page asks the API for the account's database
   (`portal/login/getDbId`), then signs in (`portal/login/authenticate`). The
   page loads reCAPTCHA, and the API's request types carry a
   `reCaptchaToken` field. Whether the password step checks it has not been
   confirmed, so artemis does not send the password itself.
2. A one-time access code. The page lists where
   it can send one (`portal/patient/getTwoFactorListByUsername`): the
   account's email address and its mobile number, both masked. The emailed
   code has 8 digits and expires after 15 minutes
   (`portal/login/verifyPatientEmailCode`).
3. The page lands on a signed-in page (normally the calendar) and keeps the
   session in the tab's `sessionStorage`: `jwtToken` (a JWT), `dbId`,
   `username` and `patientData`. On `/calendar`, `/todays`, `/results` or
   `/docs-and-images` the capture reads them, makes one account read from
   the page (see Traps) and closes the window.

The JWT's claims are `sub`, `aud`, `iss`, `exp`, `patientId`, `dbId`,
`tokenVersion`, `adminMode` and `deviceId` (the browser's user agent).
`exp` is about three hours after the sign-in. The app has no refresh call, so
a pull after that signs in again, code included.

## Calls

Every call goes to `PORTAL/portal/<area>/<call>` with these headers:

| Header | Value |
| --- | --- |
| `authorization` | `Bearer <jwtToken>`; the token alone is refused with 403 |
| `dbid` | the `dbId` the sign-in kept |
| `appversion` | the web app's version (`1.6.7` in the app's code) |
| `screenname` | the page that asks (`calendar`, `results`, ...); informational |
| `content-type` | `application/json` |
| `user-agent` | the token's `deviceId` claim, the browser that signed in (see Traps); without that claim, `artemis/<version>`, and `auth login` says so when its check is refused |

Reads are `GET`, or `POST` with a JSON body (`{}` when it takes none).
Answers are JSON: a list, or an object.

### Reads artemis uses

| Call | Method and body | Answer |
| --- | --- | --- |
| `patient/getPatientPreference` | `POST {}` | the account: `patientId`, `dbId`, `email`, `username`, `phoneList[]`, `emailList[]`, `tokenVersion`. A pure read; `auth status --check` uses it |
| `patient/listPatientCycles` | `GET` | the treatment cycles: `id`, `cycleNumber`, `createDate` |
| `patient/getPatientCurrentCycle` | `GET` | the current cycle with `stimRows[]` (one per monitoring day: `stimRowDay`, `stimRowDate`, `called`, and one field per lab value, such as `fsh`) and `portalEmbryoResults[]` |
| `patient/getPatientDocuments` | `POST {}` | the documents: `id`, `patientId`, `dbId`, `name`, `description`, `category` (`Lab Results`, `Andrology`, ...), `portalReportTab`, `type` (a MIME type), `size`, `path`, `createdTime`, `readFlg` |
| `patient/getDocumentContent` | `POST` the document's object, as listed | the file as base64 text, labelled `content-type: application/json` |
| `message/getMyMessage` | `GET` | `{"body", "apiVersion": "V2", "metadata"}`; `body` is a JSON string holding the message list: `id`, `msgSubject`, `textOnlyContent`, `templatedContent`, `senderFirstName`, `senderLastName`, `senderType`, `msgDateTime` (epoch milliseconds), `unread`, `participants[]`, `subMessages[]`, `attachments[]` |
| `patient/getPatientMedicationInstructions` | `POST {"startDateStr"}` | `upcomingInstructions`: by day, then by group, a list of instructions each naming `id`, `medicationName`, and `am` or `pm` (the app's medication page reads it so; its other fields were not decoded) |
| `appointment/getPatientAppointments` | `POST {"startDate", "entityInfo": null, "opsEnabled"}` | the appointments |
| `artemisUser/getMyTeam` | `GET` | the care team: `firstName`, `lastName`, `title`, `credentials`, `city`, `state` |
| `patient/listPatientUnsignedConsents` | `POST {}` | consents waiting for a signature: `consentTypeName`, `docusignStatusFlg`, `createdDate` |
| `patient/listPatientInHouseEmbryoInventory`, `patient/listPatientOutsideEmbryoInventory`, `patient/listPatientSpermInventory` | `GET` | the cryo inventory |
| `patient/getPatientUssImageCollections`, `patient/getPatientTransferImageCollections` | `POST {}` | ultrasound and embryo transfer image collections |
| `patient/getPatientIntakes` | `POST {}` | intake questionnaires |
| `patient/getCycleJournals` | `POST {}` | the patient's own cycle journal |

The item shapes of the appointment, inventory, image, intake and journal
answers are not documented here. artemis keeps an inventory item whole and
exports none of the others, rather than guessing at their fields.

### What the export makes of them

| Portal | records-stream/v1 |
| --- | --- |
| the account and `patientData` | `Patient` |
| a cycle | `EpisodeOfCare` (the cycle), referenced by its lab values |
| a stim row's lab value | `Observation` per value: LOINC where one is known, UCUM unit, `effectiveDateTime` from `stimRowDate`, `episodeOfCare` extension to the cycle |
| a document | `DocumentReference` with its `Binary` (the PDF) |
| a message | `Communication`: `sent`, sender and recipient, the subject as `topic`, the text as `payload.contentString`; a reply names its message in `inResponseTo` |
| medication instructions | `MedicationRequest` per instruction (the medication's name, `authoredOn` the day, `dosageInstruction.text` the group and AM or PM), and the answer as an `application/json` `DocumentReference` and `Binary` |
| cryo inventory | `Specimen` per stored unit, never `Observation`, so it is never merged with lab results; the item is kept whole as its note until its fields are known |
| appointments, the care team | not exported; `api` reads them |

### Writes, which artemis never sends

`patient/submitCycleJournal`, `patient/fileUpload`,
`patient/removeArtemisDocument`, `patient/savePatientIntakeQuestionnaire`,
`patient/changePatientPassword`, `patient/changePatientUsername`,
`patient/deletePortalAccount`, `patient/getDocusignUrl` (it starts a signing
session), `treatmentTracker/reviewDocument`,
`appointment/rescheduleApptForFinanceConsult`. `api` refuses every path
outside the reads above before a request is made.

## Traps

- **The medication day is `YYYY-MM-DD`.** The app's code writes most dates
  as `MM/DD/YYYY`, but the portal answers HTTP 500 to `startDateStr` in that
  form (checked on a real account, v0.1.2) and reads `2030-03-07` or an
  empty body. artemis sends today as `YYYY-MM-DD`; a failure there is a
  skip, not an error.

- **The token needs `Bearer`.** The raw `jwtToken` value is 403.
- **A download is base64 text with JSON's content type.** Parsed as JSON it
  fails on the first character. artemis decodes it and checks the bytes
  against the document's `type` (a PDF starts `%PDF`).
- **A download is a POST of the whole listed document**, not of its id.
- **Messages are double-encoded**: the answer's `body` is a string holding
  the JSON list.
- **Lab values live in the cycle**, one field per analyte on each monitoring
  day's row, not in a results list. A field is absent when that day did not
  measure it.
- **Every page reloads the app.** Links are full page loads, so a script
  hooked into one page loses its hook on the next.
- **The session lives in the tab.** `sessionStorage` is per tab: a new tab or
  a restarted browser is signed out, so the capture reads the session from
  the tab that signed in.
- **The token names its browser.** Its `deviceId` claim is the user agent
  of the browser that signed in. artemis sends that as its own user agent
  on every read; v0.1.0 sent `artemis/<version>`, and the first real
  sign-in's check read was refused (403).
- **The token is taken on a signed-in page only.** After the access code
  the page sets the session's token and may pass through other pages (the
  terms, an account choice) before the calendar. The capture waits for a
  signed-in page (`/calendar`, `/todays`, `/results`, `/docs-and-images`),
  and there makes the account read once the page's way. `auth login` prints
  that page and that read's status when its own check from outside the page
  is refused, which tells an outside refusal from a session not yet whole.
