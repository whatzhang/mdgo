//! 记忆写入的轻量敏感内容识别。
//!
//! 只做确定性规则匹配，不调用模型；命中后：
//! - 自动抽取直接跳过候选；
//! - 手动/工具写入需要显式确认（`confirm_sensitive`）才能落库。
//! 规则宁可有少量误报，也不 silently 把密钥/证件号写进长期记忆。

use regex::Regex;
use std::sync::OnceLock;

fn regex_cell(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("敏感内容正则必须合法"))
}

fn key_value_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex_cell(
        &RE,
        r"(?i)(api[_-]?key|secret|token|access[_-]?key|password|passwd|pwd)\s*[:=]\s*\S+",
    )
}

fn cn_secret_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex_cell(&RE, r"(密码|口令)\s*(是|为|[:=：])\s*\S+")
}

fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex_cell(
        &RE,
        r"(?i)\b(sk-[A-Za-z0-9_-]{16,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16})\b",
    )
}

fn bearer_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex_cell(&RE, r"(?i)\bBearer\s+[A-Za-z0-9._-]{20,}")
}

fn private_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex_cell(&RE, r"-----BEGIN [A-Z ]*PRIVATE KEY-----")
}

fn cn_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex_cell(&RE, r"\b\d{17}[\dXx]\b")
}

fn bank_card_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex_cell(&RE, r"\b(?:\d[ -]?){16,19}\b")
}

fn phone_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex_cell(&RE, r"\b1[3-9]\d{9}\b")
}

/// 返回命中的敏感类型（人类可读原因）。空数组表示未发现。
pub fn detect_sensitive(text: &str) -> Vec<&'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let mut reasons = Vec::new();
    if token_re().is_match(text) {
        reasons.push("API Key / 令牌");
    }
    if key_value_re().is_match(text) {
        reasons.push("密钥或密码字段");
    }
    if cn_secret_re().is_match(text) {
        reasons.push("密码/口令");
    }
    if bearer_re().is_match(text) {
        reasons.push("Bearer 令牌");
    }
    if private_key_re().is_match(text) {
        reasons.push("私钥");
    }
    if cn_id_re().is_match(text) {
        reasons.push("身份证号");
    }
    if bank_card_re().is_match(text) {
        reasons.push("银行卡号");
    }
    if phone_re().is_match(text) {
        reasons.push("手机号");
    }
    reasons
}

/// 是否检测到敏感内容。
pub fn is_sensitive(text: &str) -> bool {
    !detect_sensitive(text).is_empty()
}

/// 组合标题、正文与关键词；写入侧用它们判断是否要确认。
pub fn detect_sensitive_fields(title: &str, body: &str, keywords: &str) -> Vec<&'static str> {
    detect_sensitive(&format!("{title}\n{body}\n{keywords}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_secrets_and_personal_numbers() {
        assert!(is_sensitive("api_key: sk-abcdefghijklmnopqrstuvwxyz123456"));
        assert!(is_sensitive("我的密码是 hunter2"));
        assert!(is_sensitive("Authorization: Bearer abcdefghijklmnopqrstuvwxyz"));
        assert!(is_sensitive("-----BEGIN PRIVATE KEY-----"));
        assert!(is_sensitive("身份证号 11010519491231002X"));
        assert!(is_sensitive("手机号 13800138000"));
        assert!(is_sensitive("银行账号 6222021234567890123"));
    }

    #[test]
    fn ordinary_preferences_are_not_sensitive() {
        assert!(!is_sensitive("我喜欢用中文回答，先给结论再解释原因"));
        assert!(!is_sensitive("项目约定：发布前必须先跑回归测试"));
        assert!(!is_sensitive("token 用量统计需要包含输入和输出"));
        assert!(!is_sensitive("用 with 连接两个条件"));
    }
}
