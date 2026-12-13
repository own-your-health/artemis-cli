# Test fixtures

Every file here is **synthetic**. The field names, types and nesting follow
the portal's answers as `docs/api.md` describes them. Every value, and which
items there are, how many and in what order, was invented for the tests. No
value was copied from an answer.

`portal/` holds the portal API's answers as the stub portal in
`tests/common/mod.rs` serves them. `tests/fixture_shapes.rs` pins the field
names artemis reads.

| File | The answer to |
|---|---|
| `front-page.html` | `GET /` on the portal's host |
| `preference.json` | `patient/getPatientPreference`: the account |
| `cycles.json` | `patient/listPatientCycles`: two treatment cycles |
| `current-cycle.json` | `patient/getPatientCurrentCycle`: three monitoring days, one with no values |
| `documents.json` | `patient/getPatientDocuments`: two report PDFs |
| `messages.json` | `message/getMyMessage`: the envelope, its `body` the message list as JSON text: a message and its reply, and an older one |
| `medications.json`, `medications-empty.json` | `patient/getPatientMedicationInstructions`, with and without instructions |
| `inventory.json` | an inventory list holding one unit (its item fields are not known, so it carries an id only) |
| `empty-list.json` | a list with nothing in it |

The date texts (`createDate`, `stimRowDate`, `createdTime`, the medication
day keys) are in invented formats: the portal's own were not recorded.

Dummy values, enforced by `tests/no_personal_data.rs`:

| Field | Value |
|---|---|
| The patient | `Jane Example` (`Jane`, `Example`) |
| Staff, documents, medications, subjects | names with the word `Example`, or `Main` |
| Email and user name | `@example.com` |
| Phone | `555…` |
| Tokens | built at test time, with `dummy-…` claims |
| Record ids | three digits |

`written-by-v0.1.3.json` is a config, vault and vault key that v0.1.3's own
code wrote, with dummy values: an invented patient, a token with no signature,
a portal on this machine and a made-up vault key.
