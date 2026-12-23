//! Mermaid 代码提取与自动修复链（Web 版 src/services/extractor.js 的 Rust 移植）。
//! 修复顺序与 Web 版严格一致，日志/返回的 fixes 文案保持英文原文。

use crate::logger;
use regex::Regex;
use std::sync::OnceLock;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("invalid regex")
}

/// 剥离 LLM 特殊 token 字面泄漏（<｜end▁of▁sentence｜> 等）。
pub fn strip_llm_special_tokens(text: &str) -> String {
    if text.is_empty() {
        return text.to_string();
    }
    let mut out = text.to_string();
    static FULLWIDTH: OnceLock<Regex> = OnceLock::new();
    static ASCII: OnceLock<Regex> = OnceLock::new();
    let fullwidth = FULLWIDTH.get_or_init(|| re(r"<｜[^｜\n]*｜>"));
    let ascii = ASCII.get_or_init(|| re(r"<\|(?:endoftext|im_start|im_end)\|>"));
    out = fullwidth.replace_all(&out, "").into_owned();
    out = ascii.replace_all(&out, "").into_owned();
    out
}

/// 从 LLM 响应中提取 Mermaid 代码。
pub fn extract_mermaid_code(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    static THINK: OnceLock<Regex> = OnceLock::new();
    let think = THINK.get_or_init(|| re(r"(?is)<think>[\s\S]*?</think>"));
    let text = think.replace_all(text, "").trim().to_string();
    let text = strip_llm_special_tokens(&text);

    logger::debug(&format!(
        "Extracting Mermaid code from response, length: {}",
        text.len()
    ));

    static FENCED_MERMAID: OnceLock<Regex> = OnceLock::new();
    let fenced_mermaid = FENCED_MERMAID.get_or_init(|| re(r"(?is)```mermaid\s*([\s\S]*?)```"));
    if let Some(caps) = fenced_mermaid.captures(&text) {
        return Some(caps[1].trim().to_string());
    }

    static FENCED_PLAIN: OnceLock<Regex> = OnceLock::new();
    let fenced_plain = FENCED_PLAIN.get_or_init(|| re(r"(?s)```\s*([\s\S]*?)```"));
    if let Some(caps) = fenced_plain.captures(&text) {
        let code = caps[1].trim().to_string();
        if is_mermaid_code(&code) {
            return Some(code);
        }
    }

    let trimmed = text.trim();
    if is_mermaid_code(trimmed) {
        return Some(trimmed.to_string());
    }

    // 关键字清单与 is_mermaid_code 模式保持一致（"三处同步"硬约束）。
    // cynefin-beta 比 cynefin 长，长关键字放前面；sankey/xychart/block/packet 接受 bare 与 -beta。
    static KEYWORDS: OnceLock<Regex> = OnceLock::new();
    let keywords = KEYWORDS.get_or_init(|| {
        re(concat!(
            r"(?is)(flowchart\s+[^\n]+|sequenceDiagram\s+[\s\S]*?|stateDiagram-v2\s+[\s\S]*?|",
            r"classDiagram\s+[\s\S]*?|erDiagram\s+[\s\S]*?|gantt\s+[\s\S]*?|pie\s+[\s\S]*?|",
            r"requirementDiagram\s+[\s\S]*?|gitGraph\s+[\s\S]*?|journey\s+[\s\S]*?|",
            r"quadrantChart\s+[\s\S]*?|(?:C4Context|C4Container|C4Component|C4Dynamic|C4Deployment)\s+[\s\S]*?|",
            r"mindmap\s+[\s\S]*?|timeline\s+[\s\S]*?|sankey(?:-beta)?\s+[\s\S]*?|",
            r"xychart(?:-beta)?\s+[\s\S]*?|block(?:-beta)?\s+[\s\S]*?|packet(?:-beta)?\s+[\s\S]*?|",
            r"kanban\s+[\s\S]*?|architecture-beta\s+[\s\S]*?|radar-beta\s+[\s\S]*?|",
            r"treemap\s+[\s\S]*?|venn-beta\s+[\s\S]*?|(?:ishikawa|fishbone)\s+[\s\S]*?|",
            r"wardley\s+[\s\S]*?|treeView-beta\s+[\s\S]*?|cynefin-beta\s+[\s\S]*?|",
            r"swimlanes\s+[\s\S]*?|eventmodeling\s+[\s\S]*?)"
        ))
    });
    if keywords.is_match(&text) {
        return Some(text.trim().to_string());
    }

    logger::warn("Could not extract Mermaid code from response");
    None
}

/// 剥离 Mermaid frontmatter（提取链路已不再调用，保留供回归/兜底路径复用）。
#[allow(dead_code)]
pub fn strip_frontmatter(code: &str) -> String {
    if code.is_empty() {
        return code.to_string();
    }
    static FRONTMATTER: OnceLock<Regex> = OnceLock::new();
    let frontmatter = FRONTMATTER.get_or_init(|| re(r"^---[ \t]*\r?\n[\s\S]*?\r?\n---[ \t]*\r?\n?"));
    frontmatter.replace(code, "").trim().to_string()
}

/// 文本是否像 Mermaid 代码（模式清单覆盖 mermaid 11.16.1 支持的图类型）。
pub fn is_mermaid_code(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            r"(?i)flowchart\s*[TD]?[LR]?",
            r"(?i)sequenceDiagram",
            r"(?i)stateDiagram-v2",
            r"(?i)classDiagram",
            r"(?i)erDiagram",
            r"(?i)gantt",
            r"(?i)pie\s*\{",
            r"(?i)requirementDiagram",
            r"(?i)gitGraph",
            r"(?i)journey",
            r"(?i)graph\s*[TD]?[LR]?",
            r"(?i)quadrantChart",
            r"(?i)(C4Context|C4Container|C4Component|C4Dynamic|C4Deployment)",
            r"(?i)mindmap",
            r"(?i)timeline",
            r"(?i)sankey(?:-beta)?",
            r"(?i)xychart(?:-beta)?",
            r"(?im)^block(?:-beta)?(?-u:\b)",
            r"(?i)packet(?:-beta)?",
            r"(?i)kanban",
            r"(?i)architecture-beta",
            r"(?i)radar-beta",
            r"(?i)treemap",
            r"(?i)venn-beta",
            r"(?i)(ishikawa|fishbone)",
            r"(?i)wardley",
            r"(?i)treeView-beta",
            r"(?i)cynefin-beta",
            r"(?i)swimlanes",
            r"(?i)eventmodeling",
        ]
        .iter()
        .map(|p| re(p))
        .collect()
    });
    patterns.iter().any(|p| p.is_match(text))
}

pub struct Validation {
    pub valid: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn validate_mermaid_code(code: &str) -> Validation {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if code.is_empty() {
        errors.push("Code is empty or not a string".to_string());
        return Validation {
            valid: false,
            errors,
            warnings,
        };
    }

    let count = |ch: char| code.chars().filter(|c| *c == ch).count();
    if count('[') != count(']') {
        errors.push("Unbalanced square brackets".to_string());
    }
    if count('(') != count(')') {
        errors.push("Unbalanced parentheses".to_string());
    }
    if count('{') != count('}') {
        errors.push("Unbalanced braces".to_string());
    }

    if code.chars().any(|c| c as u32 > 0xFFFF) {
        errors.push(
            "Code contains emoji characters which may cause Mermaid parse errors. Use plain text instead."
                .to_string(),
        );
    }

    static CN_PUNCT: OnceLock<Regex> = OnceLock::new();
    let cn_punct = CN_PUNCT.get_or_init(|| re("[，；：。（）【】《》\"'、！？]"));
    if cn_punct.is_match(code) {
        warnings.push(
            "Code contains Chinese punctuation marks. Consider using English half-width punctuation (,;:.()[]) for better compatibility."
                .to_string(),
        );
    }

    if code.contains('\t') {
        warnings.push("Code contains tab characters. Use spaces for indentation instead.".to_string());
    }

    let trailing = code
        .split('\n')
        .filter(|line| line.trim_end() != *line && !line.trim_end().is_empty())
        .count();
    if trailing > 0 {
        warnings.push(format!("{} line(s) have trailing whitespace.", trailing));
    }

    Validation {
        valid: errors.is_empty(),
        errors,
        warnings,
    }
}

struct FixResult {
    fixed: bool,
    code: String,
}

fn trim_end_ws(s: &str) -> String {
    s.trim_end().to_string()
}

/// 修复 erDiagram 关系行被错误加引号的关系标签。
fn fix_erd_relationship_labels(code: &str) -> FixResult {
    static GUARD: OnceLock<Regex> = OnceLock::new();
    let guard = GUARD.get_or_init(|| re(r"(?i)(?-u:\b)erDiagram(?-u:\b)"));
    if !guard.is_match(code) {
        return FixResult {
            fixed: false,
            code: code.to_string(),
        };
    }

    static RELATION: OnceLock<Regex> = OnceLock::new();
    let relation = RELATION.get_or_init(|| {
        re(r"(\|\||\}o|\}\||o\||o\{|\|\{)[-.]+(\|\||\}o|\}\||o\||o\{|\|\{)")
    });
    static DOUBLE_QUOTED: OnceLock<Regex> = OnceLock::new();
    let double_quoted = DOUBLE_QUOTED.get_or_init(|| re(r#"\s*:\s*"([^"]*)"\s*$"#));
    static SINGLE_QUOTED: OnceLock<Regex> = OnceLock::new();
    let single_quoted = SINGLE_QUOTED.get_or_init(|| re(r"\s*:\s*'([^']*)'\s*$"));
    static SAFE: OnceLock<Regex> = OnceLock::new();
    let safe = SAFE.get_or_init(|| re(r"^[a-zA-Z][a-zA-Z0-9_]*$"));

    let mut changed = false;
    let out: Vec<String> = code
        .split('\n')
        .map(|line| {
            if !relation.is_match(line) {
                return line.to_string();
            }
            for label_re in [double_quoted, single_quoted] {
                if let Some(caps) = label_re.captures(line) {
                    let label = caps[1].to_string();
                    changed = true;
                    if safe.is_match(&label) {
                        return label_re
                            .replace(line, format!(" : {}", label).as_str())
                            .into_owned();
                    }
                    return trim_end_ws(&label_re.replace(line, ""));
                }
            }
            line.to_string()
        })
        .collect();

    if !changed {
        return FixResult {
            fixed: false,
            code: code.to_string(),
        };
    }
    FixResult {
        fixed: true,
        code: out.join("\n"),
    }
}

/// 修复 gitGraph 行尾 v10+ cherry-pick 后缀 `&<branch>`。
fn fix_gitgraph_cherry_pick(code: &str) -> FixResult {
    static GUARD: OnceLock<Regex> = OnceLock::new();
    let guard = GUARD.get_or_init(|| re(r"(?i)(?-u:\b)gitGraph(?-u:\b)"));
    if !guard.is_match(code) {
        return FixResult {
            fixed: false,
            code: code.to_string(),
        };
    }

    static SUFFIX: OnceLock<Regex> = OnceLock::new();
    let suffix = SUFFIX.get_or_init(|| re(r"\s+&[A-Za-z0-9_./-]+\s*$"));
    static HEAD: OnceLock<Regex> = OnceLock::new();
    let head = HEAD.get_or_init(|| re(r"^(commit|merge)(?-u:\b)"));

    let mut changed = false;
    let out: Vec<String> = code
        .split('\n')
        .map(|line| {
            let trimmed = line.trim_start();
            if !head.is_match(trimmed) || !suffix.is_match(line) {
                return line.to_string();
            }
            changed = true;
            trim_end_ws(&suffix.replace(line, ""))
        })
        .collect();

    if !changed {
        return FixResult {
            fixed: false,
            code: code.to_string(),
        };
    }
    FixResult {
        fixed: true,
        code: out.join("\n"),
    }
}

/// 修复 gitGraph merge 行上 v10+ 的 merge-algorithm type 关键字。
fn fix_gitgraph_merge_type(code: &str) -> FixResult {
    static GUARD: OnceLock<Regex> = OnceLock::new();
    let guard = GUARD.get_or_init(|| re(r"(?i)(?-u:\b)gitGraph(?-u:\b)"));
    if !guard.is_match(code) {
        return FixResult {
            fixed: false,
            code: code.to_string(),
        };
    }

    static MERGE_HEAD: OnceLock<Regex> = OnceLock::new();
    let merge_head = MERGE_HEAD.get_or_init(|| re(r"^merge(?-u:\b)"));
    static TYPE_CAPTURE: OnceLock<Regex> = OnceLock::new();
    let type_capture = TYPE_CAPTURE.get_or_init(|| re(r#"(?-u:\b)type:\s*([^\s"]+)"#));
    static TYPE_REMOVE: OnceLock<Regex> = OnceLock::new();
    let type_remove = TYPE_REMOVE.get_or_init(|| re(r"\s*(?-u:\b)type:\s*\S+"));
    static V10_TYPES: OnceLock<Regex> = OnceLock::new();
    let v10_types = V10_TYPES
        .get_or_init(|| re(r"(?i)^(SQUASH|REBASE|FAST_FORWARD|FAST-FORWARD|NO_FF)$"));

    let mut changed = false;
    let out: Vec<String> = code
        .split('\n')
        .map(|line| {
            let trimmed = line.trim_start();
            if !merge_head.is_match(trimmed) {
                return line.to_string();
            }
            let Some(caps) = type_capture.captures(trimmed) else {
                return line.to_string();
            };
            if !v10_types.is_match(&caps[1]) {
                return line.to_string();
            }
            changed = true;
            trim_end_ws(&type_remove.replace(line, ""))
        })
        .collect();

    if !changed {
        return FixResult {
            fixed: false,
            code: code.to_string(),
        };
    }
    FixResult {
        fixed: true,
        code: out.join("\n"),
    }
}

/// 修复 gitGraph 头部 v10.3.0+ 的方向参数（LR / TB / RL / BT）。
fn fix_gitgraph_orientation(code: &str) -> FixResult {
    static GUARD: OnceLock<Regex> = OnceLock::new();
    let guard = GUARD.get_or_init(|| re(r"(?i)(?-u:\b)gitGraph(?-u:\b)"));
    if !guard.is_match(code) {
        return FixResult {
            fixed: false,
            code: code.to_string(),
        };
    }

    static ORIENTATION: OnceLock<Regex> = OnceLock::new();
    let orientation =
        ORIENTATION.get_or_init(|| re(r"(?i)(?-u:\b)gitGraph\s+(LR|TB|RL|BT)(?-u:\b)[ \t]*:?"));
    if !orientation.is_match(code) {
        return FixResult {
            fixed: false,
            code: code.to_string(),
        };
    }
    let replaced = orientation.replace(code, "gitGraph");
    FixResult {
        fixed: true,
        code: replaced.trim_end_matches([' ', '\t']).to_string(),
    }
}

/// 修复 sequenceDiagram 中包含 `else` 的 `opt` 块（转换为 `alt`）。
fn fix_opt_with_else(code: &str) -> FixResult {
    static GUARD: OnceLock<Regex> = OnceLock::new();
    let guard = GUARD.get_or_init(|| re(r"(?i)(?-u:\b)sequenceDiagram(?-u:\b)"));
    if !guard.is_match(code) {
        return FixResult {
            fixed: false,
            code: code.to_string(),
        };
    }
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    let block = BLOCK.get_or_init(|| re(r"(?i)^(opt|alt|par|loop|critical|rect|box)(?-u:\b)"));
    static ELSE: OnceLock<Regex> = OnceLock::new();
    let else_re = ELSE.get_or_init(|| re(r"(?i)^else(?-u:\b)"));
    static END: OnceLock<Regex> = OnceLock::new();
    let end_re = END.get_or_init(|| re(r"(?i)^end(?-u:\b)"));
    static OPT: OnceLock<Regex> = OnceLock::new();
    let opt_re = OPT.get_or_init(|| re(r"(?i)(?-u:\b)opt(?-u:\b)"));

    let mut lines: Vec<String> = code.split('\n').map(|s| s.to_string()).collect();
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut opt_lines: Vec<usize> = Vec::new();

    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if let Some(caps) = block.captures(trimmed) {
            stack.push((caps[1].to_lowercase(), i));
            continue;
        }
        if else_re.is_match(trimmed) {
            if let Some((kind, line_no)) = stack.last() {
                if kind == "opt" {
                    opt_lines.push(*line_no);
                }
            }
            continue;
        }
        if end_re.is_match(trimmed) {
            stack.pop();
        }
    }

    if opt_lines.is_empty() {
        return FixResult {
            fixed: false,
            code: code.to_string(),
        };
    }
    for line_no in opt_lines {
        lines[line_no] = opt_re.replace(&lines[line_no], "alt").into_owned();
    }
    FixResult {
        fixed: true,
        code: lines.join("\n"),
    }
}

pub struct AutoFixResult {
    pub code: String,
    pub fixes: Vec<String>,
}

pub fn auto_fix_mermaid_code(code: &str) -> AutoFixResult {
    if code.is_empty() {
        return AutoFixResult {
            code: code.to_string(),
            fixes: Vec::new(),
        };
    }
    let mut fixes = Vec::new();
    let mut fixed = code.to_string();

    if fixed.chars().any(|c| c as u32 > 0xFFFF) {
        fixed = fixed.chars().filter(|c| (*c as u32) <= 0xFFFF).collect();
        fixes.push("Removed emoji characters".to_string());
    }

    let chinese_map = [
        ('，', ","),
        ('；', ";"),
        ('：', ":"),
        ('（', "("),
        ('）', ")"),
        ('【', "["),
        ('】', "]"),
    ];
    let mut has_chinese_punct = false;
    for (from, to) in chinese_map {
        if fixed.contains(from) {
            fixed = fixed.replace(from, to);
            has_chinese_punct = true;
        }
    }
    if has_chinese_punct {
        fixes.push("Replaced Chinese punctuation with English equivalents".to_string());
    }

    if fixed.contains('\t') {
        fixed = fixed.replace('\t', "    ");
        fixes.push("Replaced tabs with 4 spaces".to_string());
    }

    let opt_fix = fix_opt_with_else(&fixed);
    if opt_fix.fixed {
        fixed = opt_fix.code;
        fixes.push("Converted opt block with else to alt".to_string());
    }

    let erd_fix = fix_erd_relationship_labels(&fixed);
    if erd_fix.fixed {
        fixed = erd_fix.code;
        fixes.push("Stripped quoted erDiagram relationship labels".to_string());
    }

    let cherry_fix = fix_gitgraph_cherry_pick(&fixed);
    if cherry_fix.fixed {
        fixed = cherry_fix.code;
        fixes.push("Stripped v10 cherry-pick suffix from gitGraph commit/merge".to_string());
    }

    let merge_fix = fix_gitgraph_merge_type(&fixed);
    if merge_fix.fixed {
        fixed = merge_fix.code;
        fixes.push(
            "Stripped v10 merge type (SQUASH/REBASE/FAST_FORWARD/NO_FF) from gitGraph merge"
                .to_string(),
        );
    }

    let orient_fix = fix_gitgraph_orientation(&fixed);
    if orient_fix.fixed {
        fixed = orient_fix.code;
        fixes.push("Stripped v10.3.0+ orientation (LR/TB/RL/BT) from gitGraph header".to_string());
    }

    let trimmed: String = fixed
        .split('\n')
        .map(|line| line.trim_end())
        .collect::<Vec<_>>()
        .join("\n");
    if trimmed != code && fixes.is_empty() {
        fixes.push("Removed trailing whitespace".to_string());
    }

    AutoFixResult {
        code: trimmed,
        fixes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_fenced_mermaid() {
        let text = "```mermaid\nflowchart TD\n  A --> B\n```";
        assert_eq!(extract_mermaid_code(text).unwrap(), "flowchart TD\n  A --> B");
    }

    #[test]
    fn fixes_opt_with_else() {
        let code = "sequenceDiagram\n  opt 条件\n    A->>B: x\n  else 否则\n    A->>C: y\n  end";
        let res = auto_fix_mermaid_code(code);
        assert!(res.fixes.iter().any(|f| f.contains("opt block")));
        assert!(res.code.contains("alt 条件"));
    }

    #[test]
    fn fixes_gitgraph_v10_syntax() {
        let code = "gitGraph LR\n  commit &main\n  merge dev type: SQUASH";
        let res = auto_fix_mermaid_code(code);
        assert!(res.code.starts_with("gitGraph\n"));
        assert!(!res.code.contains("&main"));
        assert!(!res.code.contains("SQUASH"));
    }

    #[test]
    fn strips_special_tokens() {
        let text = "flowchart TD\nA --> B<｜end▁of▁sentence｜>";
        assert!(!extract_mermaid_code(text).unwrap().contains("end▁of▁sentence"));
    }
}
