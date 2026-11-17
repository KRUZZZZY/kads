//! In-house validator for the JSON Schema subset that KADS config and role files use (D-32).
//!
//! No schema crate is involved: values are `serde_json::Value`, patterns use the `regex` crate
//! that kads-core already depends on. [`check_schema`] rejects every keyword outside the
//! supported set and every `$ref` that does not resolve locally. [`validate`] runs that check
//! first, so an unsupported keyword is an error and is never silently ignored.
//!
//! Error strings are `"<json-pointer>: <message>"`. The root pointer is the empty string.
//! Schema errors from [`check_schema`] carry the pointer of the offending keyword, for example
//! `unsupported keyword `format` at /properties/email/format`.

use regex::Regex;
use serde_json::{Map, Number, Value};

/// Maximum number of errors returned by [`check_schema`] or [`validate`].
pub const MAX_ERRORS: usize = 50;

/// Nesting limit for instance descent and `$ref` hops. Stops a `$ref` cycle from recursing forever.
const MAX_DEPTH: usize = 256;

const TYPE_NAMES: [&str; 7] = ["object", "array", "string", "number", "integer", "boolean", "null"];

/// Checks that `schema` uses only supported keywords with well-formed values, that every `$ref`
/// is `#/$defs/<name>` or `#/definitions/<name>` and resolves inside `schema`, and that every
/// `pattern` compiles. Boolean schemas (`true` / `false`) are accepted wherever a schema is.
pub fn check_schema(schema: &Value) -> Result<(), Vec<String>> {
    let mut errs = Vec::new();
    check_node(schema, "", schema, &mut errs);
    finish(errs)
}

/// Validates `instance` against `schema`. The schema is checked first and its errors are returned
/// unchanged. Otherwise every instance error is returned, at most [`MAX_ERRORS`].
pub fn validate(schema: &Value, instance: &Value) -> Result<(), Vec<String>> {
    check_schema(schema)?;
    let mut errs = Vec::new();
    eval(schema, schema, instance, "", 0, &mut errs);
    finish(errs)
}

/// The string values of the top-level `outcome` property's `enum`, for roles that declare their
/// outcomes. A local `$ref` on that property is followed once. Returns `None` when there is no
/// such enum, or when it holds a non-string value.
pub fn outcome_enum(schema: &Value) -> Option<Vec<String>> {
    let prop = schema.get("properties")?.get("outcome")?;
    let prop = match prop.get("$ref").and_then(Value::as_str) {
        Some(r) => resolve_ref(schema, r)?,
        None => prop,
    };
    prop.get("enum")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect()
}

fn finish(mut errs: Vec<String>) -> Result<(), Vec<String>> {
    if errs.is_empty() {
        return Ok(());
    }
    errs.truncate(MAX_ERRORS);
    Err(errs)
}

fn child(ptr: &str, token: &str) -> String {
    format!("{ptr}/{}", token.replace('~', "~0").replace('/', "~1"))
}

fn is_schema(v: &Value) -> bool {
    matches!(v, Value::Object(_) | Value::Bool(_))
}

fn is_string_array(v: &Value) -> bool {
    v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
}

/// Resolves `#/$defs/<name>` or `#/definitions/<name>` (one segment only) against `root`.
fn resolve_ref<'a>(root: &'a Value, r: &str) -> Option<&'a Value> {
    let (section, name) = r
        .strip_prefix("#/$defs/")
        .map(|n| ("$defs", n))
        .or_else(|| r.strip_prefix("#/definitions/").map(|n| ("definitions", n)))?;
    if name.is_empty() || name.contains('/') {
        return None;
    }
    root.get(section)?.get(name)
}

fn check_node(node: &Value, ptr: &str, root: &Value, errs: &mut Vec<String>) {
    let map = match node {
        Value::Bool(_) => return,
        Value::Object(map) => map,
        _ => {
            errs.push(format!("{ptr}: schema must be an object or boolean"));
            return;
        }
    };
    for (key, val) in map {
        let kp = child(ptr, key);
        match key.as_str() {
            "type" => check_type(val, &kp, errs),
            "properties" | "$defs" | "definitions" => match val.as_object() {
                Some(subs) => {
                    for (name, sub) in subs {
                        check_node(sub, &child(&kp, name), root, errs);
                    }
                }
                None => errs.push(format!("{kp}: must be an object of schemas")),
            },
            "required" => {
                if !is_string_array(val) {
                    errs.push(format!("{kp}: must be an array of strings"));
                }
            }
            "enum" => {
                if !val.is_array() {
                    errs.push(format!("{kp}: must be an array"));
                }
            }
            "const" | "default" | "examples" => {}
            "description" | "title" | "$schema" | "$id" => {
                if !val.is_string() {
                    errs.push(format!("{kp}: must be a string"));
                }
            }
            "items" | "additionalProperties" => {
                if is_schema(val) {
                    check_node(val, &kp, root, errs);
                } else {
                    errs.push(format!("{kp}: must be a schema or boolean"));
                }
            }
            "minItems" | "maxItems" | "minLength" | "maxLength" => {
                if val.as_u64().is_none() {
                    errs.push(format!("{kp}: must be a non-negative integer"));
                }
            }
            "minimum" | "maximum" => {
                if !val.is_number() {
                    errs.push(format!("{kp}: must be a number"));
                }
            }
            "pattern" => match val.as_str() {
                Some(p) => {
                    if let Err(e) = Regex::new(p) {
                        errs.push(format!("{kp}: invalid pattern `{p}`: {e}"));
                    }
                }
                None => errs.push(format!("{kp}: must be a string")),
            },
            "$ref" => check_ref(val, &kp, root, errs),
            "oneOf" | "anyOf" => match val.as_array() {
                Some(alts) if !alts.is_empty() => {
                    for (i, alt) in alts.iter().enumerate() {
                        check_node(alt, &child(&kp, &i.to_string()), root, errs);
                    }
                }
                _ => errs.push(format!("{kp}: must be a non-empty array of schemas")),
            },
            _ => errs.push(format!("unsupported keyword `{key}` at {kp}")),
        }
    }
}

fn check_type(val: &Value, kp: &str, errs: &mut Vec<String>) {
    let names: Vec<&Value> = match val {
        Value::String(_) => vec![val],
        Value::Array(list) if !list.is_empty() => list.iter().collect(),
        _ => {
            errs.push(format!("{kp}: type must be a type name or a non-empty array of type names"));
            return;
        }
    };
    for name in names {
        match name.as_str() {
            Some(s) if TYPE_NAMES.contains(&s) => {}
            Some(s) => errs.push(format!("unknown type `{s}` at {kp}")),
            None => errs.push(format!("{kp}: type names must be strings")),
        }
    }
}

fn check_ref(val: &Value, kp: &str, root: &Value, errs: &mut Vec<String>) {
    match val.as_str() {
        Some(r) if resolve_ref(root, r).is_some() => {}
        Some(r) => errs.push(format!("unresolvable $ref `{r}` at {kp}")),
        None => errs.push(format!("{kp}: $ref must be a string")),
    }
}

fn eval(
    schema: &Value,
    root: &Value,
    inst: &Value,
    ptr: &str,
    depth: usize,
    errs: &mut Vec<String>,
) {
    if depth > MAX_DEPTH {
        errs.push(format!("{ptr}: nesting exceeds {MAX_DEPTH} levels (cyclic $ref?)"));
        return;
    }
    let map = match schema {
        Value::Bool(true) => return,
        Value::Bool(false) => {
            errs.push(format!("{ptr}: no value is allowed here"));
            return;
        }
        Value::Object(map) => map,
        // check_schema rejects every other shape before evaluation starts.
        _ => return,
    };
    if let Some(r) = map.get("$ref").and_then(Value::as_str) {
        match resolve_ref(root, r) {
            Some(target) => eval(target, root, inst, ptr, depth + 1, errs),
            None => errs.push(format!("unresolvable $ref `{r}` at {ptr}")),
        }
    }
    if let Some(t) = map.get("type") {
        if !type_matches(t, inst) {
            errs.push(format!("{ptr}: expected {}, found {}", type_label(t), describe(inst)));
        }
    }
    if let Some(e) = map.get("enum").and_then(Value::as_array) {
        if !e.iter().any(|x| json_eq(x, inst)) {
            errs.push(format!("{ptr}: {inst} not in enum {}", Value::Array(e.clone())));
        }
    }
    if let Some(c) = map.get("const") {
        if !json_eq(c, inst) {
            errs.push(format!("{ptr}: {inst} != const {c}"));
        }
    }
    eval_object(map, root, inst, ptr, depth, errs);
    eval_array(map, root, inst, ptr, depth, errs);
    eval_string(map, inst, ptr, errs);
    eval_number(map, inst, ptr, errs);
    if let Some(alts) = map.get("oneOf").and_then(Value::as_array) {
        let matched = alts.iter().filter(|s| passes(s, root, inst, ptr, depth)).count();
        if matched != 1 {
            errs.push(format!("{ptr}: matches {matched} of oneOf alternatives, expected exactly 1"));
        }
    }
    if let Some(alts) = map.get("anyOf").and_then(Value::as_array) {
        if !alts.iter().any(|s| passes(s, root, inst, ptr, depth)) {
            errs.push(format!("{ptr}: matches none of anyOf alternatives"));
        }
    }
}

fn passes(alt: &Value, root: &Value, inst: &Value, ptr: &str, depth: usize) -> bool {
    let mut errs = Vec::new();
    eval(alt, root, inst, ptr, depth + 1, &mut errs);
    errs.is_empty()
}

fn eval_object(
    map: &Map<String, Value>,
    root: &Value,
    inst: &Value,
    ptr: &str,
    depth: usize,
    errs: &mut Vec<String>,
) {
    let Value::Object(obj) = inst else { return };
    if let Some(req) = map.get("required").and_then(Value::as_array) {
        for name in req.iter().filter_map(Value::as_str) {
            if !obj.contains_key(name) {
                errs.push(format!("{ptr}: missing required property `{name}`"));
            }
        }
    }
    let props = map.get("properties").and_then(Value::as_object);
    if let Some(props) = props {
        for (name, sub) in props {
            if let Some(v) = obj.get(name) {
                eval(sub, root, v, &child(ptr, name), depth + 1, errs);
            }
        }
    }
    if let Some(extra) = map.get("additionalProperties") {
        for (name, v) in obj {
            if props.is_some_and(|p| p.contains_key(name)) {
                continue;
            }
            let cp = child(ptr, name);
            match extra {
                Value::Bool(true) => {}
                Value::Bool(false) => errs.push(format!("{cp}: additional property not allowed")),
                schema => eval(schema, root, v, &cp, depth + 1, errs),
            }
        }
    }
}

fn eval_array(
    map: &Map<String, Value>,
    root: &Value,
    inst: &Value,
    ptr: &str,
    depth: usize,
    errs: &mut Vec<String>,
) {
    let Value::Array(items) = inst else { return };
    check_len(map, ptr, items.len() as u64, "minItems", "maxItems", errs);
    if let Some(item_schema) = map.get("items") {
        for (i, v) in items.iter().enumerate() {
            eval(item_schema, root, v, &child(ptr, &i.to_string()), depth + 1, errs);
        }
    }
}

fn eval_string(map: &Map<String, Value>, inst: &Value, ptr: &str, errs: &mut Vec<String>) {
    let Value::String(s) = inst else { return };
    check_len(map, ptr, s.chars().count() as u64, "minLength", "maxLength", errs);
    if let Some(p) = map.get("pattern").and_then(Value::as_str) {
        if let Ok(re) = Regex::new(p) {
            if !re.is_match(s) {
                errs.push(format!("{ptr}: does not match pattern `{p}`"));
            }
        }
    }
}

fn check_len(
    map: &Map<String, Value>,
    ptr: &str,
    len: u64,
    min_kw: &str,
    max_kw: &str,
    errs: &mut Vec<String>,
) {
    if let Some(min) = map.get(min_kw).and_then(Value::as_u64) {
        if len < min {
            errs.push(format!("{ptr}: length {len} < {min_kw} {min}"));
        }
    }
    if let Some(max) = map.get(max_kw).and_then(Value::as_u64) {
        if len > max {
            errs.push(format!("{ptr}: length {len} > {max_kw} {max}"));
        }
    }
}

fn eval_number(map: &Map<String, Value>, inst: &Value, ptr: &str, errs: &mut Vec<String>) {
    let Value::Number(n) = inst else { return };
    let Some(x) = n.as_f64() else { return };
    if let Some(min) = map.get("minimum") {
        if min.as_f64().is_some_and(|m| x < m) {
            errs.push(format!("{ptr}: {inst} < minimum {min}"));
        }
    }
    if let Some(max) = map.get("maximum") {
        if max.as_f64().is_some_and(|m| x > m) {
            errs.push(format!("{ptr}: {inst} > maximum {max}"));
        }
    }
}

fn is_integer(n: &Number) -> bool {
    n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.is_finite() && f.fract() == 0.0)
}

fn type_is(name: &str, inst: &Value) -> bool {
    match name {
        "object" => inst.is_object(),
        "array" => inst.is_array(),
        "string" => inst.is_string(),
        "number" => inst.is_number(),
        "integer" => inst.as_number().is_some_and(is_integer),
        "boolean" => inst.is_boolean(),
        "null" => inst.is_null(),
        _ => false,
    }
}

fn type_matches(t: &Value, inst: &Value) -> bool {
    match t {
        Value::String(s) => type_is(s, inst),
        Value::Array(list) => list.iter().filter_map(Value::as_str).any(|s| type_is(s, inst)),
        _ => false,
    }
}

fn type_label(t: &Value) -> String {
    match t {
        Value::String(s) => s.clone(),
        Value::Array(list) => list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" or "),
        _ => String::new(),
    }
}

/// Short description of an instance for messages: scalars with their value, containers by kind.
fn describe(inst: &Value) -> String {
    match inst {
        Value::Null => "null".to_string(),
        Value::Bool(b) => format!("boolean {b}"),
        Value::Number(n) => {
            let kind = if is_integer(n) { "integer" } else { "number" };
            format!("{kind} {n}")
        }
        Value::String(_) => format!("string {inst}"),
        Value::Array(_) => "array".to_string(),
        Value::Object(_) => "object".to_string(),
    }
}

/// Equality for `enum` and `const`, comparing numbers by value (so `1` equals `1.0`).
fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json_eq(v, w)))
        }
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn findings_schema() -> Value {
        json!({
            "type": "array",
            "items": {
                "type": "object",
                "required": ["id", "title", "file", "line"],
                "properties": {
                    "id": {"type": "string", "minLength": 1},
                    "title": {"type": "string"},
                    "file": {"type": "string"},
                    "line": {"type": "integer", "minimum": 1},
                    "severity": {"enum": ["low", "medium", "high"]},
                    "difficulty": {"type": "number", "minimum": 0, "maximum": 1}
                }
            }
        })
    }

    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    fn errors(schema: &Value, instance: &Value) -> Vec<String> {
        validate(schema, instance).unwrap_err()
    }

    #[test]
    fn findings_schema_accepts_good_instance() {
        let s = findings_schema();
        assert_eq!(check_schema(&s), Ok(()));
        let good = json!([{
            "id": "a", "title": "t", "file": "f.rs", "line": 1,
            "severity": "low", "difficulty": 0.5
        }]);
        assert_eq!(validate(&s, &good), Ok(()));
        assert_eq!(validate(&s, &json!([])), Ok(()));
    }

    #[test]
    fn findings_schema_reports_each_error_kind_with_pointer() {
        let bad = json!([
            {"id": "a", "title": "t", "file": "f.rs", "line": 0, "severity": "urgent", "difficulty": 0.5},
            {"id": "b", "file": "f.rs", "line": 1.5, "severity": "low", "difficulty": 1.4},
            {"id": 3, "title": "x", "file": "y", "line": 2, "severity": "high", "difficulty": 0.1}
        ]);
        let got = sorted(errors(&findings_schema(), &bad));
        let want = sorted(vec![
            "/0/line: 0 < minimum 1".to_string(),
            "/0/severity: \"urgent\" not in enum [\"low\",\"medium\",\"high\"]".to_string(),
            "/1: missing required property `title`".to_string(),
            "/1/line: expected integer, found number 1.5".to_string(),
            "/1/difficulty: 1.4 > maximum 1".to_string(),
            "/2/id: expected string, found integer 3".to_string(),
        ]);
        assert_eq!(got, want);
    }

    #[test]
    fn ref_to_defs_and_definitions_resolves() {
        let s = json!({
            "$defs": {
                "sev": {"enum": ["low", "high"]},
                "finding": {
                    "type": "object",
                    "required": ["severity"],
                    "properties": {"severity": {"$ref": "#/$defs/sev"}}
                }
            },
            "type": "array",
            "items": {"$ref": "#/$defs/finding"}
        });
        assert_eq!(check_schema(&s), Ok(()));
        assert_eq!(validate(&s, &json!([{"severity": "low"}])), Ok(()));
        assert_eq!(
            sorted(errors(&s, &json!([{"severity": "mid"}]))),
            vec!["/0/severity: \"mid\" not in enum [\"low\",\"high\"]".to_string()]
        );
        assert_eq!(
            errors(&s, &json!([{}])),
            vec!["/0: missing required property `severity`".to_string()]
        );

        let d = json!({
            "definitions": {"n": {"type": "integer"}},
            "properties": {"a": {"$ref": "#/definitions/n"}}
        });
        assert_eq!(validate(&d, &json!({"a": 4})), Ok(()));
        assert_eq!(
            errors(&d, &json!({"a": "x"})),
            vec!["/a: expected integer, found string \"x\"".to_string()]
        );
    }

    #[test]
    fn unsupported_keyword_is_rejected() {
        assert_eq!(
            check_schema(&json!({"type": "object", "minProperties": 1})),
            Err(vec!["unsupported keyword `minProperties` at /minProperties".to_string()])
        );
        let nested = json!({"properties": {"email": {"type": "string", "format": "email"}}});
        assert_eq!(
            check_schema(&nested),
            Err(vec!["unsupported keyword `format` at /properties/email/format".to_string()])
        );
        assert_eq!(
            errors(&nested, &json!({"email": "x"})),
            vec!["unsupported keyword `format` at /properties/email/format".to_string()]
        );
    }

    #[test]
    fn unresolvable_ref_bad_pattern_and_bad_type_are_schema_errors() {
        assert_eq!(
            check_schema(&json!({"$ref": "#/$defs/missing"})),
            Err(vec!["unresolvable $ref `#/$defs/missing` at /$ref".to_string()])
        );
        let external = json!({"properties": {"a": {"$ref": "https://example.com/x.json"}}});
        assert_eq!(
            check_schema(&external),
            Err(vec![
                "unresolvable $ref `https://example.com/x.json` at /properties/a/$ref".to_string()
            ])
        );
        let bad_pattern = check_schema(&json!({"properties": {"a": {"pattern": "("}}})).unwrap_err();
        assert_eq!(bad_pattern.len(), 1);
        assert!(bad_pattern[0].starts_with("/properties/a/pattern: invalid pattern `(`"), "{bad_pattern:?}");
        assert_eq!(
            check_schema(&json!({"type": "thing"})),
            Err(vec!["unknown type `thing` at /type".to_string()])
        );
        assert_eq!(
            check_schema(&json!({"properties": {"a": "nope"}})),
            Err(vec!["/properties/a: schema must be an object or boolean".to_string()])
        );
    }

    #[test]
    fn one_of_needs_exactly_one_match() {
        let s = json!({"properties": {"v": {"oneOf": [
            {"type": "string"},
            {"type": "string", "minLength": 2}
        ]}}});
        assert_eq!(validate(&s, &json!({"v": "a"})), Ok(()));
        assert_eq!(
            errors(&s, &json!({"v": "ab"})),
            vec!["/v: matches 2 of oneOf alternatives, expected exactly 1".to_string()]
        );
        assert_eq!(
            errors(&s, &json!({"v": 1})),
            vec!["/v: matches 0 of oneOf alternatives, expected exactly 1".to_string()]
        );
    }

    #[test]
    fn any_of_needs_one_match() {
        let s = json!({"properties": {"v": {"anyOf": [{"type": "string"}, {"type": "null"}]}}});
        assert_eq!(validate(&s, &json!({"v": null})), Ok(()));
        assert_eq!(
            errors(&s, &json!({"v": 1})),
            vec!["/v: matches none of anyOf alternatives".to_string()]
        );
    }

    #[test]
    fn additional_properties_false_rejects_extra_keys() {
        let s = json!({
            "type": "object",
            "properties": {"a": {"type": "integer"}},
            "additionalProperties": false
        });
        assert_eq!(validate(&s, &json!({"a": 1})), Ok(()));
        assert_eq!(
            errors(&s, &json!({"a": 1, "b": 2})),
            vec!["/b: additional property not allowed".to_string()]
        );
        let typed = json!({"additionalProperties": {"type": "string"}});
        assert_eq!(
            errors(&typed, &json!({"x": 1})),
            vec!["/x: expected string, found integer 1".to_string()]
        );
    }

    #[test]
    fn pattern_matches_the_string() {
        let s = json!({"type": "object", "properties": {
            "id": {"type": "string", "pattern": "^[a-z]+-[0-9]+$"}
        }});
        assert_eq!(validate(&s, &json!({"id": "abc-12"})), Ok(()));
        assert_eq!(
            errors(&s, &json!({"id": "ABC"})),
            vec!["/id: does not match pattern `^[a-z]+-[0-9]+$`".to_string()]
        );
        assert_eq!(
            errors(&s, &json!({"id": "x abc-12 y"})),
            vec!["/id: does not match pattern `^[a-z]+-[0-9]+$`".to_string()]
        );
    }

    #[test]
    fn outcome_enum_reads_top_level_property() {
        let s = json!({"properties": {"outcome": {"type": "string", "enum": ["pass", "fail", "skip"]}}});
        assert_eq!(
            outcome_enum(&s),
            Some(vec!["pass".to_string(), "fail".to_string(), "skip".to_string()])
        );
        assert_eq!(outcome_enum(&json!({"properties": {"name": {"type": "string"}}})), None);
        assert_eq!(outcome_enum(&json!({"properties": {"outcome": {"type": "string"}}})), None);
        assert_eq!(outcome_enum(&json!({"properties": {"outcome": {"enum": ["a", 1]}}})), None);
        let via_ref = json!({
            "$defs": {"o": {"enum": ["a", "b"]}},
            "properties": {"outcome": {"$ref": "#/$defs/o"}}
        });
        assert_eq!(outcome_enum(&via_ref), Some(vec!["a".to_string(), "b".to_string()]));
    }

    #[test]
    fn integer_accepts_whole_floats_and_number_accepts_fractions() {
        assert_eq!(validate(&json!({"type": "integer"}), &json!(2.0)), Ok(()));
        assert_eq!(validate(&json!({"type": "number"}), &json!(1.5)), Ok(()));
        assert_eq!(validate(&json!({"type": "number"}), &json!(1)), Ok(()));
        assert_eq!(
            errors(&json!({"type": ["string", "null"]}), &json!(1)),
            vec![": expected string or null, found integer 1".to_string()]
        );
    }

    #[test]
    fn false_schema_rejects_and_boolean_schema_check_passes() {
        assert_eq!(check_schema(&json!(true)), Ok(()));
        assert_eq!(
            errors(&json!({"properties": {"a": false}}), &json!({"a": 1})),
            vec!["/a: no value is allowed here".to_string()]
        );
    }

    #[test]
    fn ref_cycle_is_cut_off_with_one_error() {
        let s = json!({"$defs": {"a": {"$ref": "#/$defs/a"}}, "$ref": "#/$defs/a"});
        assert_eq!(check_schema(&s), Ok(()));
        let errs = errors(&s, &json!(1));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("cyclic $ref"), "{errs:?}");
    }

    #[test]
    fn errors_are_capped() {
        let s = json!({"type": "array", "items": {"type": "string"}});
        let inst = Value::Array((0..100).map(|i| json!(i)).collect());
        assert_eq!(errors(&s, &inst).len(), MAX_ERRORS);
    }
}
