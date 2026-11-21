//! Comment-preserving edits to the config files, and a validated, atomic write.
//!
//! The `set_*`, `add_*`, `clone_*` and `remove_*` functions take the text of one file and return
//! the edited text. They go through `toml_edit::DocumentMut`, so comments, key order and
//! formatting outside the touched values survive. None of them touch disk; [`apply_edit`] is the
//! only function here that writes, and it writes only when the whole config set validates.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use toml_edit::{Array, ArrayOfTables, Decor, DocumentMut, InlineTable, Item, Table, TableLike, Value};

use super::pipeline::PipelineFile;
use super::{from_sources, is_lane_include, parse_file, read_sources, ConfigError, ConfigSet, CLASSIC, FILES, ROLE_FILES};

fn parse_doc(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>().map_err(|e| format!("cannot parse TOML: {e}"))
}

/// Parse `src` as one TOML value, the kind that follows `=` in a key/value line.
fn parse_value(src: &str) -> Result<Value, String> {
    let not_a_value = || format!("not a single TOML value: {src}");
    let doc = parse_doc(&format!("v = {src}")).map_err(|_| not_a_value())?;
    let root = doc.as_table();
    if root.len() != 1 {
        return Err(not_a_value());
    }
    root.get("v").and_then(Item::as_value).cloned().ok_or_else(not_a_value)
}

fn no_such(array: &str, name: &str) -> String {
    format!("no {array} named {name}")
}

/// Index of the `[[array]]` entry whose `name` equals `name`.
fn position_named(aot: &ArrayOfTables, name: &str) -> Option<usize> {
    aot.iter().position(|t| t.get("name").and_then(Item::as_str) == Some(name))
}

/// The `[[array]]` list, if the document has one.
fn array_mut<'a>(doc: &'a mut DocumentMut, array: &str) -> Option<&'a mut ArrayOfTables> {
    doc.as_table_mut().get_mut(array).and_then(Item::as_array_of_tables_mut)
}

/// The `[[array]]` list, created empty if the document has none.
fn array_or_new<'a>(doc: &'a mut DocumentMut, array: &str) -> Result<&'a mut ArrayOfTables, String> {
    let root = doc.as_table_mut();
    if root.get(array).is_none() {
        root.insert(array, Item::ArrayOfTables(ArrayOfTables::new()));
    }
    root.get_mut(array)
        .and_then(Item::as_array_of_tables_mut)
        .ok_or_else(|| format!("'{array}' is not an array of tables"))
}

/// The `[[array]]` entry named `name`.
fn named_table_mut<'a>(doc: &'a mut DocumentMut, array: &str, name: &str) -> Result<&'a mut Table, String> {
    let aot = array_mut(doc, array).ok_or_else(|| no_such(array, name))?;
    let idx = position_named(aot, name).ok_or_else(|| no_such(array, name))?;
    aot.get_mut(idx).ok_or_else(|| no_such(array, name))
}

/// A new table with a blank line before its header, so appended entries do not run together.
fn new_table() -> Table {
    let mut t = Table::new();
    *t.decor_mut() = Decor::new("\n", "");
    t
}

/// A fresh copy of `src`: same keys, values and key decor, no position. Its leading comment
/// block belongs to `src` and is not copied.
fn copy_table(src: &Table) -> Table {
    let mut t = new_table();
    for (key, _) in src.iter() {
        if let Some((k, item)) = src.get_key_value(key) {
            t.insert_formatted(k, item.clone());
        }
    }
    t
}

/// Insert or replace `key` in `tl`. A replaced value keeps the old value's decor (spacing and
/// trailing comment), and the key keeps its own decor.
fn put(tl: &mut dyn TableLike, key: &str, mut value: Value) {
    match tl.get_mut(key) {
        Some(item) => {
            if let Some(old) = item.as_value() {
                *value.decor_mut() = old.decor().clone();
            }
            *item = Item::Value(value);
        }
        None => {
            value.decor_mut().clear();
            tl.insert(key, Item::Value(value));
        }
    }
}

/// Set a possibly dotted key (`runner.pairing`) under `table`. Missing intermediate tables are
/// created as inline tables.
fn set_path(table: &mut Table, path: &[&str], value: Value) -> Result<(), String> {
    let Some((last, parents)) = path.split_last() else {
        return Err("empty key".to_string());
    };
    let mut cur: &mut dyn TableLike = table;
    let mut inline = false;
    for &seg in parents {
        if cur.get(seg).is_none() {
            cur.insert(seg, Item::Value(Value::InlineTable(InlineTable::new())));
        }
        let item = cur.get_mut(seg).ok_or_else(|| format!("'{seg}' is not a table"))?;
        inline = matches!(item, Item::Value(Value::InlineTable(_)));
        cur = item.as_table_like_mut().ok_or_else(|| format!("'{seg}' is not a table"))?;
    }
    put(cur, last, value);
    if inline {
        // A key added to an inline table needs its separators re-spaced; the other values'
        // decor is reset to the same spacing. Standard tables are left alone so their
        // trailing comments survive.
        cur.fmt();
    }
    Ok(())
}

/// Set `key` (dotted for inline tables, e.g. `runner.pairing`) on the lane `lane`. `value` is a
/// TOML value literal, e.g. `3`, `"p"` or `true`. Other lanes and all comments are untouched.
pub fn set_lane_field(text: &str, lane: &str, key: &str, value: &str) -> Result<String, String> {
    let path: Vec<&str> = key.split('.').collect();
    if path.iter().any(|s| s.is_empty()) {
        return Err(format!("bad key: {key:?}"));
    }
    let mut doc = parse_doc(text)?;
    let table = named_table_mut(&mut doc, "lane", lane)?;
    set_path(table, &path, parse_value(value)?)?;
    Ok(doc.to_string())
}

/// Remove the lane `lane` (its own comment block goes with it).
pub fn remove_lane(text: &str, lane: &str) -> Result<String, String> {
    let mut doc = parse_doc(text)?;
    let aot = array_mut(&mut doc, "lane").ok_or_else(|| no_such("lane", lane))?;
    let idx = position_named(aot, lane).ok_or_else(|| no_such("lane", lane))?;
    aot.remove(idx);
    Ok(doc.to_string())
}

/// Append a new disabled lane `name` with `runner = runner_value`. Fails if `name` exists.
pub fn add_lane(text: &str, name: &str, runner_value: &str) -> Result<String, String> {
    if name.is_empty() {
        return Err("lane name is empty".to_string());
    }
    let mut doc = parse_doc(text)?;
    let runner = parse_value(runner_value)?;
    let aot = array_or_new(&mut doc, "lane")?;
    if position_named(aot, name).is_some() {
        return Err(format!("lane {name} already exists"));
    }
    let mut t = new_table();
    put(&mut t, "name", Value::from(name));
    put(&mut t, "enabled", Value::from(false));
    put(&mut t, "runner", runner);
    aot.push(t);
    Ok(doc.to_string())
}

/// Append a copy of lane `src` named `new_name`, disabled. Every other key (slot_group,
/// needs, runner, ...) is copied. Fails if `src` is missing or `new_name` exists.
pub fn clone_lane(text: &str, src: &str, new_name: &str) -> Result<String, String> {
    if new_name.is_empty() {
        return Err("lane name is empty".to_string());
    }
    let mut doc = parse_doc(text)?;
    let aot = array_mut(&mut doc, "lane").ok_or_else(|| no_such("lane", src))?;
    let idx = position_named(aot, src).ok_or_else(|| no_such("lane", src))?;
    if position_named(aot, new_name).is_some() {
        return Err(format!("lane {new_name} already exists"));
    }
    let original = aot.get(idx).ok_or_else(|| no_such("lane", src))?;
    let mut t = copy_table(original);
    put(&mut t, "name", Value::from(new_name));
    put(&mut t, "enabled", Value::from(false));
    aot.push(t);
    Ok(doc.to_string())
}

/// Set the `enabled` flag of the policy `policy`.
pub fn set_policy_enabled(text: &str, policy: &str, enabled: bool) -> Result<String, String> {
    let mut doc = parse_doc(text)?;
    let table = named_table_mut(&mut doc, "policy", policy)?;
    put(table, "enabled", Value::from(enabled));
    Ok(doc.to_string())
}

/// The role kinds `roles.toml` accepts (`RoleKind`), checked here so a bad `--kind` is refused
/// before anything is written.
const ROLE_KINDS: [&str; 8] = ["scan", "decide", "work", "review", "check", "integrate", "supervise", "human"];

fn name_of(t: &Table) -> Option<&str> {
    t.get("name").and_then(Item::as_str)
}

/// Replace the entries of `aot` with `tables`, in that order. Each table keeps its own decor, so
/// the comments above an entry travel with it. The encoder writes tables in position order, so
/// the new order takes the positions the old entries held, in sequence.
fn rebuild(aot: &mut ArrayOfTables, tables: Vec<Table>) {
    let mut slots: Vec<usize> = aot.iter().filter_map(Table::position).collect();
    slots.sort_unstable();
    aot.clear();
    for (i, mut t) in tables.into_iter().enumerate() {
        if let Some(&p) = slots.get(i) {
            t.set_position(p);
        }
        aot.push(t);
    }
}

/// Append `[[array]] name = ...` with `fields`. Fails if `name` is empty or already used.
fn add_named(text: &str, array: &str, name: &str, fields: Vec<(&str, Value)>) -> Result<String, String> {
    if name.trim().is_empty() {
        return Err(format!("{array} name is empty"));
    }
    let mut doc = parse_doc(text)?;
    let aot = array_or_new(&mut doc, array)?;
    if position_named(aot, name).is_some() {
        return Err(format!("{array} {name} already exists"));
    }
    let mut t = new_table();
    put(&mut t, "name", Value::from(name));
    for (key, value) in fields {
        put(&mut t, key, value);
    }
    aot.push(t);
    Ok(doc.to_string())
}

/// Append a copy of `src` named `new`. Every key is copied; the leading comment is not.
fn clone_named(text: &str, array: &str, src: &str, new: &str) -> Result<String, String> {
    if new.trim().is_empty() {
        return Err(format!("{array} name is empty"));
    }
    let mut doc = parse_doc(text)?;
    let aot = array_mut(&mut doc, array).ok_or_else(|| no_such(array, src))?;
    let idx = position_named(aot, src).ok_or_else(|| no_such(array, src))?;
    if position_named(aot, new).is_some() {
        return Err(format!("{array} {new} already exists"));
    }
    let original = aot.get(idx).ok_or_else(|| no_such(array, src))?;
    let mut t = copy_table(original);
    put(&mut t, "name", Value::from(new));
    aot.push(t);
    Ok(doc.to_string())
}

fn remove_named(text: &str, array: &str, name: &str) -> Result<String, String> {
    let mut doc = parse_doc(text)?;
    let aot = array_mut(&mut doc, array).ok_or_else(|| no_such(array, name))?;
    let idx = position_named(aot, name).ok_or_else(|| no_such(array, name))?;
    aot.remove(idx);
    Ok(doc.to_string())
}

/// Set a possibly dotted `key` of the `[[array]]` entry `name`. `name` itself cannot be set: a
/// rename would leave every reference to the old name dangling.
fn set_named_field(text: &str, array: &str, name: &str, key: &str, value: &str) -> Result<String, String> {
    let path: Vec<&str> = key.split('.').collect();
    if path.iter().any(|s| s.is_empty()) {
        return Err(format!("bad key: {key:?}"));
    }
    if key == "name" {
        return Err("name cannot be changed; clone the entry and remove the old one".to_string());
    }
    let mut doc = parse_doc(text)?;
    let table = named_table_mut(&mut doc, array, name)?;
    set_path(table, &path, parse_value(value)?)?;
    Ok(doc.to_string())
}

/// Move the `[[array]]` entry `name` to sit right after `after`, or first when `after` is None.
fn move_named(text: &str, array: &str, name: &str, after: Option<&str>) -> Result<String, String> {
    if after == Some(name) {
        return Err(format!("{array} {name} cannot be placed after itself"));
    }
    let mut doc = parse_doc(text)?;
    let aot = array_mut(&mut doc, array).ok_or_else(|| no_such(array, name))?;
    let from = position_named(aot, name).ok_or_else(|| no_such(array, name))?;
    let mut tables: Vec<Table> = aot.iter().cloned().collect();
    let moving = tables.remove(from);
    let to = match after {
        None => 0,
        Some(a) => {
            tables
                .iter()
                .position(|t| name_of(t) == Some(a))
                .ok_or_else(|| no_such(array, a))?
                + 1
        }
    };
    tables.insert(to, moving);
    rebuild(aot, tables);
    Ok(doc.to_string())
}

/// Append role `name` of kind `kind`. With `agent`, the role's `agents` lists that one agent;
/// the agent must exist in agents.toml, which validation checks at apply time.
pub fn add_role(text: &str, name: &str, kind: &str, agent: Option<&str>) -> Result<String, String> {
    if !ROLE_KINDS.contains(&kind) {
        return Err(format!("kind '{kind}' is not one of {}", ROLE_KINDS.join(", ")));
    }
    let mut fields = vec![("kind", Value::from(kind))];
    if let Some(agent) = agent {
        let mut agents = Array::new();
        agents.push(agent);
        fields.push(("agents", Value::Array(agents)));
    }
    add_named(text, "role", name, fields)
}

/// Copy role `src` as `new`. Every key (prompt, outcomes, needs, ...) is copied.
pub fn clone_role(text: &str, src: &str, new: &str) -> Result<String, String> {
    clone_named(text, "role", src, new)
}

/// Remove role `name`. Steps and lanes that name it are reported by validation, so the removal
/// is refused while anything still uses it.
pub fn remove_role(text: &str, name: &str) -> Result<String, String> {
    remove_named(text, "role", name)
}

/// Set `key` (dotted for inline tables, e.g. `needs.ram_gb`) on role `role`. `value` is a TOML
/// value literal.
pub fn set_role_field(text: &str, role: &str, key: &str, value: &str) -> Result<String, String> {
    set_named_field(text, "role", role, key, value)
}

/// Append agent `name` with `runner_value`, a TOML inline table such as `{ model = "m" }` or
/// `{ pairing = "p" }`.
pub fn add_agent(text: &str, name: &str, runner_value: &str) -> Result<String, String> {
    add_named(text, "agent", name, vec![("runner", parse_value(runner_value)?)])
}

/// Copy agent `src` as `new`, subagents included.
pub fn clone_agent(text: &str, src: &str, new: &str) -> Result<String, String> {
    clone_named(text, "agent", src, new)
}

/// Remove agent `name`. Roles that list it are reported by validation.
pub fn remove_agent(text: &str, name: &str) -> Result<String, String> {
    remove_named(text, "agent", name)
}

/// Set `key` (dotted, e.g. `runner.effort`) on agent `agent`. `value` is a TOML value literal.
pub fn set_agent_field(text: &str, agent: &str, key: &str, value: &str) -> Result<String, String> {
    set_named_field(text, "agent", agent, key, value)
}

/// Append step `name` running role `role`, placed right after step `after` (or last when None).
/// Routes are added with [`set_step_field`] (`next.<outcome>`).
pub fn add_step(text: &str, name: &str, role: &str, after: Option<&str>) -> Result<String, String> {
    if name.trim().is_empty() {
        return Err("step name is empty".to_string());
    }
    let mut doc = parse_doc(text)?;
    let aot = array_or_new(&mut doc, "step")?;
    if position_named(aot, name).is_some() {
        return Err(format!("step {name} already exists"));
    }
    let mut t = new_table();
    put(&mut t, "name", Value::from(name));
    put(&mut t, "role", Value::from(role));
    match after {
        None => aot.push(t),
        Some(a) => {
            let idx = position_named(aot, a).ok_or_else(|| no_such("step", a))?;
            let mut tables: Vec<Table> = aot.iter().cloned().collect();
            tables.insert(idx + 1, t);
            rebuild(aot, tables);
        }
    }
    Ok(doc.to_string())
}

/// Remove step `name`. Refused while the pipeline entry, another step's `next` or `else`, or a
/// status_map value still names it, so no route is left dangling.
pub fn remove_step(text: &str, name: &str) -> Result<String, String> {
    let file = parse_file::<PipelineFile>("pipeline.toml", text).map_err(|e| e.to_string())?;
    let mut uses = Vec::new();
    if file.pipeline.as_ref().is_some_and(|h| h.entry.iter().any(|e| e == name)) {
        uses.push("the pipeline entry".to_string());
    }
    for s in file.step.iter().filter(|s| s.name != name) {
        if s.next.values().any(|t| t == name) {
            uses.push(format!("the next routes of step '{}'", s.name));
        }
        if s.r#else == name {
            uses.push(format!("the else of step '{}'", s.name));
        }
    }
    for (status, value) in &file.status_map {
        if value.split_once(':').map(|(step, _)| step.trim()) == Some(name) {
            uses.push(format!("status_map {status}"));
        }
    }
    if !uses.is_empty() {
        return Err(format!("step {name} is still used by {}", uses.join(", ")));
    }
    remove_named(text, "step", name)
}

/// Move step `name` to sit right after step `after`, or first when `after` is None.
pub fn move_step(text: &str, name: &str, after: Option<&str>) -> Result<String, String> {
    move_named(text, "step", name, after)
}

/// Set `key` on step `step`. Dotted keys address routes: `next.pass = "review"`. `value` is a
/// TOML value literal.
pub fn set_step_field(text: &str, step: &str, key: &str, value: &str) -> Result<String, String> {
    set_named_field(text, "step", step, key, value)
}

/// Set `key` on the `[pipeline]` head (`name`, `version`, `entry`), creating the table if needed.
pub fn set_pipeline_field(text: &str, key: &str, value: &str) -> Result<String, String> {
    let path: Vec<&str> = key.split('.').collect();
    if path.iter().any(|s| s.is_empty()) {
        return Err(format!("bad key: {key:?}"));
    }
    let mut doc = parse_doc(text)?;
    let root = doc.as_table_mut();
    if root.get("pipeline").is_none() {
        root.insert("pipeline", Item::Table(Table::new()));
    }
    let table = root
        .get_mut("pipeline")
        .and_then(Item::as_table_mut)
        .ok_or_else(|| "'pipeline' is not a table".to_string())?;
    set_path(table, &path, parse_value(value)?)?;
    Ok(doc.to_string())
}

/// The embedded classic roles and pipeline as the two files written on the first role, step or
/// pipeline edit of a home that has neither (D-37): `(roles.toml, pipeline.toml)`. Both are the
/// embedded classic.toml text, split at its `[pipeline]` table, under a header line that names
/// `date`. Parsed, the pair equals [`super::classic_roles_and_pipeline`].
pub fn classic_files(date: &str) -> (String, String) {
    let header = format!("# written by kads from the embedded classic pipeline on {date}; edit freely\n\n");
    let roles_at = CLASSIC.find("\n[[role]]\n").expect("embedded classic.toml has roles") + 1;
    let pipeline_at = CLASSIC.find("\n[pipeline]\n").expect("embedded classic.toml has a pipeline") + 1;
    (format!("{header}{}", &CLASSIC[roles_at..pipeline_at]), format!("{header}{}", &CLASSIC[pipeline_at..]))
}

/// Routing problems in a pipeline text that the config validator does not report: a `next` or
/// `else` target that is neither a declared step nor `complete`, `drop` or `hold:<reason>`.
/// Text that does not parse yields nothing here; [`from_sources`] reports the parse error.
pub fn route_errors(text: &str) -> Vec<String> {
    let Ok(file) = parse_file::<PipelineFile>("pipeline.toml", text) else {
        return Vec::new();
    };
    let steps: Vec<&str> = file.step.iter().map(|s| s.name.as_str()).collect();
    let known = |t: &str| steps.contains(&t) || t == "complete" || t == "drop" || t.starts_with("hold:");
    let mut out = Vec::new();
    for s in &file.step {
        for (outcome, target) in &s.next {
            if !known(target) {
                out.push(format!(
                    "step '{}': {outcome} -> '{target}' is not a step, complete, drop or hold:<reason>",
                    s.name
                ));
            }
        }
        if !s.r#else.is_empty() && !known(&s.r#else) {
            out.push(format!("step '{}': else -> '{}' is not a step, complete, drop or hold:<reason>", s.name, s.r#else));
        }
    }
    out
}

/// Several files written as one edit (a role or step edit that creates `pipeline.toml` next to a
/// new `roles.toml`, for example). The whole set is validated first, including [`route_errors`]
/// for `pipeline.toml`; on any error nothing is written. Each file is then written atomically.
pub fn apply_edits(dir: &Path, edits: &[(String, String)]) -> Result<ConfigSet, Vec<ConfigError>> {
    for (file, _) in edits {
        if !editable(file) {
            return Err(vec![ConfigError {
                file: file.clone(),
                line: 0,
                col: 0,
                message: "not a config file".to_string(),
            }]);
        }
    }
    let mut sources: BTreeMap<String, String> = read_sources(dir)?;
    for (file, text) in edits {
        sources.insert(file.clone(), text.clone());
    }
    let mut errs: Vec<ConfigError> = edits
        .iter()
        .filter(|(file, _)| file == "pipeline.toml")
        .flat_map(|(_, text)| route_errors(text))
        .map(|message| ConfigError { file: "pipeline.toml".to_string(), line: 0, col: 0, message })
        .collect();
    match from_sources(dir, &sources) {
        Ok(set) if errs.is_empty() => {
            for (file, text) in edits {
                write_config(dir, file, text).map_err(|e| {
                    vec![ConfigError { file: file.clone(), line: 0, col: 0, message: format!("cannot write: {e}") }]
                })?;
            }
            Ok(set)
        }
        Ok(_) => Err(errs),
        Err(more) => {
            errs.extend(more);
            Err(errs)
        }
    }
}

/// A file the edit commands may write: a fixed config file or a lane include (D-120).
fn editable(file: &str) -> bool {
    FILES.contains(&file) || ROLE_FILES.contains(&file) || is_lane_include(file)
}

/// [`write_atomic`] for a config source name; a lane include's directory is created first.
fn write_config(dir: &Path, file: &str, text: &str) -> std::io::Result<()> {
    let path = dir.join(file);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_atomic(&path, text)
}

/// Write `text` to `path` through a temporary sibling file, fsynced, then renamed over `path`.
/// A reader sees either the old file or the new one.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Replace `file` in the directory `dir` with `new_text`, but only if the whole config set still
/// validates. On success the file is written atomically and the new set is returned. On failure
/// nothing is written.
pub fn apply_edit(dir: &Path, file: &str, new_text: &str) -> Result<ConfigSet, Vec<ConfigError>> {
    let error = |message: String| vec![ConfigError { file: file.to_string(), line: 0, col: 0, message }];
    if !editable(file) {
        return Err(error("not a config file".to_string()));
    }
    let mut sources: BTreeMap<String, String> = read_sources(dir)?;
    sources.insert(file.to_string(), new_text.to_string());
    let set = from_sources(dir, &sources)?;
    write_config(dir, file, new_text).map_err(|e| error(format!("cannot write: {e}")))?;
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::lanes::LanesFile;
    use crate::config::policy::PolicyFile;
    use crate::config::{parse_file, Lane};

    const REPO: &str = "[repo]\nname = \"x\"\npath = \"/tmp/x\"\n";
    const PROVIDERS: &str = "\
[[provider]]
name = \"fake\"
adapter = \"fake\"

[[model]]
id = \"m\"
provider = \"fake\"
";

    fn lanes_of(text: &str) -> LanesFile {
        parse_file::<LanesFile>("lanes.toml", text).unwrap()
    }

    fn lane_of<'a>(file: &'a LanesFile, name: &str) -> &'a Lane {
        file.lane.iter().find(|l| l.name == name).unwrap()
    }

    const COMMENTED: &str = "\
# lanes header
[[lane]]
# the first lane
name = \"a\"
max_open = 1 # keep this comment
runner = { model = \"m\" }

# the second lane
[[lane]]
name = \"b\"
max_open = 1
runner = { model = \"m\" }
";

    #[test]
    fn set_field_keeps_every_comment_and_touches_only_the_named_lane() {
        let out = set_lane_field(COMMENTED, "a", "max_open", "3").unwrap();
        assert_eq!(
            out,
            "\
# lanes header
[[lane]]
# the first lane
name = \"a\"
max_open = 3 # keep this comment
runner = { model = \"m\" }

# the second lane
[[lane]]
name = \"b\"
max_open = 1
runner = { model = \"m\" }
"
        );
        for line in COMMENTED.lines().filter(|l| l.starts_with('#')) {
            assert!(out.contains(line), "lost comment {line:?}");
        }
    }

    #[test]
    fn dotted_key_goes_into_an_inline_runner_table() {
        let out = set_lane_field(COMMENTED, "a", "runner.pairing", "\"p\"").unwrap();
        assert!(out.contains("runner = { model = \"m\", pairing = \"p\" }"), "{out}");
        // The other lane's runner is unchanged.
        assert!(out.contains("runner = { model = \"m\" }\n"), "{out}");
        assert_eq!(out.matches("pairing").count(), 1, "{out}");
    }

    #[test]
    fn dotted_key_creates_a_missing_inline_table() {
        let out = set_lane_field(COMMENTED, "b", "needs.ram_gb", "3.5").unwrap();
        let file = lanes_of(&out);
        assert_eq!(lane_of(&file, "b").needs.ram_gb, 3.5);
        assert_eq!(lane_of(&file, "a").needs.ram_gb, 3.0, "a untouched");
        assert!(out.contains("# the first lane"), "{out}");
    }

    #[test]
    fn set_field_errors() {
        assert_eq!(set_lane_field(COMMENTED, "zz", "max_open", "3").unwrap_err(), "no lane named zz");
        assert!(set_lane_field(COMMENTED, "a", "max_open", "3 4").is_err());
        assert!(set_lane_field(COMMENTED, "a", "max_open", "3\n[x]").is_err());
        assert!(set_lane_field(COMMENTED, "a", "a..b", "3").is_err());
    }

    const BASE: &str = "\
[[lane]]
name = \"a\"
enabled = true
slot_group = \"medium\"
priority = 7
runner = { model = \"m\" }
";

    #[test]
    fn add_lane_appends_a_disabled_lane() {
        let out = add_lane(BASE, "c", "{ model = \"m\" }").unwrap();
        let file = lanes_of(&out);
        let c = lane_of(&file, "c");
        assert!(!c.enabled);
        assert_eq!(c.runner.as_ref().and_then(|r| r.model.as_deref()), Some("m"));
        assert!(lane_of(&file, "a").enabled, "existing lane untouched");
        assert_eq!(add_lane(BASE, "a", "{ model = \"m\" }").unwrap_err(), "lane a already exists");
    }

    #[test]
    fn add_lane_creates_the_array_when_absent() {
        let out = add_lane("", "first", "{ model = \"m\" }").unwrap();
        assert_eq!(lanes_of(&out).lane.len(), 1);
    }

    #[test]
    fn clone_lane_copies_every_field_and_disables_the_copy() {
        // Regression: the Python `lanes.py add` dropped fields such as slot_group.
        let out = clone_lane(BASE, "a", "a2").unwrap();
        let file = lanes_of(&out);
        let copy = lane_of(&file, "a2");
        let orig = lane_of(&file, "a");
        assert!(!copy.enabled);
        assert!(orig.enabled, "source untouched");
        assert_eq!(copy.slot_group, "medium");
        assert_eq!(copy.priority, 7);
        assert_eq!(copy.runner.as_ref().and_then(|r| r.model.as_deref()), Some("m"));
        assert_eq!(copy.name, "a2");
        assert_eq!(out.matches("slot_group").count(), 2, "{out}");
    }

    #[test]
    fn clone_lane_errors() {
        assert_eq!(clone_lane(BASE, "nope", "x").unwrap_err(), "no lane named nope");
        assert_eq!(clone_lane(BASE, "a", "a").unwrap_err(), "lane a already exists");
    }

    #[test]
    fn remove_lane_drops_only_that_lane() {
        let two = format!("{BASE}\n[[lane]]\nname = \"b\"\nrunner = {{ model = \"m\" }}\n");
        let out = remove_lane(&two, "a").unwrap();
        let file = lanes_of(&out);
        assert_eq!(file.lane.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), vec!["b"]);
        assert_eq!(remove_lane(BASE, "nope").unwrap_err(), "no lane named nope");
    }

    const POLICIES: &str = "\
# policies
[[policy]]
name = \"p1\"
enabled = true # on

[[policy]]
name = \"p2\"
enabled = true
";

    #[test]
    fn set_policy_enabled_flips_one_policy() {
        let out = set_policy_enabled(POLICIES, "p1", false).unwrap();
        assert_eq!(
            out,
            POLICIES.replacen("enabled = true # on", "enabled = false # on", 1)
        );
        let file = parse_file::<PolicyFile>("policy.toml", &out).unwrap();
        assert!(!file.policy[0].enabled);
        assert!(file.policy[1].enabled);
        assert_eq!(set_policy_enabled(POLICIES, "nope", true).unwrap_err(), "no policy named nope");
    }

    fn tmp_config(lanes: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("repo.toml"), REPO).unwrap();
        std::fs::write(tmp.path().join("providers.toml"), PROVIDERS).unwrap();
        std::fs::write(tmp.path().join("lanes.toml"), lanes).unwrap();
        tmp
    }

    #[test]
    fn apply_edit_writes_a_valid_edit() {
        let lanes = "[[lane]]\nname = \"a\"\nmax_open = 1\nrunner = { model = \"m\" }\n";
        let tmp = tmp_config(lanes);
        let set = set_lane_field(lanes, "a", "max_open", "2").unwrap();
        let applied = apply_edit(tmp.path(), "lanes.toml", &set).unwrap();
        assert_eq!(applied.lane("a").unwrap().max_open, 2);
        assert_eq!(std::fs::read_to_string(tmp.path().join("lanes.toml")).unwrap(), set);
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn apply_edit_with_an_invalid_value_writes_nothing() {
        let lanes = "[[lane]]\nname = \"a\"\nmax_open = 1\nrunner = { model = \"m\" }\n";
        let tmp = tmp_config(lanes);
        let bad = set_lane_field(lanes, "a", "max_open", "\"x\"").unwrap();
        let errs = apply_edit(tmp.path(), "lanes.toml", &bad).unwrap_err();
        assert!(!errs.is_empty());
        assert_eq!(errs[0].file, "lanes.toml");
        assert_eq!(std::fs::read_to_string(tmp.path().join("lanes.toml")).unwrap(), lanes);
    }

    #[test]
    fn apply_edit_refuses_names_outside_the_config_set() {
        let tmp = tmp_config("");
        let errs = apply_edit(tmp.path(), "../escape.toml", "x = 1\n").unwrap_err();
        assert_eq!(errs[0].message, "not a config file");
        assert!(!tmp.path().join("../escape.toml").exists());
    }

    #[test]
    fn write_atomic_replaces_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("f.toml");
        std::fs::write(&path, "old\n").unwrap();
        write_atomic(&path, "new\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
    }
}

#[cfg(test)]
mod roles_tests {
    use super::*;
    use crate::config::agents::AgentsFile;
    use crate::config::pipeline::PipelineFile;
    use crate::config::roles::RolesFile;
    use crate::config::parse_file;

    const ROLES: &str = "\
# roles header
[[role]]
# the scanner
name = \"scan\"
kind = \"scan\" # scans
agents = [\"luna\"]
prompt = \"scan.md\"

# the fixer
[[role]]
name = \"fix\"
kind = \"work\"
needs = { ram_gb = 3.0 }
";

    fn roles_of(text: &str) -> RolesFile {
        parse_file::<RolesFile>("roles.toml", text).unwrap()
    }

    fn names(file: &RolesFile) -> Vec<&str> {
        file.role.iter().map(|r| r.name.as_str()).collect()
    }

    fn comments_kept(before: &str, after: &str) {
        for line in before.lines().filter(|l| l.starts_with('#')) {
            assert!(after.contains(line), "lost comment {line:?} in\n{after}");
        }
    }

    #[test]
    fn add_role_appends_with_kind_and_agent_and_keeps_comments() {
        let out = add_role(ROLES, "review", "review", Some("luna")).unwrap();
        let file = roles_of(&out);
        assert_eq!(names(&file), vec!["scan", "fix", "review"]);
        let review = &file.role[2];
        assert_eq!(review.agents, vec!["luna".to_string()]);
        comments_kept(ROLES, &out);
    }

    #[test]
    fn add_role_creates_the_file_from_nothing() {
        let out = add_role("", "scan", "scan", None).unwrap();
        let file = roles_of(&out);
        assert_eq!(names(&file), vec!["scan"]);
        assert!(file.role[0].agents.is_empty());
    }

    #[test]
    fn add_role_refuses_bad_kind_duplicate_and_empty_name() {
        assert!(add_role(ROLES, "x", "wizard", None).unwrap_err().contains("kind 'wizard' is not one of"));
        assert_eq!(add_role(ROLES, "fix", "work", None).unwrap_err(), "role fix already exists");
        assert_eq!(add_role(ROLES, " ", "work", None).unwrap_err(), "role name is empty");
    }

    #[test]
    fn clone_role_copies_every_key_and_the_original_is_untouched() {
        let out = clone_role(ROLES, "scan", "scan2").unwrap();
        let file = roles_of(&out);
        let copy = file.role.iter().find(|r| r.name == "scan2").unwrap();
        let orig = file.role.iter().find(|r| r.name == "scan").unwrap();
        assert_eq!(copy.kind, orig.kind);
        assert_eq!(copy.agents, orig.agents);
        assert_eq!(copy.prompt, orig.prompt);
        assert_eq!(out.matches("prompt = \"scan.md\"").count(), 2, "{out}");
        comments_kept(ROLES, &out);
        assert_eq!(clone_role(ROLES, "nope", "x").unwrap_err(), "no role named nope");
        assert_eq!(clone_role(ROLES, "scan", "fix").unwrap_err(), "role fix already exists");
    }

    #[test]
    fn remove_role_drops_one_entry_and_keeps_the_rest() {
        let out = remove_role(ROLES, "scan").unwrap();
        let file = roles_of(&out);
        assert_eq!(names(&file), vec!["fix"]);
        assert!(out.contains("# the fixer"), "{out}");
        assert_eq!(remove_role(ROLES, "nope").unwrap_err(), "no role named nope");
    }

    #[test]
    fn set_role_field_sets_top_and_dotted_keys_and_refuses_rename() {
        let out = set_role_field(ROLES, "fix", "needs.ram_gb", "4.5").unwrap();
        let file = roles_of(&out);
        assert_eq!(file.role[1].needs.ram_gb, Some(4.5));
        let out = set_role_field(ROLES, "scan", "output", "\"schemas/scan.json\"").unwrap();
        assert_eq!(roles_of(&out).role[0].output, "schemas/scan.json");
        comments_kept(ROLES, &out);
        assert!(set_role_field(ROLES, "scan", "name", "\"x\"").unwrap_err().contains("cannot be changed"));
        assert!(set_role_field(ROLES, "scan", "kind", "\"wizard\"").is_ok(), "kind is checked by apply, not here");
        assert!(set_role_field(ROLES, "scan", "a..b", "1").is_err());
    }

    const AGENTS: &str = "\
# agents header
[[agent]]
# the lead
name = \"luna\"
account = \"codex\" # codex login
runner = { model = \"gpt-6-luna\" }

[[agent]]
name = \"duo\"
runner = { pairing = \"opus-haiku\" }

[[agent.subagent]]
name = \"s\"
runner = { model = \"m\" }
";

    fn agents_of(text: &str) -> AgentsFile {
        parse_file::<AgentsFile>("agents.toml", text).unwrap()
    }

    #[test]
    fn add_agent_sets_runner_and_account_and_keeps_comments() {
        let out = add_agent(AGENTS, "opus", "{ model = \"claude-opus-5-5\", effort = \"high\" }").unwrap();
        let file = agents_of(&out);
        let opus = file.agent.iter().find(|a| a.name == "opus").unwrap();
        assert_eq!(opus.runner.model.as_deref(), Some("claude-opus-5-5"));
        comments_kept(AGENTS, &out);
        assert_eq!(add_agent(AGENTS, "luna", "{ model = \"m\" }").unwrap_err(), "agent luna already exists");
        assert!(add_agent(AGENTS, "x", "not a value {").is_err());
    }

    #[test]
    fn clone_agent_copies_subagents() {
        let out = clone_agent(AGENTS, "duo", "duo2").unwrap();
        let file = agents_of(&out);
        let copy = file.agent.iter().find(|a| a.name == "duo2").unwrap();
        assert_eq!(copy.runner.pairing.as_deref(), Some("opus-haiku"));
        let subs = file.agent.iter().find(|a| a.name == "luna").unwrap();
        assert!(subs.subagent.is_empty());
        assert_eq!(out.matches("[[agent.subagent]]").count(), 2, "{out}");
        comments_kept(AGENTS, &out);
    }

    #[test]
    fn remove_and_set_agent_field() {
        let out = set_agent_field(AGENTS, "luna", "runner.effort", "\"high\"").unwrap();
        let file = agents_of(&out);
        assert_eq!(file.agent[0].runner.effort.map(|e| e.as_str()), Some("high"));
        assert_eq!(file.agent[0].runner.model.as_deref(), Some("gpt-6-luna"));
        comments_kept(AGENTS, &out);
        let out = set_agent_field(AGENTS, "luna", "account", "\"work\"").unwrap();
        assert_eq!(agents_of(&out).agent[0].account.as_deref(), Some("work"));
        assert!(out.contains("# codex login") || out.contains("# the lead"), "{out}");
        let out = remove_agent(AGENTS, "duo").unwrap();
        assert_eq!(agents_of(&out).agent.len(), 1);
        assert!(remove_agent(AGENTS, "zz").is_err());
        assert!(set_agent_field(AGENTS, "luna", "name", "\"x\"").is_err());
    }

    const PIPELINE: &str = "\
# the flow
[pipeline]
name = \"p\"
entry = [\"fix\"]

# fix first
[[step]]
name = \"fix\"
role = \"fix\"
next = { pass = \"review\", fail = \"fix\" }

[[step]]
name = \"review\"
role = \"review\"
next = { accept = \"complete\" }

[status_map]
fixing = \"fix:running\"
";

    fn pipe(text: &str) -> PipelineFile {
        parse_file::<PipelineFile>("pipeline.toml", text).unwrap()
    }

    fn step_names(text: &str) -> Vec<String> {
        pipe(text).step.into_iter().map(|s| s.name).collect()
    }

    #[test]
    fn add_step_appends_or_inserts_after_a_named_step() {
        let out = add_step(PIPELINE, "triage", "fix", None).unwrap();
        assert_eq!(step_names(&out), vec!["fix", "review", "triage"]);
        let out = add_step(PIPELINE, "triage", "fix", Some("fix")).unwrap();
        assert_eq!(step_names(&out), vec!["fix", "triage", "review"]);
        comments_kept(PIPELINE, &out);
        assert_eq!(add_step(PIPELINE, "fix", "fix", None).unwrap_err(), "step fix already exists");
        assert_eq!(add_step(PIPELINE, "x", "fix", Some("nope")).unwrap_err(), "no step named nope");
    }

    #[test]
    fn set_step_field_sets_dotted_routes() {
        let out = set_step_field(PIPELINE, "review", "next.reject", "\"fix\"").unwrap();
        let p = pipe(&out);
        let review = p.step.iter().find(|s| s.name == "review").unwrap();
        assert_eq!(review.next.get("reject").map(String::as_str), Some("fix"));
        assert_eq!(review.next.get("accept").map(String::as_str), Some("complete"));
        comments_kept(PIPELINE, &out);
        let out = set_step_field(PIPELINE, "review", "max_rounds", "3").unwrap();
        assert_eq!(pipe(&out).step[1].max_rounds, Some(3));
    }

    #[test]
    fn move_step_reorders_and_moves_its_comment_with_it() {
        let out = move_step(PIPELINE, "review", None).unwrap();
        assert_eq!(step_names(&out), vec!["review", "fix"]);
        let out2 = move_step(PIPELINE, "fix", Some("review")).unwrap();
        assert_eq!(step_names(&out2), vec!["review", "fix"]);
        let out3 = move_step(PIPELINE, "fix", Some("review")).unwrap();
        assert_eq!(out2, out3);
        assert!(out.contains("# fix first"), "{out}");
        assert_eq!(move_step(PIPELINE, "fix", Some("fix")).unwrap_err(), "step fix cannot be placed after itself");
        assert_eq!(move_step(PIPELINE, "zz", None).unwrap_err(), "no step named zz");
    }

    #[test]
    fn remove_step_refuses_while_routes_still_name_it() {
        let err = remove_step(PIPELINE, "fix").unwrap_err();
        assert!(err.contains("the pipeline entry"), "{err}");
        assert!(err.contains("next routes of step 'fix'") || err.contains("status_map fixing"), "{err}");
        let lone = "[pipeline]\nname = \"p\"\n\n[[step]]\nname = \"a\"\nrole = \"r\"\n\n[[step]]\nname = \"b\"\nrole = \"r\"\nnext = { pass = \"a\" }\n";
        let err = remove_step(lone, "a").unwrap_err();
        assert!(err.contains("next routes of step 'b'"), "{err}");
        let out = remove_step(lone, "b").unwrap();
        assert_eq!(step_names(&out), vec!["a"]);
    }

    #[test]
    fn set_pipeline_field_creates_the_head_table() {
        let out = set_pipeline_field("", "name", "\"fresh\"").unwrap();
        let out = set_pipeline_field(&out, "entry", "[\"scan\"]").unwrap();
        let head = pipe(&out).pipeline.unwrap();
        assert_eq!(head.name, "fresh");
        assert_eq!(head.entry, vec!["scan".to_string()]);
        let out = set_pipeline_field(PIPELINE, "name", "\"renamed\"").unwrap();
        assert!(out.starts_with("# the flow\n"), "{out}");
        assert_eq!(pipe(&out).pipeline.unwrap().name, "renamed");
    }

    #[test]
    fn route_errors_name_a_missing_target() {
        assert!(route_errors(PIPELINE).is_empty());
        let bad = PIPELINE.replace("pass = \"review\"", "pass = \"reveiw\"");
        let errs = route_errors(&bad);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("reveiw"), "{errs:?}");
        let ok = PIPELINE.replace("accept = \"complete\"", "accept = \"hold:escalated\"");
        assert!(route_errors(&ok).is_empty());
        assert!(route_errors("not toml [").is_empty(), "parse errors are reported by from_sources");
    }

    #[test]
    fn apply_edits_writes_the_pair_or_nothing() {
        // Scratch files stay under the build tree, not the system temp directory.
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/kads-core-unit/apply-edits");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let repo = "[repo]\nname = \"x\"\npath = \"/tmp/x\"\n";
        std::fs::write(dir.join("repo.toml"), repo).unwrap();
        std::fs::write(dir.join("providers.toml"), "[[provider]]\nname = \"fake\"\nadapter = \"fake\"\n\n[[model]]\nid = \"m\"\nprovider = \"fake\"\n").unwrap();
        std::fs::write(dir.join("agents.toml"), "[[agent]]\nname = \"a\"\nrunner = { model = \"m\" }\n").unwrap();
        let roles = "[[role]]\nname = \"scan\"\nkind = \"scan\"\nagents = [\"a\"]\n";
        let pipe_ok = "[pipeline]\nname = \"p\"\nentry = [\"scan\"]\n\n[[step]]\nname = \"scan\"\nrole = \"scan\"\nnext = { done = \"complete\", empty = \"complete\" }\n";
        let set = apply_edits(
            &dir,
            &[("roles.toml".to_string(), roles.to_string()), ("pipeline.toml".to_string(), pipe_ok.to_string())],
        )
        .unwrap();
        assert_eq!(set.roles.role.len(), 1);
        assert_eq!(std::fs::read_to_string(dir.join("pipeline.toml")).unwrap(), pipe_ok);

        // A dangling route: nothing is written, and the files keep their earlier text.
        let dangling = pipe_ok.replace("\"complete\"", "\"nowhere\"");
        let errs = apply_edits(&dir, &[("pipeline.toml".to_string(), dangling)]).unwrap_err();
        assert!(errs[0].message.contains("nowhere"), "{errs:?}");
        assert_eq!(std::fs::read_to_string(dir.join("pipeline.toml")).unwrap(), pipe_ok);

        // A file that is not a config file is refused.
        let errs = apply_edits(&dir, &[("../x.toml".to_string(), "x=1\n".to_string())]).unwrap_err();
        assert_eq!(errs[0].message, "not a config file");
    }

    #[test]
    fn classic_files_parse_back_to_the_embedded_classic() {
        let (roles_text, pipeline_text) = classic_files("2026-11-16");
        assert!(
            roles_text.starts_with("# written by kads from the embedded classic pipeline on 2026-11-16; edit freely\n"),
            "{roles_text}"
        );
        assert!(pipeline_text.starts_with("# written by kads from the embedded classic pipeline on 2026-11-16;"));
        let roles = parse_file::<RolesFile>("roles.toml", &roles_text).unwrap();
        let pipeline = parse_file::<PipelineFile>("pipeline.toml", &pipeline_text).unwrap();
        let (classic_roles, classic_pipeline) = crate::config::classic_roles_and_pipeline();
        assert_eq!(roles, classic_roles);
        assert_eq!(pipeline, classic_pipeline);
        assert!(!roles_text.contains("[pipeline]") && !roles_text.contains("[[step]]"), "{roles_text}");
        assert!(pipeline_text.contains("[[step]]") && !pipeline_text.contains("[[role]]"), "{pipeline_text}");
    }
}
