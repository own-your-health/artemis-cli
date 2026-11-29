//! The test suite's stub portal as a process, for trying artemis by hand on
//! synthetic data: `cargo run --example stub-portal`, then sign in to the
//! address it prints with `auth login --browser`. Its front page signs in by
//! itself, as the portal's page does once a person has, so the browser
//! capture runs end to end with no password.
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
    println!("portal {}", stub.origin());
    loop {
        std::thread::park();
    }
}
