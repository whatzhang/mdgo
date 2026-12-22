use regex::Regex;

/// 轻量 .gitignore 风格匹配器：支持 *、**、?、前后 /、! 否定。
/// 用于过滤本地与远端路径，避免同步内部数据。
pub struct IgnoreMatcher {
    rules: Vec<Rule>,
}

struct Rule {
    regex: Regex,
    negate: bool,
}

impl IgnoreMatcher {
    /// 通用过滤器：保留 `.mdgo-trash/`、`.mdgo/` 两条内置排除规则。
    #[allow(dead_code)] // 保留通用入口供其他场景使用；云同步走 from_task_config。
    pub fn new(dir_patterns: &[String], file_patterns: &[String]) -> Self {
        Self::build(dir_patterns, file_patterns, &[".mdgo-trash/", ".mdgo/"])
    }

    /// 云同步任务专用：只使用任务配置的目录/文件规则，不附加任何内置排除项。
    pub fn from_task_config(dir_patterns: &[String], file_patterns: &[String]) -> Self {
        Self::build(dir_patterns, file_patterns, &[])
    }

    fn build(dir_patterns: &[String], file_patterns: &[String], builtin_dirs: &[&str]) -> Self {
        let mut rules = Vec::new();
        for raw in builtin_dirs
            .iter()
            .copied()
            .chain(dir_patterns.iter().map(String::as_str))
        {
            if let Some(rule) = compile(raw, true) {
                rules.push(rule);
            }
        }
        for raw in file_patterns {
            if let Some(rule) = compile(raw, false) {
                rules.push(rule);
            }
        }
        Self { rules }
    }

    pub fn is_ignored(&self, rel_path: &str, _is_dir: bool) -> bool {
        let path = rel_path.trim_start_matches('/');
        let mut ignored = false;
        for rule in &self.rules {
            if rule.regex.is_match(path) {
                ignored = !rule.negate;
            }
        }
        ignored
    }
}

fn compile(raw: &str, dir_only_scope: bool) -> Option<Rule> {
    let mut pattern = raw.trim().to_string();
    if pattern.is_empty() || pattern.starts_with('#') {
        return None;
    }
    let mut negate = false;
    if let Some(rest) = pattern.strip_prefix('!') {
        negate = true;
        pattern = rest.to_string();
    }
    let mut dir_only = dir_only_scope;
    if pattern.ends_with('/') {
        dir_only = true;
        pattern.pop();
    }
    let anchored = pattern.starts_with('/');
    if anchored {
        pattern.remove(0);
    }
    let has_slash = pattern.contains('/');
    let mut regex = String::new();
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '*' {
            if i + 1 < chars.len() && chars[i + 1] == '*' {
                if i + 2 < chars.len() && chars[i + 2] == '/' {
                    regex.push_str("(.+/)?");
                    i += 3;
                    continue;
                }
                regex.push_str(".*");
                i += 2;
                continue;
            }
            regex.push_str("[^/]*");
            i += 1;
        } else if c == '?' {
            regex.push_str("[^/]");
            i += 1;
        } else if c == '[' {
            let mut j = i + 1;
            regex.push('[');
            if j < chars.len() && chars[j] == '!' {
                regex.push('^');
                j += 1;
            }
            while j < chars.len() && chars[j] != ']' {
                let ch = chars[j];
                if "\\^]".contains(ch) {
                    regex.push('\\');
                }
                regex.push(ch);
                j += 1;
            }
            if j < chars.len() {
                regex.push(']');
                j += 1;
            }
            i = j;
        } else if "\\^$+(){}|.".contains(c) {
            regex.push('\\');
            regex.push(c);
            i += 1;
        } else {
            regex.push(c);
            i += 1;
        }
    }
    let suffix = if dir_only { "(?:/.*)?" } else { "" };
    if anchored || has_slash {
        regex = format!("^{}{}$", regex, suffix);
    } else {
        regex = format!("(^|.*/){}{}$", regex, suffix);
    }
    Regex::new(&regex).ok().map(|regex| Rule { regex, negate })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_internal_dirs() {
        let m = IgnoreMatcher::new(
            &[".mdgo/".into(), ".git/".into()],
            &["*.tmp".into(), "*.log".into()],
        );
        assert!(m.is_ignored(".mdgo/mdgo.db", false));
        assert!(m.is_ignored("notes/.git/config", false));
        assert!(m.is_ignored("notes/a.tmp", false));
        assert!(!m.is_ignored("notes/a.md", false));
    }

    #[test]
    fn mdgo_is_builtin_ignored_even_without_user_rules() {
        let m = IgnoreMatcher::new(&[], &[]);
        assert!(m.is_ignored(".mdgo/mdgo.db", false));
        assert!(m.is_ignored("notes/.mdgo/mdgo.db", false));
        assert!(m.is_ignored(".mdgo-trash/x.md", false));
        assert!(!m.is_ignored("notes/a.md", false));
    }

    #[test]
    fn task_config_matcher_does_not_inject_internal_dirs() {
        let m = IgnoreMatcher::from_task_config(&[], &[]);
        assert!(!m.is_ignored(".mdgo/mdgo.db", false));
        assert!(!m.is_ignored("notes/.mdgo/mdgo.db", false));
        assert!(!m.is_ignored(".mdgo-trash/x.md", false));

        let m = IgnoreMatcher::from_task_config(&[".mdgo/".into(), ".mdgo-trash/".into()], &[]);
        assert!(m.is_ignored(".mdgo/mdgo.db", false));
        assert!(m.is_ignored(".mdgo-trash/x.md", false));
    }
}
