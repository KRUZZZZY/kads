//! Validation of the `json-file` probe keys in quotas.toml (D-56).

use std::collections::BTreeMap;
use std::path::Path;

use kads_core::config::from_sources;

const ACCOUNTS: &str = "[[account]]\nname = \"codex\"\nprovider = \"openai\"\ncheck_config_dir = false\n";
const PROVIDERS: &str = "[[provider]]\nname = \"openai\"\nadapter = \"fake\"\n";

/// The config with `probe` as its quotas.toml, or the rejection text.
fn check(probe: &str) -> Result<(), String> {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), "[repo]\nname = \"x\"\npath = \"x\"\n".to_string());
    sources.insert("providers.toml".to_string(), PROVIDERS.to_string());
    sources.insert("accounts.toml".to_string(), ACCOUNTS.to_string());
    sources.insert("quotas.toml".to_string(), probe.to_string());
    from_sources(Path::new("."), &sources).map(|_| ()).map_err(|e| format!("{e:?}"))
}

fn json_file(extra: &str) -> String {
    format!(
        "[[probe]]\nname = \"p\"\nkind = \"json-file\"\npath = \"/tmp/state.json\"\naccount = \"codex\"\nwindow = \"seven_day\"\n{extra}\n"
    )
}

#[test]
fn a_complete_json_file_probe_is_accepted() {
    let text = json_file("remaining_pointer = \"/last_usage/weekly_remaining_percent\"\nresets_at_pointer = \"/last_usage/weekly_resets_at\"\n");
    assert_eq!(check(&text), Ok(()));
    assert_eq!(check(&json_file("used_pointer = \"/used\"\n")), Ok(()));
}

#[test]
fn a_json_file_probe_needs_an_account_a_known_window_and_one_pointer() {
    let no_account = json_file("used_pointer = \"/used\"\n").replace("account = \"codex\"\n", "");
    assert!(check(&no_account).unwrap_err().contains("kind json-file needs an account"));

    let bad_window = json_file("used_pointer = \"/used\"\n").replace("seven_day", "daily");
    assert!(check(&bad_window).unwrap_err().contains("window 'daily' is not one of"));

    assert!(check(&json_file("")).unwrap_err().contains("needs used_pointer or remaining_pointer"));
    assert!(check(&json_file("used_pointer = \"/a\"\nremaining_pointer = \"/b\"\n"))
        .unwrap_err()
        .contains("set used_pointer or remaining_pointer, not both"));
}

#[test]
fn pointers_start_with_a_slash() {
    let text = json_file("remaining_pointer = \"last_usage/weekly\"\n");
    assert!(check(&text).unwrap_err().contains("must be a JSON pointer starting with '/'"));
}

#[test]
fn the_json_file_keys_are_for_that_kind_only() {
    let text = "[[probe]]\nname = \"c\"\nkind = \"command\"\ncommand = [\"true\"]\nwindow = \"seven_day\"\n";
    assert!(check(text).unwrap_err().contains("window and the *_pointer keys are for kind json-file only"));
}
