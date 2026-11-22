//! D-120: lanes in `lanes.d/*.toml` load after `lanes.toml`, report errors at their own file and
//! line, are editable, and are watched.

use std::fs;
use std::path::Path;

use kads_core::config::edit::{apply_edit, set_lane_field};
use kads_core::config::watch::{ConfigWatcher, WatchOutcome};
use kads_core::config::{is_lane_include, lane_includes, ConfigSet};

const REPO: &str = "[repo]\nname = \"x\"\npath = \"/tmp/x\"\n";
const PROVIDERS: &str = "[[provider]]\nname = \"fake\"\nadapter = \"fake\"\n\n[[model]]\nid = \"m\"\nprovider = \"fake\"\n";
const LANES: &str = "# main\n[[lane]]\nname = \"a\"\nrunner = { model = \"m\" }\n";
const DISABLED: &str = "# kept for later\n[[lane]]\nname = \"b\"\nenabled = false\nrunner = { model = \"m\" }\n";

fn home() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "repo.toml", REPO);
    write(dir.path(), "providers.toml", PROVIDERS);
    write(dir.path(), "lanes.toml", LANES);
    write(dir.path(), "lanes.d/disabled.toml", DISABLED);
    dir
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn include_names_are_toml_files_under_lanes_d() {
    assert!(is_lane_include("lanes.d/disabled.toml"));
    assert!(is_lane_include("lanes.d/old/haiku.toml"));
    assert!(!is_lane_include("lanes.d/notes.md"));
    assert!(!is_lane_include("lanes.d/../repo.toml"));
    assert!(!is_lane_include("lanes.d/.hidden.toml"));
    assert!(!is_lane_include("lanes.toml"));
}

#[test]
fn included_lanes_follow_the_main_file_in_path_order() {
    let dir = home();
    write(dir.path(), "lanes.d/a-first.toml", "[[lane]]\nname = \"c\"\nenabled = false\nrunner = { model = \"m\" }\n");
    write(dir.path(), "lanes.d/notes.txt", "not a lane file");
    assert_eq!(lane_includes(dir.path()), vec!["lanes.d/a-first.toml", "lanes.d/disabled.toml"]);
    let set = ConfigSet::load(dir.path()).unwrap_or_else(|e| panic!("{e:#?}"));
    let names: Vec<&str> = set.lanes.lane.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["a", "c", "b"]);
    // Each file keeps its own source text, so a change to one shows as that file's diff.
    assert_eq!(set.sources.get("lanes.toml").map(String::as_str), Some(LANES));
    assert_eq!(set.sources.get("lanes.d/disabled.toml").map(String::as_str), Some(DISABLED));
}

#[test]
fn a_parse_error_names_the_include_file_and_line() {
    let dir = home();
    write(dir.path(), "lanes.d/disabled.toml", "[[lane]]\nname = \"b\"\nbogus = 1\n");
    let errs = ConfigSet::load(dir.path()).unwrap_err();
    assert_eq!(errs.len(), 1, "{errs:#?}");
    assert_eq!(errs[0].file, "lanes.d/disabled.toml");
    assert_eq!(errs[0].line, 3);
}

#[test]
fn a_check_error_in_an_include_is_mapped_back_to_it() {
    let dir = home();
    // A duplicate of lanes.toml's lane, and an unknown model: both reported in the include.
    write(
        dir.path(),
        "lanes.d/disabled.toml",
        "# x\n[[lane]]\nname = \"a\"\nrunner = { model = \"m\" }\n\n[[lane]]\nname = \"c\"\nrunner = { model = \"nope\" }\n",
    );
    let errs = ConfigSet::load(dir.path()).unwrap_err();
    let dup = errs.iter().find(|e| e.message.contains("duplicate lane name 'a'")).unwrap_or_else(|| panic!("{errs:#?}"));
    assert_eq!((dup.file.as_str(), dup.line), ("lanes.d/disabled.toml", 3), "{errs:#?}");
    let model = errs.iter().find(|e| e.message.contains("'nope'")).unwrap_or_else(|| panic!("{errs:#?}"));
    assert_eq!((model.file.as_str(), model.line), ("lanes.d/disabled.toml", 7), "{errs:#?}");
}

#[test]
fn apply_edit_writes_an_include_and_the_watcher_sees_it() {
    let dir = home();
    let mut watcher = ConfigWatcher::new(dir.path()).unwrap_or_else(|e| panic!("{e:#?}"));
    let text = fs::read_to_string(dir.path().join("lanes.d/disabled.toml")).unwrap();
    let new = set_lane_field(&text, "b", "enabled", "true").unwrap();
    let set = apply_edit(dir.path(), "lanes.d/disabled.toml", &new).unwrap_or_else(|e| panic!("{e:#?}"));
    assert!(set.lane("b").unwrap().enabled);
    assert!(fs::read_to_string(dir.path().join("lanes.d/disabled.toml")).unwrap().contains("# kept for later"));
    match watcher.poll() {
        WatchOutcome::Applied { diff, .. } => assert!(diff.contains("lanes.d/disabled.toml"), "{diff}"),
        other => panic!("{other:?}"),
    }
    // A new include file is a change too.
    write(dir.path(), "lanes.d/more.toml", "[[lane]]\nname = \"z\"\nenabled = false\nrunner = { model = \"m\" }\n");
    assert!(matches!(watcher.poll(), WatchOutcome::Applied { .. }));
    assert!(watcher.current().lane("z").is_some());
}

#[test]
fn an_include_cannot_be_edited_outside_lanes_d() {
    let dir = home();
    assert!(apply_edit(dir.path(), "lanes.d/../repo.toml", REPO).is_err());
}
