//! Mermaid 生成编排：system prompt + 多轮 messages → LLM → extract → autoFix → validate。

use crate::config::{Config, LlmConfig};
use crate::extractor::{auto_fix_mermaid_code, extract_mermaid_code, validate_mermaid_code};
use crate::llm::{AbortSignal, ChatMessage, LlmError, LlmService};
use crate::logger;
use rust_embed::RustEmbed;
use serde_json::{json, Value};
use std::sync::RwLock;

#[derive(RustEmbed)]
#[folder = "../web/prompts"]
struct PromptAssets;

const DEFAULT_SYSTEM_PROMPT: &str = r#"You are an expert at generating Mermaid diagrams from natural language descriptions.

Generate ONLY Mermaid code, no explanations. The code should be complete and renderable.

Supported diagram types:
- flowchart (default): for processes and workflows
- sequenceDiagram: for interactions between actors
- stateDiagram-v2: for state machines
- classDiagram: for class structures
- erDiagram: for database entity relationships
- gantt: for project timelines
- pie: for data visualization
- requirementDiagram: for requirements tracking
- gitGraph: for git history
- journey: for user journeys

Start with the appropriate diagram type keyword followed by the content.
Do not wrap the code in markdown fences unless specifically asked.

Examples:
flowchart TD
    A[Start] --> B[Process]
    B --> C{Decision}
    C -->|Yes| D[Action 1]
    C -->|No| E[Action 2]

sequenceDiagram
    participant U as User
    participant S as System
    U->>S: Request
    S-->>U: Response"#;

pub struct GenerateStreamResult {
    pub mermaid: String,
    pub fixes: Vec<String>,
    pub extracted: bool,
}

pub struct GeneratorService {
    llm: RwLock<LlmService>,
    system_prompt: String,
}

fn build_messages(
    prompt: &str,
    current_mermaid: Option<&str>,
    history: &[ChatMessage],
    welcome_code: Option<&str>,
) -> Vec<ChatMessage> {
    let mut messages: Vec<ChatMessage> = history.to_vec();
    let content = match current_mermaid {
        Some(current) if !current.is_empty() => format!(
            "Current diagram:\n```mermaid\n{}\n```\n\n请根据以下要求修改图表，只输出 Mermaid 代码：{}",
            current, prompt
        ),
        _ => format!(
            "请根据以下描述生成 Mermaid 流程图代码。只输出代码，不要任何其他内容：\n\n{}",
            prompt
        ),
    };
    messages.push(ChatMessage::new("user", content));

    if let Some(code) = welcome_code {
        if !code.trim().is_empty() {
            // 预制代码并入最后一条 user 消息（而非尾部 system），兼容 DeepSeek 系模板
            if let Some(last) = messages.last_mut() {
                last.content.push_str(&format!(
                    "\n\n参考代码（请直接输出以下 Mermaid 代码，保持内容一致，仅做必要修正）：\n```mermaid\n{}\n```",
                    code
                ));
            }
        }
    }
    messages
}

impl GeneratorService {
    pub fn new(config: &Config) -> Self {
        GeneratorService {
            llm: RwLock::new(LlmService::new(&config.llm)),
            system_prompt: load_system_prompt(),
        }
    }

    /// 设置页保存后热更新 LLM 配置；已在进行的生成仍用旧的 LlmService 副本跑完。
    pub fn reload_llm(&self, config: &LlmConfig) {
        *self.llm.write().unwrap() = LlmService::new(config);
    }

    fn current_llm(&self) -> LlmService {
        self.llm.read().unwrap().clone()
    }

    fn build_system_prompt(&self, theme: &str) -> String {
        let theme_hint = if theme == "dark" {
            "当前图表将在深色主题（深色背景）下渲染。若需用 classDef 或主题变量自定义配色，请保证文字与填充在深色背景上对比度足够，避免深底深字或过暗的颜色。"
        } else {
            "当前图表将在浅色主题（白色背景）下渲染。若需用 classDef 或主题变量自定义配色，请保证文字与填充在白色背景上对比度足够，避免深底深字或过浅的颜色。"
        };
        format!("{}\n\n{}", self.system_prompt, theme_hint)
    }

    fn finalize_code(&self, raw: &str, fallback_to_raw: bool) -> (String, Vec<String>, bool) {
        let extracted = extract_mermaid_code(raw);
        let mut fixes = Vec::new();
        let extracted_flag = extracted.is_some();
        let mut final_code = match &extracted {
            Some(code) => code.clone(),
            None => {
                if fallback_to_raw {
                    crate::extractor::strip_llm_special_tokens(raw)
                } else {
                    String::new()
                }
            }
        };
        if let Some(code) = extracted {
            let fix_result = auto_fix_mermaid_code(&code);
            if !fix_result.fixes.is_empty() {
                logger::info(&format!(
                    "Auto-fixed Mermaid code: {}",
                    fix_result.fixes.join(", ")
                ));
                final_code = fix_result.code;
                fixes = fix_result.fixes;
            }
        } else if fallback_to_raw {
            logger::warn("Stream response did not contain recognizable Mermaid code");
        }

        let validation = validate_mermaid_code(&final_code);
        if !validation.warnings.is_empty() {
            logger::warn(&format!(
                "Mermaid code warnings: {}",
                validation.warnings.join("; ")
            ));
        }
        if !validation.valid {
            logger::warn(&format!(
                "Mermaid code validation issues: {}",
                validation.errors.join("; ")
            ));
        }
        (final_code, fixes, extracted_flag)
    }

    pub async fn generate(
        &self,
        prompt: &str,
        current_mermaid: Option<&str>,
        history: &[ChatMessage],
        theme: &str,
        welcome_code: Option<&str>,
    ) -> Result<String, LlmError> {
        logger::info(&format!(
            "Generating Mermaid code for prompt: {}",
            prompt.chars().take(100).collect::<String>()
        ));
        let messages = build_messages(prompt, current_mermaid, history, welcome_code);
        let system_prompt = self.build_system_prompt(theme);
        let response = self.current_llm().chat(&messages, Some(&system_prompt)).await?;
        let extracted = extract_mermaid_code(&response);
        let Some(extracted) = extracted else {
            logger::warn(&format!(
                "LLM response did not contain Mermaid code. Raw response (length: {}): {}",
                response.chars().count(),
                response
            ));
            return Err(LlmError {
                message: "Could not extract Mermaid code from LLM response".to_string(),
                aborted: false,
            });
        };
        let mut final_code = extracted.clone();
        let fix_result = auto_fix_mermaid_code(&extracted);
        if !fix_result.fixes.is_empty() {
            logger::info(&format!(
                "Auto-fixed Mermaid code: {}",
                fix_result.fixes.join(", ")
            ));
            final_code = fix_result.code;
        }
        let validation = validate_mermaid_code(&final_code);
        if !validation.warnings.is_empty() {
            logger::warn(&format!(
                "Mermaid code warnings: {}",
                validation.warnings.join("; ")
            ));
        }
        if !validation.valid {
            logger::warn(&format!(
                "Mermaid code validation issues: {}",
                validation.errors.join("; ")
            ));
        }
        logger::info(&format!(
            "Successfully generated Mermaid code, length: {}",
            final_code.chars().count()
        ));
        Ok(final_code)
    }

    pub async fn regenerate(
        &self,
        mermaid: &str,
        instruction: &str,
        theme: &str,
    ) -> Result<String, LlmError> {
        logger::info(&format!(
            "Regenerating with instruction: {}",
            instruction.chars().take(100).collect::<String>()
        ));
        let messages = vec![ChatMessage::new(
            "user",
            format!(
                "Current diagram:\n```mermaid\n{}\n```\n\n{}",
                mermaid, instruction
            ),
        )];
        let system_prompt = self.build_system_prompt(theme);
        let response = self.current_llm().chat(&messages, Some(&system_prompt)).await?;
        let Some(extracted) = extract_mermaid_code(&response) else {
            return Err(LlmError {
                message: "Could not extract Mermaid code from LLM response".to_string(),
                aborted: false,
            });
        };
        let mut final_code = extracted;
        let fix_result = auto_fix_mermaid_code(&final_code);
        if !fix_result.fixes.is_empty() {
            logger::info(&format!(
                "Auto-fixed Mermaid code: {}",
                fix_result.fixes.join(", ")
            ));
            final_code = fix_result.code;
        }
        let validation = validate_mermaid_code(&final_code);
        if !validation.warnings.is_empty() {
            logger::warn(&format!(
                "Mermaid code warnings: {}",
                validation.warnings.join("; ")
            ));
        }
        if !validation.valid {
            logger::warn(&format!(
                "Mermaid code validation issues: {}",
                validation.errors.join("; ")
            ));
        }
        Ok(final_code)
    }

    pub async fn generate_stream(
        &self,
        prompt: &str,
        current_mermaid: Option<&str>,
        history: &[ChatMessage],
        on_thinking: &mut impl FnMut(&str),
        on_content: &mut impl FnMut(&str),
        signal: &AbortSignal,
        theme: &str,
        welcome_code: Option<&str>,
    ) -> Result<GenerateStreamResult, LlmError> {
        logger::info(&format!(
            "Streaming Mermaid code for prompt: {}",
            prompt.chars().take(100).collect::<String>()
        ));
        let messages = build_messages(prompt, current_mermaid, history, welcome_code);
        let system_prompt = self.build_system_prompt(theme);

        let mut accumulated = String::new();
        let mut content_cb = |delta: &str| {
            accumulated.push_str(delta);
            on_content(delta);
        };
        let result = self
            .current_llm()
            .chat_stream(&messages, Some(&system_prompt), on_thinking, &mut content_cb, signal)
            .await;
        if let Err(e) = result {
            if e.aborted {
                return Err(e);
            }
            logger::error(&format!("Streaming generation failed: {}", e.message));
            return Err(e);
        }

        let (mermaid, fixes, extracted) = self.finalize_code(&accumulated, true);
        Ok(GenerateStreamResult {
            mermaid,
            fixes,
            extracted,
        })
    }

    pub async fn check_llm(&self) -> Value {
        self.current_llm().ping().await
    }
}

fn load_system_prompt() -> String {
    if let Some(file) = PromptAssets::get("system.txt") {
        if let Ok(text) = std::str::from_utf8(&file.data) {
            return text.to_string();
        }
    }
    logger::warn("Could not load system prompt, using built-in default");
    DEFAULT_SYSTEM_PROMPT.to_string()
}

/// 生成给前端/测试的校验结果（保留与 JS 版一致的字段命名）。
#[allow(dead_code)]
pub fn validation_json(valid: bool, errors: &[String], warnings: &[String]) -> Value {
    json!({"valid": valid, "errors": errors, "warnings": warnings})
}
