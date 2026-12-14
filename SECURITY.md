# Security

Report a vulnerability privately through GitHub's "Report a vulnerability"
(Security tab), not in an issue.

## What artemis touches

- Contacts no server except GitHub, for `self-update`, and the portal you
  name, over https: its front page (`orgs show`, no credential) and the
  reads under `/portal/` (`docs/api.md`). artemis's own requests are each
  sent once, never retried, with a 60-second limit, following only
  redirects on the same host, and carry the user agent the session's token
  names (its `deviceId`, the browser that signed in).
  `artemis api` is held to the same reads, checked before anything is sent,
  and sends no download.
- Never reads the password. The sign-in happens on the portal's own page in
  Chrome (`auth login --browser`); artemis reads the session the page keeps
  in its tab once it is signed in. On that page it also makes one account
  read (`patient/getPatientPreference`) as a request from the page itself,
  sent by Chrome under the browser's own rules with a 10-second limit;
  only its status is kept, for diagnosis.
- Stores one credential per profile, the portal's session: the portal, the
  token, the account's database id, the patient's id and name, when it was
  made and when it ends, as one vault entry. The vault
  (`pk_cli_auth::vault`) is encrypted owner-only files under
  `~/.config/artemis/vault/`, with one key in the keychain (service
  `piekstra.artemis`, account `vault-key`). The entry is
  `<storage name>/<portal>/<label>`. Every write and removal holds one lock,
  `~/.config/artemis/token-refresh.lock`.
- Keeps one Chrome profile per artemis profile for the sign-in:
  `~/Library/Application Support/piekstra.artemis/browser-profile-<storage name>`
  (under `$XDG_DATA_HOME` on Linux), owner-only (`0700`). It holds the
  portal's site storage. `--fresh-profile` signs in without it.
- Writes only where asked: `documents download` (owner-only `0600` files,
  never replacing one without `--overwrite`, each checked against what its
  name says it is) and `records export -o` (a stub portal on this machine
  only).
- `auth logout --profile <NAME>` removes the profile's session, then its
  Chrome profile. With Chrome open on it the session is gone, the Chrome
  profile stays, and the command is an error. `profiles remove <NAME>` starts
  with the Chrome profile and, with Chrome open on it, removes nothing; then it
  removes the session and the profile. Neither needs the vault's key. With the
  keychain out of reach both stop with nothing removed. `auth reset` removes
  every session and the vault key, for every `--config`, since all of them
  share the vault. None contacts the portal: its token ends on its own, about
  three hours after the sign-in.
- `profiles leftovers` lists what is kept under a storage name that no profile
  in the config has, and `--remove` deletes it after asking.
- A keychain dialog that is denied stops `auth login` before the window opens,
  with nothing changed. While it is open, the command waits at a terminal;
  without one, it ends after 60 seconds with exit 3 (`key_not_read`), and
  `ARTEMIS_KEYCHAIN_WAIT` sets another wait.
- The config file holds the profile names, their storage names, and each one's
  portal, clinic name and label. The first storage name written to it leaves a
  copy of the file as it was beside it, `config.json.before-storage-names`
  (owner-only), for going back to a release before.

## What artemis never does

- Writes to the portal: no message is sent, no journal entry, upload, form or
  signature saved, no terms accepted, no account setting changed.
- Sends a record or its contents anywhere but stdout or a file you name.
