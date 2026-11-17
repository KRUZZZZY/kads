//! Line diffs between config texts, for showing what a reload changed.
//!
//! Only changed lines are printed, each hunk introduced by `@@ old L<n> new L<m>` (1-based line
//! numbers where the hunk starts). Lines keep their terminators while comparing, so a change
//! that only adds or drops the final newline is still reported.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

/// Above this many DP cells the LCS is skipped and every old line is shown removed, every new
/// line added. Keeps memory bounded on pathological inputs.
const MAX_LCS_CELLS: usize = 4_000_000;

#[derive(Clone, Copy)]
enum Op {
    Same,
    Del,
    Add,
}

/// Changed lines between `old` and `new`, or an empty string when the texts are equal.
pub fn line_diff(old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let a: Vec<&str> = old.split_inclusive('\n').collect();
    let b: Vec<&str> = new.split_inclusive('\n').collect();
    let (n, m) = (a.len(), b.len());
    let ops = if n.saturating_mul(m) > MAX_LCS_CELLS {
        (0..n)
            .map(|_| Op::Del)
            .chain((0..m).map(|_| Op::Add))
            .collect()
    } else {
        lcs_ops(&a, &b)
    };
    render(&a, &b, &ops)
}

/// Per-file diff of two source maps. A file absent from one side counts as empty text. Each
/// changed file gets a `--- <file>` header followed by its [`line_diff`].
pub fn sources_diff(old: &BTreeMap<String, String>, new: &BTreeMap<String, String>) -> String {
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut out = String::new();
    for name in names {
        let a = old.get(name).map_or("", String::as_str);
        let b = new.get(name).map_or("", String::as_str);
        if a == b {
            continue;
        }
        let _ = writeln!(out, "--- {name}");
        out.push_str(&line_diff(a, b));
    }
    out
}

/// Edit script from a longest-common-subsequence table, walked forwards.
fn lcs_ops(a: &[&str], b: &[&str]) -> Vec<Op> {
    let (n, m) = (a.len(), b.len());
    let w = m + 1;
    // dp[i * w + j] = LCS length of a[i..] and b[j..].
    let mut dp = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * w + j] = if a[i] == b[j] {
                dp[(i + 1) * w + j + 1] + 1
            } else {
                dp[(i + 1) * w + j].max(dp[i * w + j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            ops.push(Op::Same);
            i += 1;
            j += 1;
        } else if i < n && (j >= m || dp[(i + 1) * w + j] >= dp[i * w + j + 1]) {
            ops.push(Op::Del);
            i += 1;
        } else {
            ops.push(Op::Add);
            j += 1;
        }
    }
    ops
}

fn render(a: &[&str], b: &[&str], ops: &[Op]) -> String {
    let mut out = String::new();
    let (mut i, mut j) = (0usize, 0usize);
    let mut in_hunk = false;
    for op in ops {
        match op {
            Op::Same => {
                in_hunk = false;
                i += 1;
                j += 1;
            }
            Op::Del | Op::Add => {
                if !in_hunk {
                    let _ = writeln!(out, "@@ old L{} new L{}", i + 1, j + 1);
                    in_hunk = true;
                }
                if let Op::Del = op {
                    let _ = writeln!(out, "-{}", a[i].trim_end_matches('\n'));
                    i += 1;
                } else {
                    let _ = writeln!(out, "+{}", b[j].trim_end_matches('\n'));
                    j += 1;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_texts_have_no_diff() {
        assert_eq!(line_diff("a\nb\n", "a\nb\n"), "");
        assert_eq!(line_diff("", ""), "");
    }

    #[test]
    fn single_line_change_shows_only_that_line() {
        let old = "one\ntwo\nthree\n";
        let new = "one\n2\nthree\n";
        assert_eq!(line_diff(old, new), "@@ old L2 new L2\n-two\n+2\n");
    }

    #[test]
    fn pure_addition_and_removal() {
        assert_eq!(line_diff("a\nb\n", "a\nb\nc\n"), "@@ old L3 new L3\n+c\n");
        assert_eq!(line_diff("a\nb\nc\n", "a\nc\n"), "@@ old L2 new L2\n-b\n");
        assert_eq!(line_diff("", "x\n"), "@@ old L1 new L1\n+x\n");
    }

    #[test]
    fn separate_hunks_each_get_a_header() {
        let old = "a\nb\nc\nd\ne\n";
        let new = "A\nb\nc\nd\nE\n";
        assert_eq!(
            line_diff(old, new),
            "@@ old L1 new L1\n-a\n+A\n@@ old L5 new L5\n-e\n+E\n"
        );
    }

    #[test]
    fn trailing_newline_change_is_reported() {
        assert_eq!(line_diff("a\nb", "a\nb\n"), "@@ old L2 new L2\n-b\n+b\n");
    }

    #[test]
    fn oversized_input_falls_back_to_full_replacement() {
        let old: String = (0..2001).map(|i| format!("a{i}\n")).collect();
        let new = "b\n";
        let out = line_diff(&old, new);
        assert_eq!(out.lines().filter(|l| l.starts_with('-')).count(), 2001);
        assert_eq!(out.lines().filter(|l| l.starts_with('+')).count(), 1);
        assert!(out.starts_with("@@ old L1 new L1\n-a0\n"));
        assert!(out.ends_with("+b\n"));
    }

    #[test]
    fn sources_diff_lists_changed_and_added_files() {
        let old: BTreeMap<String, String> =
            [("lanes.toml".to_string(), "x = 1\n".to_string())].into_iter().collect();
        let new: BTreeMap<String, String> = [
            ("lanes.toml".to_string(), "x = 2\n".to_string()),
            ("policy.toml".to_string(), "y = 1\n".to_string()),
            ("repo.toml".to_string(), "r\n".to_string()),
        ]
        .into_iter()
        .collect();
        let out = sources_diff(&old, &new);
        let expected = "--- lanes.toml\n@@ old L1 new L1\n-x = 1\n+x = 2\n\
                        --- policy.toml\n@@ old L1 new L1\n+y = 1\n\
                        --- repo.toml\n@@ old L1 new L1\n+r\n";
        assert_eq!(out, expected);
        assert_eq!(sources_diff(&new, &new), "");
    }
}
