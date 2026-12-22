use crate::translate_in::{LlmMessage, UserPart};

/// Default character budget for a single tool result payload before middle truncation.
pub const MAX_TOOL_OUTPUT_CHARS: usize = 32_000;

/// Truncates oversized text preserving head and tail so stack traces and summaries remain intact.
pub fn truncate_tool_output(text: &str, max_chars: usize) -> String {
    let total_chars = text.chars().count();
    if total_chars <= max_chars || max_chars < 64 {
        return text.to_owned();
    }
    let head_len = (max_chars * 3) / 5;
    let tail_len = max_chars.saturating_sub(head_len);
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text
        .chars()
        .skip(total_chars.saturating_sub(tail_len))
        .collect();
    let omitted = total_chars.saturating_sub(head_len + tail_len);
    format!("{head}\n\n[... truncated {omitted} characters ...]\n\n{tail}")
}

/// CJK-aware rough token estimator (ASCII ~4 chars/token, non-ASCII ~1.5 chars/token).
pub fn estimate_tokens(text: &str) -> usize {
    let mut ascii = 0usize;
    let mut non_ascii = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    ascii.div_ceil(4) + (non_ascii * 2).div_ceil(3)
}

fn estimate_message_tokens(msg: &LlmMessage) -> usize {
    match msg {
        LlmMessage::User { parts } => {
            8 + parts
                .iter()
                .map(|part| match part {
                    UserPart::Text(text) => estimate_tokens(text),
                    UserPart::ImageBase64 { .. } => 1_024,
                })
                .sum::<usize>()
        }
        LlmMessage::Assistant {
            reasoning,
            text,
            tool_calls,
        } => {
            12 + reasoning.as_deref().map_or(0, estimate_tokens)
                + estimate_tokens(text)
                + tool_calls
                    .iter()
                    .map(|tc| 16 + estimate_tokens(&tc.name) + estimate_tokens(&tc.arguments_json))
                    .sum::<usize>()
        }
        LlmMessage::ToolResult { content, .. } => 12 + estimate_tokens(content),
    }
}

/// Trims older conversation history when estimated tokens exceed context_window_limit.
pub fn trim_messages_to_budget(
    system_prompt: &str,
    messages: &mut Vec<LlmMessage>,
    context_window_limit: u32,
) {
    let budget = ((context_window_limit as usize) * 85) / 100;
    if budget == 0 {
        return;
    }
    let system_tokens = estimate_tokens(system_prompt) + 512;
    let total_tokens = |msgs: &[LlmMessage]| -> usize {
        system_tokens + msgs.iter().map(estimate_message_tokens).sum::<usize>()
    };
    if total_tokens(messages) <= budget {
        return;
    }

    let last_user_idx = messages
        .iter()
        .rposition(|msg| matches!(msg, LlmMessage::User { .. }))
        .unwrap_or(0);

    for msg in messages.iter_mut().take(last_user_idx) {
        if let LlmMessage::ToolResult { content, .. } = msg
            && content.chars().count() > 1_000
        {
            *content = truncate_tool_output(content, 800);
        }
    }
    if total_tokens(messages) <= budget {
        return;
    }

    while total_tokens(messages) > budget {
        let Some(current_last_user) = messages
            .iter()
            .rposition(|msg| matches!(msg, LlmMessage::User { .. }))
        else {
            break;
        };
        if current_last_user == 0 {
            break;
        }
        let next_turn_start = messages[1..=current_last_user]
            .iter()
            .position(|msg| matches!(msg, LlmMessage::User { .. }))
            .map(|offset| offset + 1)
            .unwrap_or(current_last_user);
        messages.drain(0..next_turn_start);
    }

    if total_tokens(messages) > budget {
        for msg in messages.iter_mut() {
            if let LlmMessage::ToolResult { content, .. } = msg
                && content.chars().count() > 4_000
            {
                *content = truncate_tool_output(content, 4_000);
            }
        }
    }
}
