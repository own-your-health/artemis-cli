//! Every command names its login, and nothing picks one silently
//! (medical-common DESIGN.md §1.1). The tests are pk-med-records'; this is
//! artemis's command table.

use clap::CommandFactory;
use pk_med_records::test_util::commands::{Commands, Needs::*};

fn commands() -> Commands {
    Commands::new(
        env!("CARGO_BIN_EXE_artemis"),
        artemis::cli::Cli::command(),
        // The arguments leave only the command's login missing.
        &[
            ("auth login", &["--browser", "--portal", "portal.invalid"], Login),
            ("auth status", &[], Login),
            ("auth logout", &[], Login),
            ("auth key", &[], Nothing),
            ("auth reset", &[], Nothing),
            ("patients list", &[], Records),
            ("records export", &["--ndjson"], Records),
            ("documents list", &[], Records),
            ("documents download", &["doc-1"], Records),
            ("api", &["patient/listPatientCycles"], Login),
            ("orgs list", &[], Nothing),
            ("orgs show", &["http://portal.invalid"], Nothing),
            ("profiles list", &[], Nothing),
            ("profiles add", &["adult9"], Nothing),
            ("profiles rename", &["adult1", "adult9"], Nothing),
            ("profiles remove", &["adult1"], Nothing),
            ("profiles leftovers", &[], Nothing),
            ("self-update", &["--check"], Nothing),
            ("completions", &["bash"], Nothing),
            ("info", &[], Nothing),
        ],
    )
    // `auth status` of a profile that never signed in does not open the vault.
    .reads_a_sign_in(&["profiles", "leftovers"])
}

pk_med_records::command_tests!(commands());
