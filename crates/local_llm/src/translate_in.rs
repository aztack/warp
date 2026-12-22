use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use serde_json::json;
use warp_multi_agent_api as api;

use crate::context::{MAX_TOOL_OUTPUT_CHARS, trim_messages_to_budget, truncate_tool_output};
use crate::prompt::build_system_prompt;
use crate::tools::ToolRegistry;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserPart {
    Text(String),
    ImageBase64 { media_type: String, data: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmToolCall {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmMessage {
    User {
        parts: Vec<UserPart>,
    },
    Assistant {
        reasoning: Option<String>,
        text: String,
        tool_calls: Vec<LlmToolCall>,
    },
    ToolResult {
        tool_call_id: String,
        content: String,
        is_error: bool,
    },
}

/// Complete protocol-neutral turn prepared from a `warp_multi_agent_api::Request`.
#[derive(Debug)]
pub struct PreparedTurn {
    pub system_prompt: String,
    pub messages: Vec<LlmMessage>,
    pub registry: ToolRegistry,
    pub active_task_id: String,
    pub is_new_task: bool,
    pub echoed_inputs: Vec<api::message::Message>,
    pub latest_user_prompt: String,
}

/// Extracts the latest plain-text user prompt from a request (used for local model router rules).
pub fn extract_latest_user_prompt(request: &api::Request) -> String {
    let Some(input) = &request.input else {
        return String::new();
    };
    match &input.r#type {
        Some(api::request::input::Type::UserInputs(user_inputs)) => user_inputs
            .inputs
            .iter()
            .rev()
            .find_map(|item| match &item.input {
                Some(api::request::input::user_inputs::user_input::Input::UserQuery(uq)) => {
                    Some(uq.query.clone())
                }
                Some(api::request::input::user_inputs::user_input::Input::CliAgentUserQuery(
                    cli,
                )) => cli.user_query.as_ref().map(|uq| uq.query.clone()),
                _ => None,
            })
            .unwrap_or_default(),
        Some(api::request::input::Type::QueryWithCannedResponse(q)) => q.query.clone(),
        Some(api::request::input::Type::AutoCodeDiffQuery(q)) => q.query.clone(),
        Some(api::request::input::Type::CreateNewProject(q)) => q.query.clone(),
        Some(api::request::input::Type::CloneRepository(q)) => q.url.clone(),
        Some(api::request::input::Type::InvokeSkill(s)) => s
            .user_query
            .as_ref()
            .map(|uq| uq.query.clone())
            .unwrap_or_default(),
        #[allow(deprecated)]
        Some(api::request::input::Type::UserQuery(uq)) => uq.query.clone(),
        _ => String::new(),
    }
}

/// Converts a Warp `Request` into a protocol-neutral turn ready for any LLM provider adapter.
pub fn prepare_turn(
    request: &api::Request,
    context_window_limit: u32,
    preserve_same_turn_reasoning: bool,
) -> PreparedTurn {
    let settings = request.settings.as_ref();
    let supported_tools = settings
        .map(|s| s.supported_tools.as_slice())
        .unwrap_or(&[]);
    let rules_enabled = settings.is_none_or(|s| s.rules_enabled);
    let registry = ToolRegistry::build(supported_tools, request.mcp_context.as_ref());

    let latest_input_context = request
        .input
        .as_ref()
        .and_then(|input| input.context.as_ref());
    let system_prompt = build_system_prompt(latest_input_context, rules_enabled);

    let tasks = request
        .task_context
        .as_ref()
        .map(|tc| tc.tasks.as_slice())
        .unwrap_or(&[]);
    let (active_task_id, is_new_task) = match tasks.last() {
        Some(task) if !task.id.is_empty() => (task.id.clone(), false),
        _ => (uuid::Uuid::new_v4().to_string(), true),
    };

    let mut messages = Vec::new();
    for task in tasks {
        append_task_messages(&task.messages, &mut messages);
    }

    let mut echoed_inputs = Vec::new();
    let latest_user_prompt = extract_latest_user_prompt(request);
    if let Some(input) = &request.input {
        append_request_input(input, &mut messages, &mut echoed_inputs);
    }

    normalize_reasoning_retention(&mut messages, preserve_same_turn_reasoning);
    trim_messages_to_budget(&system_prompt, &mut messages, context_window_limit);

    // Ensure at least one user message exists for strict providers.
    if messages.is_empty() {
        messages.push(LlmMessage::User {
            parts: vec![UserPart::Text("Continue.".to_owned())],
        });
    }

    PreparedTurn {
        system_prompt,
        messages,
        registry,
        active_task_id,
        is_new_task,
        echoed_inputs,
        latest_user_prompt,
    }
}

/// Keeps `reasoning` ONLY on assistant messages inside the latest active user turn when
/// `preserve_same_turn_reasoning` is enabled (required by DeepSeek Reasoner during tool loops),
/// and strips `reasoning` from all earlier completed turns to avoid context bloat.
fn normalize_reasoning_retention(messages: &mut [LlmMessage], preserve_same_turn_reasoning: bool) {
    let last_user_idx = messages
        .iter()
        .rposition(|msg| matches!(msg, LlmMessage::User { .. }));
    for (idx, msg) in messages.iter_mut().enumerate() {
        if let LlmMessage::Assistant { reasoning, .. } = msg {
            let in_active_turn = last_user_idx.is_some_and(|u_idx| idx > u_idx);
            if !(preserve_same_turn_reasoning && in_active_turn) {
                *reasoning = None;
            }
        }
    }
}

fn append_task_messages(task_messages: &[api::Message], out: &mut Vec<LlmMessage>) {
    let mut pending_reasoning: Option<String> = None;
    let mut pending_text = String::new();
    let mut pending_tools: Vec<LlmToolCall> = Vec::new();

    let flush_assistant = |reasoning: &mut Option<String>,
                           text: &mut String,
                           tools: &mut Vec<LlmToolCall>,
                           out: &mut Vec<LlmMessage>| {
        if reasoning.is_some() || !text.is_empty() || !tools.is_empty() {
            out.push(LlmMessage::Assistant {
                reasoning: reasoning.take(),
                text: std::mem::take(text),
                tool_calls: std::mem::take(tools),
            });
        }
    };

    for msg in task_messages {
        match &msg.message {
            Some(api::message::Message::UserQuery(uq)) => {
                flush_assistant(
                    &mut pending_reasoning,
                    &mut pending_text,
                    &mut pending_tools,
                    out,
                );
                let parts =
                    user_query_to_parts(&uq.query, &uq.referenced_attachments, uq.context.as_ref());
                if !parts.is_empty() {
                    out.push(LlmMessage::User { parts });
                }
            }
            Some(api::message::Message::AgentReasoning(r)) => {
                if !r.reasoning.is_empty() {
                    match &mut pending_reasoning {
                        Some(existing) => existing.push_str(&r.reasoning),
                        None => pending_reasoning = Some(r.reasoning.clone()),
                    }
                }
            }
            Some(api::message::Message::AgentOutput(o)) => {
                if !o.text.is_empty() {
                    if !pending_text.is_empty() {
                        pending_text.push('\n');
                    }
                    pending_text.push_str(&o.text);
                }
            }
            Some(api::message::Message::ToolCall(tc)) => {
                if let Some(call) = tool_call_proto_to_llm(tc) {
                    pending_tools.push(call);
                }
            }
            Some(api::message::Message::ToolCallResult(tcr)) => {
                flush_assistant(
                    &mut pending_reasoning,
                    &mut pending_text,
                    &mut pending_tools,
                    out,
                );
                let (content, is_error) = format_task_tool_result(tcr);
                out.push(LlmMessage::ToolResult {
                    tool_call_id: tcr.tool_call_id.clone(),
                    content: truncate_tool_output(&content, MAX_TOOL_OUTPUT_CHARS),
                    is_error,
                });
            }
            Some(api::message::Message::SystemQuery(sq)) => {
                flush_assistant(
                    &mut pending_reasoning,
                    &mut pending_text,
                    &mut pending_tools,
                    out,
                );
                if let Some(text) = format_system_query(sq) {
                    out.push(LlmMessage::User {
                        parts: vec![UserPart::Text(text)],
                    });
                }
            }
            Some(api::message::Message::InvokeSkill(skill)) => {
                flush_assistant(
                    &mut pending_reasoning,
                    &mut pending_text,
                    &mut pending_tools,
                    out,
                );
                if let Some(content) = skill.skill.as_ref().and_then(|s| s.content.as_ref()) {
                    out.push(LlmMessage::User {
                        parts: vec![UserPart::Text(format!(
                            "[Invoked skill {}]\n{}",
                            content.file_path, content.content
                        ))],
                    });
                }
            }
            _ => {}
        }
    }

    flush_assistant(
        &mut pending_reasoning,
        &mut pending_text,
        &mut pending_tools,
        out,
    );
}

fn append_request_input(
    input: &api::request::Input,
    out: &mut Vec<LlmMessage>,
    echoed: &mut Vec<api::message::Message>,
) {
    let ctx = input.context.as_ref();
    match &input.r#type {
        Some(api::request::input::Type::UserInputs(user_inputs)) => {
            for item in &user_inputs.inputs {
                match &item.input {
                    Some(api::request::input::user_inputs::user_input::Input::UserQuery(uq)) => {
                        let parts = user_query_to_parts(&uq.query, &uq.referenced_attachments, ctx);
                        if !parts.is_empty() {
                            out.push(LlmMessage::User { parts });
                        }
                        echoed.push(api::message::Message::UserQuery(api::message::UserQuery {
                            query: uq.query.clone(),
                            context: ctx.cloned(),
                            referenced_attachments: uq.referenced_attachments.clone(),
                            mode: uq.mode,
                            intended_agent: uq.intended_agent,
                            origin: uq.origin.clone(),
                            author: uq.author.clone(),
                            source_message: uq.source_message.clone(),
                        }));
                    }
                    Some(api::request::input::user_inputs::user_input::Input::ToolCallResult(
                        tcr,
                    )) => {
                        let (content, is_error) = format_input_tool_result(tcr);
                        out.push(LlmMessage::ToolResult {
                            tool_call_id: tcr.tool_call_id.clone(),
                            content: truncate_tool_output(&content, MAX_TOOL_OUTPUT_CHARS),
                            is_error,
                        });
                        echoed.push(api::message::Message::ToolCallResult(
                            convert_input_tool_result_to_message(tcr, ctx),
                        ));
                    }
                    Some(
                        api::request::input::user_inputs::user_input::Input::CliAgentUserQuery(cli),
                    ) => {
                        if let Some(uq) = &cli.user_query {
                            let mut parts =
                                user_query_to_parts(&uq.query, &uq.referenced_attachments, ctx);
                            if let Some(cmd) = &cli.running_command {
                                parts.push(UserPart::Text(format!(
                                    "[Running command: {}]",
                                    cmd.command
                                )));
                            }
                            out.push(LlmMessage::User { parts });
                            echoed.push(api::message::Message::UserQuery(
                                api::message::UserQuery {
                                    query: uq.query.clone(),
                                    context: ctx.cloned(),
                                    referenced_attachments: uq.referenced_attachments.clone(),
                                    mode: uq.mode,
                                    intended_agent: uq.intended_agent,
                                    origin: uq.origin.clone(),
                                    author: uq.author.clone(),
                                    source_message: uq.source_message.clone(),
                                },
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        Some(api::request::input::Type::QueryWithCannedResponse(q)) => {
            out.push(LlmMessage::User {
                parts: user_query_to_parts(&q.query, &Default::default(), ctx),
            });
            echoed.push(api::message::Message::UserQuery(api::message::UserQuery {
                query: q.query.clone(),
                context: ctx.cloned(),
                ..Default::default()
            }));
        }
        Some(api::request::input::Type::AutoCodeDiffQuery(q)) => {
            out.push(LlmMessage::User {
                parts: user_query_to_parts(&q.query, &Default::default(), ctx),
            });
        }
        Some(api::request::input::Type::InitProjectRules(_)) => {
            let prompt = "Inspect this repository and create or update AGENTS.md with concise build, test, and architecture rules.";
            out.push(LlmMessage::User {
                parts: vec![UserPart::Text(prompt.to_owned())],
            });
        }
        Some(api::request::input::Type::CreateNewProject(q)) => {
            out.push(LlmMessage::User {
                parts: vec![UserPart::Text(format!("Create a new project: {}", q.query))],
            });
        }
        Some(api::request::input::Type::CloneRepository(q)) => {
            out.push(LlmMessage::User {
                parts: vec![UserPart::Text(format!(
                    "Clone and inspect repository: {}",
                    q.url
                ))],
            });
        }
        Some(api::request::input::Type::SummarizeConversation(s)) => {
            let text = if s.prompt.trim().is_empty() {
                "Summarize the conversation so far concisely, preserving key decisions, edited files, and next steps.".to_owned()
            } else {
                format!("Summarize the conversation: {}", s.prompt)
            };
            out.push(LlmMessage::User {
                parts: vec![UserPart::Text(text)],
            });
        }
        Some(api::request::input::Type::InvokeSkill(invoke)) => {
            let mut text = String::new();
            if let Some(skill) = &invoke.skill
                && let Some(content) = &skill.content
            {
                text.push_str(&format!(
                    "[Skill: {}]\n{}\n\n",
                    content.file_path, content.content
                ));
            }
            if let Some(uq) = &invoke.user_query {
                text.push_str(&uq.query);
                echoed.push(api::message::Message::UserQuery(api::message::UserQuery {
                    query: uq.query.clone(),
                    context: ctx.cloned(),
                    referenced_attachments: uq.referenced_attachments.clone(),
                    ..Default::default()
                }));
            }
            if !text.trim().is_empty() {
                out.push(LlmMessage::User {
                    parts: vec![UserPart::Text(text)],
                });
            }
        }
        Some(api::request::input::Type::ResumeConversation(_)) => {
            out.push(LlmMessage::User {
                parts: vec![UserPart::Text(
                    "Please continue from where we left off.".to_owned(),
                )],
            });
        }
        #[allow(deprecated)]
        Some(api::request::input::Type::UserQuery(uq)) => {
            let parts = user_query_to_parts(&uq.query, &uq.referenced_attachments, ctx);
            if !parts.is_empty() {
                out.push(LlmMessage::User { parts });
            }
            echoed.push(api::message::Message::UserQuery(api::message::UserQuery {
                query: uq.query.clone(),
                context: ctx.cloned(),
                referenced_attachments: uq.referenced_attachments.clone(),
                ..Default::default()
            }));
        }
        #[allow(deprecated)]
        Some(api::request::input::Type::ToolCallResult(tcr)) => {
            let (content, is_error) = format_input_tool_result(tcr);
            out.push(LlmMessage::ToolResult {
                tool_call_id: tcr.tool_call_id.clone(),
                content: truncate_tool_output(&content, MAX_TOOL_OUTPUT_CHARS),
                is_error,
            });
            echoed.push(api::message::Message::ToolCallResult(
                convert_input_tool_result_to_message(tcr, ctx),
            ));
        }
        _ => {}
    }
}

fn user_query_to_parts(
    query: &str,
    attachments: &std::collections::HashMap<String, api::Attachment>,
    ctx: Option<&api::InputContext>,
) -> Vec<UserPart> {
    let mut parts = Vec::new();
    let mut text = query.to_owned();

    if !attachments.is_empty() {
        let mut keys: Vec<&String> = attachments.keys().collect();
        keys.sort();
        for key in keys {
            if let Some(att) = attachments.get(key)
                && let Some(desc) = format_attachment(key, att)
            {
                text.push_str("\n\n");
                text.push_str(&desc);
            }
        }
    }

    if let Some(ctx) = ctx {
        for file in &ctx.files {
            if let Some(fc) = &file.content {
                text.push_str(&format!(
                    "\n\n[Attached file: {}]\n{}",
                    fc.file_path,
                    truncate_tool_output(&fc.content, MAX_TOOL_OUTPUT_CHARS)
                ));
            }
        }
        for sel in &ctx.selected_text {
            if !sel.text.is_empty() {
                text.push_str(&format!("\n\n[Selected text]\n{}", sel.text));
            }
        }
        #[allow(deprecated)]
        for cmd in &ctx.executed_shell_commands {
            text.push_str(&format!(
                "\n\n[Recent shell command (exit {}): {}]\n{}",
                cmd.exit_code,
                cmd.command,
                truncate_tool_output(&cmd.output, 8_000)
            ));
        }
    }

    if !text.trim().is_empty() {
        parts.push(UserPart::Text(text));
    }

    if let Some(ctx) = ctx {
        for img in &ctx.images {
            if !img.data.is_empty() {
                let media_type = if img.mime_type.is_empty() {
                    "image/png".to_owned()
                } else {
                    img.mime_type.clone()
                };
                parts.push(UserPart::ImageBase64 {
                    media_type,
                    data: BASE64_STANDARD.encode(&img.data),
                });
            }
        }
    }

    parts
}

fn format_attachment(key: &str, att: &api::Attachment) -> Option<String> {
    match &att.value {
        Some(api::attachment::Value::PlainText(text)) => {
            Some(format!("[Attachment {key}]\n{text}"))
        }
        Some(api::attachment::Value::ExecutedShellCommand(cmd)) => Some(format!(
            "[Terminal command {key} (exit {}): {}]\n{}",
            cmd.exit_code,
            cmd.command,
            truncate_tool_output(&cmd.output, 16_000)
        )),
        Some(api::attachment::Value::RunningShellCommand(cmd)) => {
            let output = cmd
                .snapshot
                .as_ref()
                .map(|s| s.output.as_str())
                .unwrap_or_default();
            Some(format!(
                "[Running command {key}: {}]\n{}",
                cmd.command,
                truncate_tool_output(output, 16_000)
            ))
        }
        Some(api::attachment::Value::FilePathReference(file_ref)) => {
            Some(format!("[Referenced file {key}: {}]", file_ref.file_path))
        }
        Some(api::attachment::Value::DocumentContent(doc)) => Some(format!(
            "[Document {key}: {}]\n{}",
            doc.document_id, doc.content
        )),
        _ => None,
    }
}

fn format_system_query(sq: &api::message::SystemQuery) -> Option<String> {
    match &sq.r#type {
        Some(api::message::system_query::Type::AutoCodeDiff(d)) => Some(d.query.clone()),
        Some(api::message::system_query::Type::CreateNewProject(p)) => {
            Some(format!("Create project: {}", p.query))
        }
        Some(api::message::system_query::Type::CloneRepository(c)) => {
            Some(format!("Clone repository: {}", c.url))
        }
        Some(api::message::system_query::Type::SummarizeConversation(s)) => {
            Some(if s.prompt.is_empty() {
                "Summarize conversation.".to_owned()
            } else {
                s.prompt.clone()
            })
        }
        _ => None,
    }
}

fn tool_call_proto_to_llm(tc: &api::message::ToolCall) -> Option<LlmToolCall> {
    let (name, args) = match tc.tool.as_ref()? {
        api::message::tool_call::Tool::RunShellCommand(c) => (
            "run_shell_command".to_owned(),
            json!({
                "command": c.command,
                "is_read_only": c.is_read_only,
                "is_risky": c.is_risky,
                "uses_pager": c.uses_pager,
            }),
        ),
        api::message::tool_call::Tool::WriteToLongRunningShellCommand(w) => (
            "write_to_long_running_shell_command".to_owned(),
            json!({
                "command_id": w.command_id,
                "input": String::from_utf8_lossy(&w.input),
            }),
        ),
        api::message::tool_call::Tool::ReadShellCommandOutput(r) => (
            "read_shell_command_output".to_owned(),
            json!({ "command_id": r.command_id }),
        ),
        api::message::tool_call::Tool::ReadFiles(r) => (
            "read_files".to_owned(),
            json!({
                "files": r.files.iter().map(|f| json!({
                    "name": f.name,
                    "line_ranges": f.line_ranges.iter().map(|lr| json!({"start": lr.start, "end": lr.end})).collect::<Vec<_>>()
                })).collect::<Vec<_>>()
            }),
        ),
        api::message::tool_call::Tool::ApplyFileDiffs(a) => (
            "apply_file_diffs".to_owned(),
            json!({
                "summary": a.summary,
                "diffs": a.diffs.iter().map(|d| json!({"file_path": d.file_path, "search": d.search, "replace": d.replace})).collect::<Vec<_>>(),
                "new_files": a.new_files.iter().map(|f| json!({"file_path": f.file_path, "content": f.content, "allow_overwrite": f.allow_overwrite})).collect::<Vec<_>>(),
                "deleted_files": a.deleted_files.iter().map(|f| json!({"file_path": f.file_path})).collect::<Vec<_>>(),
            }),
        ),
        api::message::tool_call::Tool::Grep(g) => (
            "grep".to_owned(),
            json!({ "queries": g.queries, "path": g.path }),
        ),
        api::message::tool_call::Tool::FileGlobV2(g) => (
            "file_glob_v2".to_owned(),
            json!({ "patterns": g.patterns, "search_dir": g.search_dir }),
        ),
        api::message::tool_call::Tool::ReadMcpResource(r) => (
            "read_mcp_resource".to_owned(),
            json!({ "uri": r.uri, "server_id": r.server_id }),
        ),
        api::message::tool_call::Tool::CallMcpTool(c) => {
            let args_json = c
                .args
                .as_ref()
                .map(|s| {
                    serde_json::Value::Object(
                        s.fields
                            .iter()
                            .map(|(k, v)| (k.clone(), prost_value_to_json_simple(v)))
                            .collect(),
                    )
                })
                .unwrap_or_else(|| json!({}));
            (c.name.clone(), args_json)
        }
        api::message::tool_call::Tool::ReadSkill(s) => {
            ("read_skill".to_owned(), json!({ "name": s.name }))
        }
        api::message::tool_call::Tool::AskUserQuestion(q) => (
            "ask_user_question".to_owned(),
            json!({ "questions": q.questions.iter().map(|item| json!({"question_id": item.question_id, "question": item.question})).collect::<Vec<_>>() }),
        ),
        _ => return None,
    };

    Some(LlmToolCall {
        id: tc.tool_call_id.clone(),
        name,
        arguments_json: serde_json::to_string(&args).unwrap_or_else(|_| "{}".to_owned()),
    })
}

fn prost_value_to_json_simple(v: &prost_types::Value) -> serde_json::Value {
    match &v.kind {
        Some(prost_types::value::Kind::NullValue(_)) | None => serde_json::Value::Null,
        Some(prost_types::value::Kind::NumberValue(n)) => serde_json::Number::from_f64(*n)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        Some(prost_types::value::Kind::StringValue(s)) => serde_json::Value::String(s.clone()),
        Some(prost_types::value::Kind::BoolValue(b)) => serde_json::Value::Bool(*b),
        Some(prost_types::value::Kind::StructValue(s)) => serde_json::Value::Object(
            s.fields
                .iter()
                .map(|(k, v)| (k.clone(), prost_value_to_json_simple(v)))
                .collect(),
        ),
        Some(prost_types::value::Kind::ListValue(l)) => {
            serde_json::Value::Array(l.values.iter().map(prost_value_to_json_simple).collect())
        }
    }
}

fn format_shell_result(res: &api::RunShellCommandResult) -> (String, bool) {
    match &res.result {
        Some(api::run_shell_command_result::Result::CommandFinished(fin)) => (
            format!(
                "Command: {}\nExit code: {}\nOutput:\n{}",
                res.command, fin.exit_code, fin.output
            ),
            fin.exit_code != 0,
        ),
        Some(api::run_shell_command_result::Result::LongRunningCommandSnapshot(snap)) => (
            format!(
                "Command still running (command_id={}): {}\nSnapshot:\n{}",
                snap.command_id, res.command, snap.output
            ),
            false,
        ),
        Some(api::run_shell_command_result::Result::PermissionDenied(_)) => (
            format!("Command denied by permission policy: {}", res.command),
            true,
        ),
        Some(api::run_shell_command_result::Result::TerminalBusy(busy)) => (
            format!(
                "Terminal is busy with running command_id={}",
                busy.running_command_id
            ),
            true,
        ),
        None => {
            #[allow(deprecated)]
            let out = format!(
                "Command: {}\nExit code: {}\nOutput:\n{}",
                res.command, res.exit_code, res.output
            );
            (out, false)
        }
    }
}

fn format_read_files_result(res: &api::ReadFilesResult) -> (String, bool) {
    match &res.result {
        Some(api::read_files_result::Result::TextFilesSuccess(ok)) => {
            let mut out = String::new();
            for file in &ok.files {
                out.push_str(&format!("=== {} ===\n{}\n\n", file.file_path, file.content));
            }
            for fail in &ok.failed_reads {
                out.push_str(&format!("FAILED {}: {}\n", fail.path, fail.message));
            }
            (out, ok.files.is_empty() && !ok.failed_reads.is_empty())
        }
        Some(api::read_files_result::Result::AnyFilesSuccess(ok)) => {
            let mut out = String::new();
            for file in &ok.files {
                match &file.content {
                    Some(api::any_file_content::Content::TextContent(fc)) => {
                        out.push_str(&format!("=== {} ===\n{}\n\n", fc.file_path, fc.content));
                    }
                    Some(api::any_file_content::Content::BinaryContent(bc)) => {
                        out.push_str(&format!(
                            "=== {} (binary, {} bytes) ===\n\n",
                            bc.file_path,
                            bc.data.len()
                        ));
                    }
                    None => {}
                }
            }
            for fail in &ok.failed_reads {
                out.push_str(&format!("FAILED {}: {}\n", fail.path, fail.message));
            }
            (out, ok.files.is_empty() && !ok.failed_reads.is_empty())
        }
        Some(api::read_files_result::Result::Error(err)) => (err.message.clone(), true),
        None => ("Empty read_files result".to_owned(), true),
    }
}

fn format_apply_diffs_result(res: &api::ApplyFileDiffsResult) -> (String, bool) {
    match &res.result {
        Some(api::apply_file_diffs_result::Result::Success(ok)) => {
            let mut out = String::from("Applied file changes successfully:\n");
            for updated in &ok.updated_files_v2 {
                if let Some(file) = &updated.file {
                    let note = if updated.was_edited_by_user {
                        " (modified by user)"
                    } else {
                        ""
                    };
                    out.push_str(&format!("- Updated: {}{note}\n", file.file_path));
                }
            }
            for deleted in &ok.deleted_files {
                out.push_str(&format!("- Deleted: {}\n", deleted.file_path));
            }
            (out, false)
        }
        Some(api::apply_file_diffs_result::Result::Error(err)) => (err.message.clone(), true),
        None => ("Empty apply_file_diffs result".to_owned(), true),
    }
}

fn format_grep_result(res: &api::GrepResult) -> (String, bool) {
    match &res.result {
        Some(api::grep_result::Result::Success(ok)) => {
            if ok.matched_files.is_empty() {
                return ("No matches found.".to_owned(), false);
            }
            let mut out = String::new();
            for file in &ok.matched_files {
                let lines: Vec<String> = file
                    .matched_lines
                    .iter()
                    .map(|l| l.line_number.to_string())
                    .collect();
                out.push_str(&format!("{}: lines {}\n", file.file_path, lines.join(", ")));
            }
            (out, false)
        }
        Some(api::grep_result::Result::Error(err)) => (err.message.clone(), true),
        None => ("Empty grep result".to_owned(), true),
    }
}

fn format_glob_v2_result(res: &api::FileGlobV2Result) -> (String, bool) {
    match &res.result {
        Some(api::file_glob_v2_result::Result::Success(ok)) => {
            let mut out = if ok.matched_files.is_empty() {
                "No files matched.".to_owned()
            } else {
                ok.matched_files
                    .iter()
                    .map(|m| m.file_path.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if !ok.warnings.is_empty() {
                out.push_str(&format!("\nWarnings: {}", ok.warnings));
            }
            (out, false)
        }
        Some(api::file_glob_v2_result::Result::Error(err)) => (err.message.clone(), true),
        None => ("Empty file_glob_v2 result".to_owned(), true),
    }
}

fn format_call_mcp_result(res: &api::CallMcpToolResult) -> (String, bool) {
    match &res.result {
        Some(api::call_mcp_tool_result::Result::Success(ok)) => {
            let mut parts = Vec::new();
            for item in &ok.results {
                match &item.result {
                    Some(api::call_mcp_tool_result::success::result::Result::Text(t)) => {
                        parts.push(t.text.clone());
                    }
                    Some(api::call_mcp_tool_result::success::result::Result::Resource(r)) => {
                        parts.push(format_mcp_resource_content(r));
                    }
                    Some(api::call_mcp_tool_result::success::result::Result::Image(_)) => {
                        parts.push("[image output]".to_owned());
                    }
                    None => {}
                }
            }
            (parts.join("\n"), false)
        }
        Some(api::call_mcp_tool_result::Result::Error(err)) => (err.message.clone(), true),
        None => ("Empty MCP tool result".to_owned(), true),
    }
}

fn format_mcp_resource_content(content: &api::McpResourceContent) -> String {
    match &content.content_type {
        Some(api::mcp_resource_content::ContentType::Text(t)) => {
            format!("[Resource {}]\n{}", content.uri, t.content)
        }
        Some(api::mcp_resource_content::ContentType::Binary(b)) => {
            format!("[Binary resource {} ({} bytes)]", content.uri, b.data.len())
        }
        None => format!("[Resource {}]", content.uri),
    }
}

fn format_read_mcp_resource_result(res: &api::ReadMcpResourceResult) -> (String, bool) {
    match &res.result {
        Some(api::read_mcp_resource_result::Result::Success(ok)) => (
            ok.contents
                .iter()
                .map(format_mcp_resource_content)
                .collect::<Vec<_>>()
                .join("\n\n"),
            false,
        ),
        Some(api::read_mcp_resource_result::Result::Error(err)) => (err.message.clone(), true),
        None => ("Empty MCP resource result".to_owned(), true),
    }
}

fn format_read_skill_result(res: &api::ReadSkillResult) -> (String, bool) {
    match &res.result {
        Some(api::read_skill_result::Result::Success(ok)) => {
            if let Some(fc) = &ok.content {
                (format!("=== {} ===\n{}", fc.file_path, fc.content), false)
            } else {
                ("Skill read with empty content.".to_owned(), false)
            }
        }
        Some(api::read_skill_result::Result::Error(err)) => (err.message.clone(), true),
        None => ("Empty read_skill result".to_owned(), true),
    }
}

fn format_ask_user_result(res: &api::AskUserQuestionResult) -> (String, bool) {
    match &res.result {
        Some(api::ask_user_question_result::Result::Success(ok)) => {
            let mut lines = Vec::new();
            for item in &ok.answers {
                let ans = match &item.answer {
                    Some(api::ask_user_question_result::answer_item::Answer::MultipleChoice(
                        mc,
                    )) => {
                        let mut parts = mc.selected_options.clone();
                        if !mc.other_text.is_empty() {
                            parts.push(format!("Other: {}", mc.other_text));
                        }
                        parts.join(", ")
                    }
                    Some(api::ask_user_question_result::answer_item::Answer::Skipped(())) => {
                        "skipped".to_owned()
                    }
                    None => "no answer".to_owned(),
                };
                lines.push(format!("{}: {ans}", item.question_id));
            }
            (lines.join("\n"), false)
        }
        Some(api::ask_user_question_result::Result::Error(err)) => (err.message.clone(), true),
        None => ("No answer returned.".to_owned(), true),
    }
}

fn format_write_lrc_result(res: &api::WriteToLongRunningShellCommandResult) -> (String, bool) {
    match &res.result {
        Some(api::write_to_long_running_shell_command_result::Result::CommandFinished(fin)) => (
            format!("Exit code: {}\nOutput:\n{}", fin.exit_code, fin.output),
            fin.exit_code != 0,
        ),
        Some(
            api::write_to_long_running_shell_command_result::Result::LongRunningCommandSnapshot(
                snap,
            ),
        ) => (
            format!(
                "Command still running (command_id={}):\n{}",
                snap.command_id, snap.output
            ),
            false,
        ),
        Some(api::write_to_long_running_shell_command_result::Result::Error(_)) => {
            ("Command not found.".to_owned(), true)
        }
        None => ("Empty write result".to_owned(), true),
    }
}

fn format_read_shell_output_result(res: &api::ReadShellCommandOutputResult) -> (String, bool) {
    match &res.result {
        Some(api::read_shell_command_output_result::Result::CommandFinished(fin)) => (
            format!(
                "Command: {}\nExit code: {}\nOutput:\n{}",
                res.command, fin.exit_code, fin.output
            ),
            fin.exit_code != 0,
        ),
        Some(api::read_shell_command_output_result::Result::LongRunningCommandSnapshot(snap)) => (
            format!(
                "Command still running (command_id={}): {}\n{}",
                snap.command_id, res.command, snap.output
            ),
            false,
        ),
        Some(api::read_shell_command_output_result::Result::Error(_)) => {
            ("Command not found.".to_owned(), true)
        }
        None => ("Empty shell output result".to_owned(), true),
    }
}

fn format_task_tool_result(tcr: &api::message::ToolCallResult) -> (String, bool) {
    match &tcr.result {
        Some(api::message::tool_call_result::Result::RunShellCommand(r)) => format_shell_result(r),
        Some(api::message::tool_call_result::Result::ReadFiles(r)) => format_read_files_result(r),
        Some(api::message::tool_call_result::Result::ApplyFileDiffs(r)) => {
            format_apply_diffs_result(r)
        }
        Some(api::message::tool_call_result::Result::Grep(r)) => format_grep_result(r),
        Some(api::message::tool_call_result::Result::FileGlobV2(r)) => format_glob_v2_result(r),
        Some(api::message::tool_call_result::Result::CallMcpTool(r)) => format_call_mcp_result(r),
        Some(api::message::tool_call_result::Result::ReadMcpResource(r)) => {
            format_read_mcp_resource_result(r)
        }
        Some(api::message::tool_call_result::Result::ReadSkill(r)) => format_read_skill_result(r),
        Some(api::message::tool_call_result::Result::AskUserQuestion(r)) => {
            format_ask_user_result(r)
        }
        Some(api::message::tool_call_result::Result::WriteToLongRunningShellCommand(r)) => {
            format_write_lrc_result(r)
        }
        Some(api::message::tool_call_result::Result::ReadShellCommandOutput(r)) => {
            format_read_shell_output_result(r)
        }
        Some(api::message::tool_call_result::Result::Cancel(())) => {
            ("Tool call was cancelled by the user.".to_owned(), true)
        }
        Some(api::message::tool_call_result::Result::DeniedByHook(d)) => {
            (format!("Tool call denied by hook: {}", d.reason), true)
        }
        _ => ("Tool completed.".to_owned(), false),
    }
}

fn format_input_tool_result(tcr: &api::request::input::ToolCallResult) -> (String, bool) {
    match &tcr.result {
        Some(api::request::input::tool_call_result::Result::RunShellCommand(r)) => {
            format_shell_result(r)
        }
        Some(api::request::input::tool_call_result::Result::ReadFiles(r)) => {
            format_read_files_result(r)
        }
        Some(api::request::input::tool_call_result::Result::ApplyFileDiffs(r)) => {
            format_apply_diffs_result(r)
        }
        Some(api::request::input::tool_call_result::Result::Grep(r)) => format_grep_result(r),
        Some(api::request::input::tool_call_result::Result::FileGlobV2(r)) => {
            format_glob_v2_result(r)
        }
        Some(api::request::input::tool_call_result::Result::CallMcpTool(r)) => {
            format_call_mcp_result(r)
        }
        Some(api::request::input::tool_call_result::Result::ReadMcpResource(r)) => {
            format_read_mcp_resource_result(r)
        }
        Some(api::request::input::tool_call_result::Result::ReadSkill(r)) => {
            format_read_skill_result(r)
        }
        Some(api::request::input::tool_call_result::Result::AskUserQuestion(r)) => {
            format_ask_user_result(r)
        }
        Some(api::request::input::tool_call_result::Result::WriteToLongRunningShellCommand(r)) => {
            format_write_lrc_result(r)
        }
        Some(api::request::input::tool_call_result::Result::ReadShellCommandOutput(r)) => {
            format_read_shell_output_result(r)
        }
        Some(api::request::input::tool_call_result::Result::DeniedByHook(d)) => {
            (format!("Tool call denied by hook: {}", d.reason), true)
        }
        _ => ("Tool completed.".to_owned(), false),
    }
}

fn convert_input_tool_result_to_message(
    tcr: &api::request::input::ToolCallResult,
    ctx: Option<&api::InputContext>,
) -> api::message::ToolCallResult {
    use api::message::tool_call_result::Result as MsgRes;
    use api::request::input::tool_call_result::Result as InRes;

    let result = match &tcr.result {
        Some(InRes::RunShellCommand(r)) => Some(MsgRes::RunShellCommand(r.clone())),
        Some(InRes::ReadFiles(r)) => Some(MsgRes::ReadFiles(r.clone())),
        Some(InRes::SearchCodebase(r)) => Some(MsgRes::SearchCodebase(r.clone())),
        Some(InRes::ApplyFileDiffs(r)) => Some(MsgRes::ApplyFileDiffs(r.clone())),
        Some(InRes::Grep(r)) => Some(MsgRes::Grep(r.clone())),
        #[allow(deprecated)]
        Some(InRes::FileGlob(r)) => Some(MsgRes::FileGlob(r.clone())),
        Some(InRes::FileGlobV2(r)) => Some(MsgRes::FileGlobV2(r.clone())),
        Some(InRes::ReadMcpResource(r)) => Some(MsgRes::ReadMcpResource(r.clone())),
        Some(InRes::CallMcpTool(r)) => Some(MsgRes::CallMcpTool(r.clone())),
        Some(InRes::WriteToLongRunningShellCommand(r)) => {
            Some(MsgRes::WriteToLongRunningShellCommand(r.clone()))
        }
        Some(InRes::ReadShellCommandOutput(r)) => Some(MsgRes::ReadShellCommandOutput(r.clone())),
        Some(InRes::ReadSkill(r)) => Some(MsgRes::ReadSkill(r.clone())),
        Some(InRes::AskUserQuestion(r)) => Some(MsgRes::AskUserQuestion(r.clone())),
        Some(InRes::DeniedByHook(r)) => Some(MsgRes::DeniedByHook(r.clone())),
        _ => None,
    };

    api::message::ToolCallResult {
        tool_call_id: tcr.tool_call_id.clone(),
        context: ctx.cloned(),
        result,
    }
}
