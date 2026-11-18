//! Command-template expansion for provider commands (`providers.toml` `command = [...]`).
//!
//! Placeholders are `{model} {effort} {cwd} {out} {mode} {mode_sandbox} {readonly_flag}
//! {session_out} {resume} {tools}`. `{tools}` is the session's tool list joined with commas (a duet lead's
//! read-only set, for example), and empty when the session names none. Unknown `{...}` text is left as it is.
//!
//! Dropping rules, applied after substitution:
//! - an element containing `{resume}` is dropped when there is no resume id;
//! - an element that expands to the empty string (and was not empty to begin with) is
//!   dropped, e.g. `{readonly_flag}` in write mode or `{effort}` when no effort is set;
//! - a dropped element takes with it the element directly before it when that element
//!   starts with `--` and has no placeholder, so `["--session", "{resume}"]` disappears
//!   as a pair.

/// Values substituted into a template for one session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TemplateVars {
    pub model: String,
    /// Empty when the request has no effort.
    pub effort: String,
    pub cwd: String,
    pub out: String,
    /// "write" or "read-only".
    pub mode: String,
    pub resume: Option<String>,
    pub session_out: String,
    /// The session's tools joined with commas; empty when the session names none (the CLI's default set).
    pub tools: String,
}

impl TemplateVars {
    /// The mode string for a write flag.
    pub fn mode_for(write: bool) -> &'static str {
        if write {
            "write"
        } else {
            "read-only"
        }
    }

    fn lookup(&self, name: &str) -> Option<String> {
        let write = self.mode == "write";
        Some(match name {
            "model" => self.model.clone(),
            "effort" => self.effort.clone(),
            "cwd" => self.cwd.clone(),
            "out" => self.out.clone(),
            "mode" => self.mode.clone(),
            "mode_sandbox" => if write { "danger-full-access" } else { "read-only" }.to_string(),
            "readonly_flag" => if write { "" } else { "--read-only" }.to_string(),
            "session_out" => self.session_out.clone(),
            "tools" => self.tools.clone(),
            "resume" => self.resume.clone().unwrap_or_default(),
            _ => return None,
        })
    }
}

/// Expand every element of `template` and apply the dropping rules.
pub fn expand(template: &[String], v: &TemplateVars) -> Vec<String> {
    let expanded: Vec<String> = template.iter().map(|t| substitute(t, v)).collect();

    let mut dropped: Vec<bool> = template
        .iter()
        .zip(&expanded)
        .map(|(raw, out)| {
            (raw.contains("{resume}") && v.resume.is_none())
                || (!raw.is_empty() && out.is_empty())
        })
        .collect();

    for i in 1..template.len() {
        let prev = &template[i - 1];
        if dropped[i] && prev.starts_with("--") && !prev.contains('{') {
            dropped[i - 1] = true;
        }
    }

    expanded
        .into_iter()
        .zip(dropped)
        .filter_map(|(s, gone)| (!gone).then_some(s))
        .collect()
}

/// One left-to-right pass, so a substituted value is never rescanned for placeholders.
fn substitute(text: &str, v: &TemplateVars) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) => {
                let name = &after[..close];
                match v.lookup(name) {
                    Some(value) => out.push_str(&value),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                }
                rest = &after[close + 1..];
            }
            None => {
                out.push_str(&rest[open..]);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(write: bool, resume: Option<&str>) -> TemplateVars {
        TemplateVars {
            model: "m-1".into(),
            effort: "high".into(),
            cwd: "/work".into(),
            out: "/run/out.md".into(),
            mode: TemplateVars::mode_for(write).into(),
            resume: resume.map(str::to_string),
            session_out: "/run/s.json".into(),
            tools: String::new(),
        }
    }

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn substitutes_every_placeholder_inside_elements() {
        let t = s(&["--model={model}", "{cwd}/x", "{out}", "{session_out}", "{effort}", "{mode}"]);
        let got = expand(&t, &vars(true, None));
        assert_eq!(
            got,
            s(&["--model=m-1", "/work/x", "/run/out.md", "/run/s.json", "high", "write"])
        );
    }

    #[test]
    fn sandbox_and_readonly_flag_follow_the_mode() {
        let t = s(&["-s", "{mode_sandbox}", "{readonly_flag}", "-"]);
        assert_eq!(expand(&t, &vars(true, None)), s(&["-s", "danger-full-access", "-"]));
        assert_eq!(expand(&t, &vars(false, None)), s(&["-s", "read-only", "--read-only", "-"]));
    }

    #[test]
    fn resume_pair_is_dropped_cleanly_when_no_resume() {
        let t = s(&["run", "--model", "{model}", "--session", "{resume}"]);
        assert_eq!(expand(&t, &vars(true, None)), s(&["run", "--model", "m-1"]));
    }

    #[test]
    fn resume_pair_is_kept_when_resuming() {
        let t = s(&["run", "--session", "{resume}"]);
        assert_eq!(expand(&t, &vars(true, Some("abc"))), s(&["run", "--session", "abc"]));
    }

    #[test]
    fn resume_inside_one_element_is_dropped_without_a_flag_to_remove() {
        let t = s(&["x", "--resume={resume}", "y"]);
        assert_eq!(expand(&t, &vars(true, None)), s(&["x", "y"]));
    }

    #[test]
    fn a_flag_with_a_placeholder_is_not_removed_with_its_neighbour() {
        // "--model={model}" has a placeholder, so it is not treated as a bare flag.
        let t = s(&["--model={model}", "{resume}"]);
        assert_eq!(expand(&t, &vars(true, None)), s(&["--model=m-1"]));
    }

    #[test]
    fn empty_effort_drops_its_flag() {
        let t = s(&["-C", "{cwd}", "--effort", "{effort}", "-"]);
        let mut v = vars(true, None);
        v.effort.clear();
        assert_eq!(expand(&t, &v), s(&["-C", "/work", "-"]));
    }

    #[test]
    fn unknown_placeholders_and_braces_are_left_alone() {
        let t = s(&["{nope}", "a{b", "{model}}"]);
        assert_eq!(expand(&t, &vars(true, None)), s(&["{nope}", "a{b", "m-1}"]));
    }

    #[test]
    fn substituted_values_are_not_rescanned() {
        let mut v = vars(true, None);
        v.cwd = "{resume}".into();
        let t = s(&["{cwd}"]);
        assert_eq!(expand(&t, &v), s(&["{resume}"]));
    }

    #[test]
    fn tools_expand_to_the_list_and_drop_their_flag_when_empty() {
        let t = s(&["claude", "--tools", "{tools}", "-p"]);
        let mut v = vars(true, None);
        assert_eq!(expand(&t, &v), s(&["claude", "-p"]));
        v.tools = "Read,Grep,Glob".into();
        assert_eq!(expand(&t, &v), s(&["claude", "--tools", "Read,Grep,Glob", "-p"]));
    }

    #[test]
    fn literal_empty_element_is_kept() {
        let t = s(&["", "{resume}"]);
        assert_eq!(expand(&t, &vars(true, None)), s(&[""]));
    }
}
