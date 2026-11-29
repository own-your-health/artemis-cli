//! The test suite's stub portal as a process, for trying artemis by hand on
//! synthetic data: `cargo run --example stub-portal`. It prints two lines:
//! the portal's address, then a session in the shape the browser capture
//! hands over, to pipe as it is:
//!
//! ```sh
//! printf '%s' '<the second line>' | artemis auth login --session-stdin --profile test --portal <address>
//! ```
//!
//! The browser sign-in reads https pages only, so it is not driven against
//! the stub; `--session-stdin` stores the same session it would.
//!
//! Point artemis at a scratch vault while doing so, so nothing reaches the
//! real one:
//!
//! ```sh
//! export XDG_CONFIG_HOME=$(mktemp -d) ARTEMIS_KEYCHAIN_SERVICE=piekstra.artemis.stub
//! ```
//!
//! `STUB_SCENARIO` takes a comma-separated list of the cases the tests use:
//! `documents-fail`, `bad-pdf`, `no-medications`, `expire-after=N`.

#[path = "../tests/common/mod.rs"]
mod common;

fn main() {
    let mut scenario = common::Scenario::default();
    for case in std::env::var("STUB_SCENARIO").unwrap_or_default().split(',') {
        match case.trim() {
            "" => {}
            "documents-fail" => scenario.documents_fail = true,
            "bad-pdf" => scenario.bad_pdf = true,
            "no-medications" => scenario.no_medications = true,
            other => match other.strip_prefix("expire-after=").map(str::parse) {
                Some(Ok(n)) => scenario.expire_after = Some(n),
                _ => {
                    eprintln!("unknown STUB_SCENARIO case `{other}`");
                    std::process::exit(2);
                }
            },
        }
    }
    let stub = common::Stub::start(scenario);
    println!("{}", stub.origin());
    let session = serde_json::json!({
        "t": common::token(common::LATER),
        "d": common::DB_ID,
        "p": serde_json::json!({ "firstName": "Jane", "lastName": "Example" }).to_string(),
    });
    println!("{session}");
    loop {
        std::thread::park();
    }
}
