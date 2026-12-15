//! Every command names its login, and nothing picks one silently
//! (medical-common DESIGN.md §1.1). The tests are pk-med-records'; this is
//! athena's command table.

use clap::CommandFactory;
use pk_med_records::test_util::commands::{Commands, Needs::*};

fn commands() -> Commands {
    Commands::new(
        env!("CARGO_BIN_EXE_athena"),
        athena::cli::Cli::command(),
        // The arguments leave only the command's login missing.
        &[
            ("auth login", &["--org", "sandbox"], Login),
            ("auth status", &[], Login),
            ("auth logout", &[], Login),
            (
                "auth relabel",
                &["--org", "clinic", "--from", "a", "--to", "b"],
                Login,
            ),
            ("auth key", &[], Nothing),
            ("auth reset", &[], Nothing),
            ("patients list", &[], Records),
            ("records export", &["--ndjson"], Records),
            ("documents list", &[], Records),
            ("documents download", &["--all", "-o", "out/"], Records),
            ("billing open", &[], Nothing),
            ("billing show", &["page.pdf"], Nothing),
            ("billing export", &["page.pdf", "--ndjson"], Nothing),
            ("api", &["GET", "Patient/x"], Login),
            ("profiles list", &[], Nothing),
            ("profiles add", &["adult9"], Nothing),
            ("profiles rename", &["adult1", "adult9"], Nothing),
            ("profiles remove", &["adult1"], Nothing),
            ("profiles leftovers", &[], Nothing),
            (
                "profiles migrate",
                &["adult1", "--org", "clinic", "--patient", "x"],
                Nothing,
            ),
            ("config path", &[], Nothing),
            ("config show", &[], Nothing),
            (
                "config set client-id",
                &["0oaEXAMPLE", "--env", "preview"],
                Nothing,
            ),
            ("config set redirect-ports", &["47816"], Nothing),
            ("config set scope-version", &["v1"], Nothing),
            ("config set practice", &["clinic"], Nothing),
            ("config unset client-id", &["--env", "preview"], Nothing),
            ("config unset redirect-ports", &[], Nothing),
            ("config unset scope-version", &[], Nothing),
            ("config unset practice", &["clinic"], Nothing),
            ("orgs list", &[], Nothing),
            ("orgs search", &["x"], Nothing),
            ("orgs refresh", &["--url", "http://example.com/x"], Nothing),
            ("registration", &[], Nothing),
            ("self-update", &["--check"], Nothing),
            ("completions", &["bash"], Nothing),
            ("info", &[], Nothing),
        ],
    )
    // `auth status` of a profile with no sign-in never opens the vault.
    .reads_a_sign_in(&["profiles", "leftovers"])
}

pk_med_records::command_tests!(commands());
