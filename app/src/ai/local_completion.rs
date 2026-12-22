use ai::api_keys::ApiKeyManager;
use ai_types::WarpAiExecutionContext;
use local_llm::error::LocalLlmError;
use local_llm::target::ResolvedLlmTarget;
use serde::Deserialize;
use warpui::{AppContext, SingletonEntity as _};

use crate::ai::RequestLimitInfo;
use crate::ai::generate_block_title::api::{GenerateBlockTitleRequest, GenerateBlockTitleResponse};
use crate::ai::generate_code_review_content::api::{
    GenerateCodeReviewContentRequest, GenerateCodeReviewContentResponse, OutputType,
};
use crate::ai::llms::LLMPreferences;
use crate::ai_assistant::requests::GenerateDialogueResult;
use crate::ai_assistant::utils::TranscriptPart;
use crate::ai_assistant::{
    AIGeneratedCommand, AIGeneratedCommandParameter, GenerateCommandsFromNaturalLanguageError,
};

const MAX_CODE_REVIEW_DIFF_CHARS: usize = 24_000;
const MAX_BLOCK_OUTPUT_CHARS: usize = 4_000;

/// Resolves the currently active personal LLM target from local settings for single-shot
/// secondary AI features in LocalOnly mode.
pub(crate) fn resolve_active_local_target(
    app: &AppContext,
    latest_prompt: &str,
) -> Result<ResolvedLlmTarget, LocalLlmError> {
    let llm_prefs = LLMPreferences::as_ref(app);
    let active = llm_prefs.get_active_base_model_for_team_uid(None, app, None);
    let routers = llm_prefs.custom_model_routers_for_request(&active.id, &active.id);
    let api_key_manager = ApiKeyManager::as_ref(app);
    local_llm::target::resolve_target(
        active.id.as_str(),
        api_key_manager.keys(),
        api_key_manager.custom_endpoints(),
        None,
        Some(&routers),
        latest_prompt,
    )
}

pub(crate) async fn complete_dialogue_answer(
    target: ResolvedLlmTarget,
    transcript: Vec<TranscriptPart>,
    prompt: String,
    execution_context: Option<WarpAiExecutionContext>,
) -> anyhow::Result<GenerateDialogueResult> {
    let mut system_prompt = String::from(
        "You are a concise, accurate terminal and software engineering assistant inside Warp. \
         Format shell commands in fenced markdown code blocks when helpful.",
    );
    if let Some(ctx) = execution_context {
        system_prompt.push_str(&format!(
            "\nEnvironment: OS={:?}, Shell={}",
            ctx.os, ctx.shell_name
        ));
        if let Some(version) = ctx.shell_version {
            system_prompt.push_str(&format!(" ({version})"));
        }
    }

    let mut user_prompt = String::new();
    for part in transcript {
        user_prompt.push_str("User:\n");
        user_prompt.push_str(&part.user.raw);
        user_prompt.push_str("\n\nAssistant:\n");
        user_prompt.push_str(&part.assistant.formatted_message.raw);
        user_prompt.push_str("\n\n");
    }
    if !user_prompt.is_empty() {
        user_prompt.push_str("User:\n");
    }
    user_prompt.push_str(&prompt);

    let answer = local_llm::complete_single_shot(target, system_prompt, user_prompt).await?;
    Ok(GenerateDialogueResult::Success {
        answer,
        truncated: false,
        request_limit_info: RequestLimitInfo::default(),
        transcript_summarized: false,
    })
}

#[derive(Deserialize)]
struct RawCommandSuggestion {
    command: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    parameters: Vec<RawCommandParameter>,
}

#[derive(Deserialize)]
struct RawCommandParameter {
    id: String,
    #[serde(default)]
    description: String,
}

pub(crate) async fn complete_commands_from_natural_language(
    target: ResolvedLlmTarget,
    prompt: String,
    execution_context: Option<WarpAiExecutionContext>,
) -> Result<Vec<AIGeneratedCommand>, GenerateCommandsFromNaturalLanguageError> {
    if prompt.trim().is_empty() {
        return Err(GenerateCommandsFromNaturalLanguageError::BadPrompt);
    }

    let mut system_prompt = String::from(
        "Translate the user's natural language request into 1 to 3 shell commands. \
         Return ONLY a valid JSON array where each element has keys command (string), \
         description (short string), and optional parameters (array of {id, description}). \
         Do not include extra prose outside the JSON array.",
    );
    if let Some(ctx) = execution_context {
        system_prompt.push_str(&format!(
            " Target OS: {:?}, Shell: {}.",
            ctx.os, ctx.shell_name
        ));
    }

    let raw = local_llm::complete_single_shot(target, system_prompt, prompt.clone())
        .await
        .map_err(|err| match err {
            LocalLlmError::RateLimited { .. } => {
                GenerateCommandsFromNaturalLanguageError::RateLimited
            }
            _ => GenerateCommandsFromNaturalLanguageError::AiProviderError,
        })?;

    let parsed = parse_command_suggestions(&raw, &prompt);
    if parsed.is_empty() {
        Err(GenerateCommandsFromNaturalLanguageError::BadPrompt)
    } else {
        Ok(parsed)
    }
}

fn parse_command_suggestions(raw: &str, fallback_description: &str) -> Vec<AIGeneratedCommand> {
    let candidate = strip_markdown_fence(raw);
    if let Ok(items) = serde_json::from_str::<Vec<RawCommandSuggestion>>(candidate) {
        let commands: Vec<AIGeneratedCommand> = items
            .into_iter()
            .filter(|item| !item.command.trim().is_empty())
            .map(|item| {
                let desc = if item.description.trim().is_empty() {
                    fallback_description.to_owned()
                } else {
                    item.description.trim().to_owned()
                };
                AIGeneratedCommand::new(
                    item.command.trim().to_owned(),
                    desc,
                    item.parameters
                        .into_iter()
                        .map(|p| AIGeneratedCommandParameter::new(p.id, p.description))
                        .collect(),
                )
            })
            .collect();
        if !commands.is_empty() {
            return commands;
        }
    }

    let single = candidate.lines().find(|line| !line.trim().is_empty());
    single
        .map(|cmd| {
            vec![AIGeneratedCommand::new(
                cmd.trim().to_owned(),
                fallback_description.to_owned(),
                Vec::new(),
            )]
        })
        .unwrap_or_default()
}

pub(crate) async fn complete_code_review_content(
    target: ResolvedLlmTarget,
    request: GenerateCodeReviewContentRequest,
) -> anyhow::Result<GenerateCodeReviewContentResponse> {
    let system_prompt = match request.output_type {
        OutputType::CommitMessage => {
            "Write a clear, concise Git commit message in English summarizing the diff. \
             Output ONLY the commit message text without code fences or surrounding commentary."
        }
        OutputType::PrTitle => {
            "Write a concise single-line Pull Request title in English (under 72 characters) \
             summarizing the branch changes. Output ONLY the title text without quotes or prefixes."
        }
        OutputType::PrDescription => {
            "Write a concise Markdown Pull Request description in English summarizing what changed \
             and why. Output ONLY the Markdown body."
        }
    };

    let mut user_prompt = String::new();
    if !request.branch_name.is_empty() {
        user_prompt.push_str(&format!("Branch: {}\n\n", request.branch_name));
    }
    if !request.commit_messages.is_empty() {
        user_prompt.push_str("Recent commit messages:\n");
        for msg in &request.commit_messages {
            user_prompt.push_str("- ");
            user_prompt.push_str(msg.trim());
            user_prompt.push('\n');
        }
        user_prompt.push('\n');
    }
    user_prompt.push_str("Diff:\n");
    user_prompt.push_str(&truncate_chars(&request.diff, MAX_CODE_REVIEW_DIFF_CHARS));

    let content =
        local_llm::complete_single_shot(target, system_prompt.to_owned(), user_prompt).await?;
    Ok(GenerateCodeReviewContentResponse {
        content: strip_markdown_fence(&content).to_owned(),
    })
}

pub(crate) async fn complete_block_title(
    target: ResolvedLlmTarget,
    request: GenerateBlockTitleRequest,
) -> anyhow::Result<GenerateBlockTitleResponse> {
    let system_prompt = "Generate a concise 3 to 8 word title describing this terminal command \
        and output. Output ONLY the plain title text without quotes or trailing punctuation."
        .to_owned();
    let user_prompt = format!(
        "Command:\n{}\n\nOutput:\n{}",
        request.command.trim(),
        truncate_chars(&request.output, MAX_BLOCK_OUTPUT_CHARS)
    );
    let title = local_llm::complete_single_shot(target, system_prompt, user_prompt).await?;
    let cleaned = title
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .trim_matches('"')
        .to_owned();
    Ok(GenerateBlockTitleResponse { title: cleaned })
}

fn strip_markdown_fence(input: &str) -> &str {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.find('\n').map(|idx| &rest[idx + 1..]).unwrap_or(rest);
        return after_lang
            .trim_end()
            .strip_suffix("```")
            .unwrap_or(after_lang)
            .trim();
    }
    trimmed
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("\n...[truncated]");
    out
}
