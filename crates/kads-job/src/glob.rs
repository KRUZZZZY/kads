//! Minimal path globs for product / test selection.
//!
//! Patterns and paths use `/` as separator. `**` as a whole segment matches any number of
//! path segments (including zero); `*` matches any run of characters within one segment
//! (never `/`); `?` matches exactly one character within a segment; everything else is
//! literal.

/// True when `path` matches `pattern`.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let segs: Vec<&str> = path.split('/').collect();
    match_segments(&pat, &segs)
}

/// True when any pattern matches `path`.
pub fn any_match(patterns: &[String], path: &str) -> bool {
    patterns.iter().any(|p| glob_match(p, path))
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match pat.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| match_segments(rest, &path[skip..])),
        Some((first, rest)) => match path.split_first() {
            Some((seg, path_rest)) => match_segment(first, seg) && match_segments(rest, path_rest),
            None => false,
        },
    }
}

/// Character-level match of one segment (`*` and `?` never cross `/`, which is already
/// excluded because segments are split on it).
fn match_segment(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) && p[pi] != '*' {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_star_matches_any_depth() {
        assert!(glob_match("src/**", "src/a/b.cpp"));
        assert!(glob_match("src/**", "src/x.h"));
        assert!(glob_match("src/**", "src"));
        assert!(!glob_match("src/**", "other/x.h"));
    }

    #[test]
    fn leading_double_star_matches_zero_or_more_segments() {
        assert!(glob_match("**/*.cpp", "a.cpp"));
        assert!(glob_match("**/*.cpp", "x/y/a.cpp"));
        assert!(!glob_match("**/*.cpp", "x/y/a.h"));
    }

    #[test]
    fn single_star_does_not_cross_separator() {
        assert!(glob_match("tests/*", "tests/a.rs"));
        assert!(!glob_match("tests/*", "tests/a/b"));
    }

    #[test]
    fn question_mark_and_literals() {
        assert!(glob_match("src/a?.rs", "src/ab.rs"));
        assert!(!glob_match("src/a?.rs", "src/abc.rs"));
        assert!(!glob_match("src/a?.rs", "src/a/.rs"));
        assert!(glob_match("README.md", "README.md"));
        assert!(!glob_match("README.md", "README.txt"));
    }

    #[test]
    fn star_inside_segment() {
        assert!(glob_match("*.h", "x.h"));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b*c", "aXXbYY"));
    }

    #[test]
    fn any_match_checks_all_patterns() {
        let pats = vec!["docs/**".to_string(), "tests/**".to_string()];
        assert!(any_match(&pats, "tests/checks.rs"));
        assert!(!any_match(&pats, "src/lib.rs"));
        assert!(!any_match(&[], "src/lib.rs"));
    }
}
