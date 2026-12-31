//! `.dockerignore` parser and matcher for `COPY` build context staging.

use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
struct IgnoreRule {
    negated: bool,
    dir_only: bool,
    pattern: String,
}

/// Compiled `.dockerignore` rule list applied in order (last match wins).
#[derive(Debug, Clone, Default)]
pub(super) struct DockerIgnore {
    rules: Vec<IgnoreRule>,
}

impl DockerIgnore {
    /// Loads `<context_root>/.dockerignore` if present; missing/unreadable yields an empty matcher.
    pub(super) fn load_for_context(context_root: &Path) -> Self {
        let path = context_root.join(".dockerignore");
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(_) => Self::default(),
        }
    }

    /// Parses `.dockerignore` text supporting `#` comments, blank lines, `!` negation,
    /// trailing `/`, and `*`/`**`/`?` globs.
    pub(super) fn parse(text: &str) -> Self {
        let mut rules = Vec::new();
        for raw_line in text.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let (negated, rest) = match trimmed.strip_prefix('!') {
                Some(r) => (true, r.trim()),
                None => (false, trimmed),
            };
            if rest.is_empty() {
                continue;
            }
            let normalized = rest.replace('\\', "/");
            let dir_only = normalized.ends_with('/');
            let mut pattern = normalized.trim_end_matches('/').to_owned();
            while let Some(stripped) = pattern.strip_prefix("./") {
                pattern = stripped.to_owned();
            }
            while let Some(stripped) = pattern.strip_prefix('/') {
                pattern = stripped.to_owned();
            }
            if pattern.is_empty() {
                continue;
            }
            rules.push(IgnoreRule {
                negated,
                dir_only,
                pattern,
            });
        }
        Self { rules }
    }

    /// Returns `true` if any rule uses `!` negation (so ignored dirs may contain rescued files).
    pub(super) fn has_negations(&self) -> bool {
        self.rules.iter().any(|r| r.negated)
    }

    /// Returns `true` when `rel_path` (context-relative POSIX path) is excluded by `.dockerignore`.
    pub(super) fn is_ignored(&self, rel_path: &str, is_dir: bool) -> bool {
        let clean = rel_path
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_owned();
        if clean.is_empty() || self.rules.is_empty() {
            return false;
        }
        let mut ignored = false;
        for rule in &self.rules {
            if matches_rule(rule, &clean, is_dir) {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

fn matches_rule(rule: &IgnoreRule, rel_path: &str, is_dir: bool) -> bool {
    if rule.dir_only {
        if is_dir && glob_match(&rule.pattern, rel_path) {
            return true;
        }
        return path_ancestors_match(&rule.pattern, rel_path);
    }
    if glob_match(&rule.pattern, rel_path) {
        return true;
    }
    path_ancestors_match(&rule.pattern, rel_path)
}

fn path_ancestors_match(pattern: &str, rel_path: &str) -> bool {
    for (idx, ch) in rel_path.char_indices() {
        if ch == '/' && glob_match(pattern, &rel_path[..idx]) {
            return true;
        }
    }
    false
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p_segs: Vec<&str> = pattern.split('/').collect();
    let t_segs: Vec<&str> = text.split('/').collect();
    match_segments(&p_segs, &t_segs)
}

fn match_segments(pattern: &[&str], path: &[&str]) -> bool {
    if pattern.is_empty() {
        return path.is_empty();
    }
    if pattern[0] == "**" {
        if match_segments(&pattern[1..], path) {
            return true;
        }
        return !path.is_empty() && match_segments(pattern, &path[1..]);
    }
    if path.is_empty() {
        return false;
    }
    if match_segment_glob(pattern[0], path[0]) {
        return match_segments(&pattern[1..], &path[1..]);
    }
    false
}

fn match_segment_glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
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
    fn matches_globs_doublestar_dir_prefixes_comments_and_negation() {
        let di = DockerIgnore::parse(
            r#"
# Comment line
   
*.log
**/*.tmp
node_modules/
build
!important.log
!build/keep.txt
"#,
        );
        assert!(di.is_ignored("app.log", false));
        assert!(!di.is_ignored("important.log", false));
        assert!(di.is_ignored("a/b/c.tmp", false));
        assert!(di.is_ignored("scratch.tmp", false));
        assert!(di.is_ignored("node_modules", true));
        assert!(di.is_ignored("node_modules/pkg/index.js", false));
        assert!(!di.is_ignored("node_modules", false));
        assert!(di.is_ignored("build", true));
        assert!(di.is_ignored("build/out.bin", false));
        assert!(!di.is_ignored("build/keep.txt", false));
        assert!(!di.is_ignored("src/main.rs", false));
    }
}
