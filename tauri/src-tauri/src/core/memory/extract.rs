//! 自动记忆抽取的本地规则实现。
//!
//! 目标是“宁可少抽，不可瞎抽”：只从用户的明确表达里找偏好/约定/事实，
//! 所有结果都进入审阅队列，不直接写入长期记忆。LLM 抽取在命令层单独实现。

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedCandidate {
    pub title: String,
    pub body: String,
    pub keywords: String,
    pub kind: String,
    pub scope: String,
    pub reason: String,
}

const MAX_CANDIDATES: usize = 3;

fn split_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    for ch in text.chars() {
        if matches!(ch, '。' | '！' | '？' | '!' | '?' | '；' | ';' | '\n' | '\r') {
            let sentence = buf.trim();
            if !sentence.is_empty() {
                out.push(sentence.to_string());
            }
            buf.clear();
        } else {
            buf.push(ch);
        }
    }
    let sentence = buf.trim();
    if !sentence.is_empty() {
        out.push(sentence.to_string());
    }
    out
}

fn is_cue(sentence: &str) -> Option<&'static str> {
    const ZH_CUES: &[&str] = &[
        "记住", "以后都", "以后", "之后", "我的偏好", "我喜欢", "我不喜欢", "我习惯",
        "我通常", "我一般", "我倾向于", "我们约定", "项目约定", "约定", "规范", "默认使用",
        "必须",
    ];
    const EN_CUES: &[&str] = &[
        "remember", "always use", "i prefer", "i like", "i do not like", "we agreed",
        "by default", "must",
    ];
    for &cue in ZH_CUES {
        if sentence.contains(cue) {
            return Some(cue);
        }
    }
    let lower = sentence.to_lowercase();
    for &cue in EN_CUES {
        if lower.contains(cue) {
            return Some(cue);
        }
    }
    None
}

fn sentence_body(sentence: &str) -> String {
    let stripped = sentence
        .trim()
        .trim_start_matches(|c: char| c == '，' || c == ',' || c == '：' || c == ':');
    stripped.to_string()
}

fn title_for(sentence: &str) -> String {
    let title: String = sentence.chars().take(40).collect();
    title.trim().to_string()
}

fn classify(sentence: &str) -> (&'static str, &'static str) {
    let lower = sentence.to_lowercase();
    let kind = if ["喜欢", "偏好", "不喜欢", "习惯", "通常", "一般", "倾向", "prefer", "like"]
        .iter()
        .any(|word| lower.contains(*word))
    {
        "preference"
    } else if ["约定", "规范", "必须", "默认", "always", "must", "default"]
        .iter()
        .any(|word| lower.contains(*word))
    {
        "reference"
    } else {
        "fact"
    };
    let scope = if kind == "preference"
        && (sentence.contains('我') || sentence.contains("以后") || sentence.contains("回答"))
    {
        "global"
    } else {
        "project"
    };
    (kind, scope)
}

/// 从一段用户文本中按明确线索抽取候选记忆（最多 3 条，未去重/未过滤敏感内容）。
pub fn extract_rule_candidates(user_text: &str) -> Vec<ExtractedCandidate> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for sentence in split_sentences(user_text) {
        if out.len() >= MAX_CANDIDATES {
            break;
        }
        let sentence = sentence.trim();
        if sentence.is_empty()
            || sentence.chars().count() < 8
            || sentence.chars().count() > 500
            || sentence.ends_with('?')
            || sentence.ends_with('？')
        {
            continue;
        }
        let Some(cue) = is_cue(sentence) else {
            continue;
        };
        let body = sentence_body(sentence);
        if body.is_empty() || !seen.insert(body.clone()) {
            continue;
        }
        let title = title_for(&body);
        if title.is_empty() {
            continue;
        }
        let (kind, scope) = classify(&body);
        out.push(ExtractedCandidate {
            title,
            body,
            keywords: String::new(),
            kind: kind.to_string(),
            scope: scope.to_string(),
            reason: format!("规则命中：{cue}"),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_explicit_preferences_and_conventions() {
        let out = extract_rule_candidates(
            "请记住，我喜欢用中文回答，先给结论再解释原因。这个项目约定：发布前必须先跑回归测试。今天天气不错。",
        );
        assert_eq!(out.len(), 2);
        assert!(out.iter().any(|c| c.kind == "preference" && c.scope == "global"));
        assert!(out.iter().any(|c| c.kind == "reference"));
        assert!(out.iter().all(|c| c.reason.starts_with("规则命中：")));
    }

    #[test]
    fn skips_questions_and_short_noise() {
        assert!(extract_rule_candidates("你记住没有？").is_empty());
        assert!(extract_rule_candidates("记住").is_empty());
        assert!(extract_rule_candidates("今天把表格发我").is_empty());
    }

    #[test]
    fn caps_candidates_per_message() {
        let text = "记住：我喜欢中文。记住：我喜欢简洁。记住：我喜欢先结论。记住：我喜欢带例子。";
        let out = extract_rule_candidates(text);
        assert_eq!(out.len(), MAX_CANDIDATES);
    }
}
