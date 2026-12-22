use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use warp_multi_agent_api as api;

/// Provider-neutral tool declaration sent to OpenAI/Anthropic/Responses APIs.
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone)]
struct McpToolBinding {
    server_id: String,
    original_name: String,
}

/// Local tool schema registry plus collision-safe reverse lookup for MCP tools.
#[derive(Debug, Default, Clone)]
pub struct ToolRegistry {
    specs: Vec<ToolSpec>,
    mcp_bindings: HashMap<String, McpToolBinding>,
}

impl ToolRegistry {
    pub fn build(supported_tools: &[i32], mcp_context: Option<&api::request::McpContext>) -> Self {
        let supported: HashSet<i32> = supported_tools.iter().copied().collect();
        let allows =
            |tool: api::ToolType| supported.is_empty() || supported.contains(&(tool as i32));

        let mut specs = Vec::new();
        let mut mcp_bindings = HashMap::new();

        if allows(api::ToolType::RunShellCommand) {
            specs.push(ToolSpec {
                name: "run_shell_command".to_owned(),
                description: "Execute a shell command in the user's terminal.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "Shell command to execute." },
                        "is_read_only": { "type": "boolean", "description": "True only if the command has no side effects." },
                        "is_risky": { "type": "boolean", "description": "True if the command is destructive or irreversible." },
                        "uses_pager": { "type": "boolean", "description": "True if the command may invoke a pager." },
                        "wait_until_complete": { "type": "boolean", "description": "Wait for command completion before returning. Defaults to true." }
                    },
                    "required": ["command"]
                }),
            });
        }

        if allows(api::ToolType::WriteToLongRunningShellCommand) {
            specs.push(ToolSpec {
                name: "write_to_long_running_shell_command".to_owned(),
                description: "Send input to a currently running interactive shell command.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "command_id": { "type": "string", "description": "Running command ID from snapshot." },
                        "input": { "type": "string", "description": "Text or control bytes to write." },
                        "mode": { "type": "string", "enum": ["line", "raw", "block"], "description": "Write mode (default: line)." }
                    },
                    "required": ["command_id", "input"]
                }),
            });
        }

        if allows(api::ToolType::ReadShellCommandOutput) {
            specs.push(ToolSpec {
                name: "read_shell_command_output".to_owned(),
                description: "Read current or final output from a running shell command.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "command_id": { "type": "string", "description": "Running command ID." },
                        "delay_seconds": { "type": "integer", "description": "Optional wait delay in seconds before snapshotting." },
                        "on_completion": { "type": "boolean", "description": "Wait until the command finishes." }
                    },
                    "required": ["command_id"]
                }),
            });
        }

        if allows(api::ToolType::ReadFiles) {
            specs.push(ToolSpec {
                name: "read_files".to_owned(),
                description: "Read one or more local files, optionally restricted to 1-indexed line ranges.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "files": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "name": { "type": "string", "description": "Absolute or workspace-relative file path." },
                                    "line_ranges": {
                                        "type": "array",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "start": { "type": "integer", "minimum": 1 },
                                                "end": { "type": "integer", "minimum": 1 }
                                            },
                                            "required": ["start", "end"]
                                        }
                                    }
                                },
                                "required": ["name"]
                            }
                        }
                    },
                    "required": ["files"]
                }),
            });
        }

        if allows(api::ToolType::ApplyFileDiffs) {
            specs.push(ToolSpec {
                name: "apply_file_diffs".to_owned(),
                description: "Create, modify, or delete local files. Prefer exact search/replace blocks in diffs.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "summary": { "type": "string", "description": "Short description of the file changes." },
                        "diffs": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "file_path": { "type": "string" },
                                    "search": { "type": "string", "description": "Exact existing snippet to replace." },
                                    "replace": { "type": "string", "description": "Replacement snippet." }
                                },
                                "required": ["file_path", "search", "replace"]
                            }
                        },
                        "new_files": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "file_path": { "type": "string" },
                                    "content": { "type": "string" },
                                    "allow_overwrite": { "type": "boolean" }
                                },
                                "required": ["file_path", "content"]
                            }
                        },
                        "deleted_files": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "file_path": { "type": "string" }
                                },
                                "required": ["file_path"]
                            }
                        }
                    },
                    "required": ["summary"]
                }),
            });
        }

        if allows(api::ToolType::Grep) {
            specs.push(ToolSpec {
                name: "grep".to_owned(),
                description: "Search file contents with ripgrep patterns in a directory or file.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "queries": { "type": "array", "items": { "type": "string" }, "description": "Regex or literal search queries." },
                        "path": { "type": "string", "description": "Relative or absolute directory/file path to search." }
                    },
                    "required": ["queries", "path"]
                }),
            });
        }

        if allows(api::ToolType::FileGlobV2) {
            specs.push(ToolSpec {
                name: "file_glob_v2".to_owned(),
                description: "Find file paths matching glob patterns.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "patterns": { "type": "array", "items": { "type": "string" } },
                        "search_dir": { "type": "string", "description": "Directory to search in." },
                        "max_matches": { "type": "integer" },
                        "max_depth": { "type": "integer" },
                        "min_depth": { "type": "integer" }
                    },
                    "required": ["patterns"]
                }),
            });
        }

        if allows(api::ToolType::ReadSkill) {
            specs.push(ToolSpec {
                name: "read_skill".to_owned(),
                description: "Read the contents of an available local skill by path or bundled ID."
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "skill_path": { "type": "string" },
                        "bundled_skill_id": { "type": "string" }
                    },
                    "required": ["name"]
                }),
            });
        }

        if allows(api::ToolType::AskUserQuestion) {
            specs.push(ToolSpec {
                name: "ask_user_question".to_owned(),
                description: "Ask the user structured multiple-choice clarifying questions."
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "questions": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "question_id": { "type": "string" },
                                    "question": { "type": "string" },
                                    "options": { "type": "array", "items": { "type": "string" } },
                                    "is_multiselect": { "type": "boolean" },
                                    "supports_other": { "type": "boolean" }
                                },
                                "required": ["question", "options"]
                            }
                        }
                    },
                    "required": ["questions"]
                }),
            });
        }

        if let Some(mcp) = mcp_context {
            #[allow(deprecated)]
            let mut has_resources = !mcp.resources.is_empty();
            if allows(api::ToolType::CallMcpTool) {
                let mut used_names: HashSet<String> =
                    specs.iter().map(|spec| spec.name.clone()).collect();
                for server in &mcp.servers {
                    if !server.resources.is_empty() {
                        has_resources = true;
                    }
                    for tool in &server.tools {
                        let base_name = format!(
                            "mcp__{}__{}",
                            sanitize_tool_segment(&server.name),
                            sanitize_tool_segment(&tool.name),
                        );
                        let tool_name = make_unique_tool_name(base_name, &mut used_names);
                        let schema = tool
                            .input_schema
                            .as_ref()
                            .map(prost_struct_to_json)
                            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                        let description = if tool.description.is_empty() {
                            format!("MCP tool {} from server {}", tool.name, server.name)
                        } else {
                            format!("[MCP: {}] {}", server.name, tool.description)
                        };
                        mcp_bindings.insert(
                            tool_name.clone(),
                            McpToolBinding {
                                server_id: server.id.clone(),
                                original_name: tool.name.clone(),
                            },
                        );
                        specs.push(ToolSpec {
                            name: tool_name,
                            description,
                            input_schema: schema,
                        });
                    }
                }
            }
            if has_resources && allows(api::ToolType::ReadMcpResource) {
                specs.push(ToolSpec {
                    name: "read_mcp_resource".to_owned(),
                    description: "Read a resource exposed by an active MCP server.".to_owned(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "uri": { "type": "string" },
                            "server_id": { "type": "string" }
                        },
                        "required": ["uri"]
                    }),
                });
            }
        }

        Self {
            specs,
            mcp_bindings,
        }
    }

    pub fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    /// Parses a model-emitted tool call JSON payload into Warp's proto `ToolCall`.
    pub fn parse_tool_call(
        &self,
        tool_call_id: String,
        name: &str,
        raw_args: &str,
    ) -> Result<api::message::ToolCall, String> {
        let args = parse_tolerant_json_object(raw_args)
            .map_err(|err| format!("Invalid JSON arguments for tool '{name}': {err}"))?;

        if let Some(binding) = self.mcp_bindings.get(name) {
            return Ok(api::message::ToolCall {
                tool_call_id,
                tool: Some(api::message::tool_call::Tool::CallMcpTool(
                    api::message::tool_call::CallMcpTool {
                        name: binding.original_name.clone(),
                        args: Some(json_to_prost_struct(&args)),
                        server_id: binding.server_id.clone(),
                        server_identity: None,
                    },
                )),
            });
        }

        let tool = match name {
            "run_shell_command" => {
                let command = req_str(&args, "command", name)?;
                let wait_until_complete = args
                    .get("wait_until_complete")
                    .and_then(Value::as_bool)
                    .map(api::message::tool_call::run_shell_command::WaitUntilCompleteValue::WaitUntilComplete);
                api::message::tool_call::Tool::RunShellCommand(
                    api::message::tool_call::RunShellCommand {
                        command,
                        is_read_only: opt_bool(&args, "is_read_only"),
                        uses_pager: opt_bool(&args, "uses_pager"),
                        citations: Vec::new(),
                        is_risky: opt_bool(&args, "is_risky"),
                        wait_until_complete_value: wait_until_complete,
                        risk_category: 0,
                    },
                )
            }
            "write_to_long_running_shell_command" => {
                let command_id = req_str(&args, "command_id", name)?;
                let input = req_str(&args, "input", name)?.into_bytes();
                let mode = match args.get("mode").and_then(Value::as_str).unwrap_or("line") {
                    "raw" => api::message::tool_call::write_to_long_running_shell_command::mode::Mode::Raw(()),
                    "block" => api::message::tool_call::write_to_long_running_shell_command::mode::Mode::Block(()),
                    _ => api::message::tool_call::write_to_long_running_shell_command::mode::Mode::Line(()),
                };
                api::message::tool_call::Tool::WriteToLongRunningShellCommand(
                    api::message::tool_call::WriteToLongRunningShellCommand {
                        input,
                        mode: Some(
                            api::message::tool_call::write_to_long_running_shell_command::Mode {
                                mode: Some(mode),
                            },
                        ),
                        command_id,
                    },
                )
            }
            "read_shell_command_output" => {
                let command_id = req_str(&args, "command_id", name)?;
                let delay = if opt_bool(&args, "on_completion") {
                    Some(
                        api::message::tool_call::read_shell_command_output::Delay::OnCompletion(()),
                    )
                } else {
                    args.get("delay_seconds")
                        .and_then(Value::as_i64)
                        .map(|secs| {
                            api::message::tool_call::read_shell_command_output::Delay::Duration(
                                prost_types::Duration {
                                    seconds: secs.max(0),
                                    nanos: 0,
                                },
                            )
                        })
                };
                api::message::tool_call::Tool::ReadShellCommandOutput(
                    api::message::tool_call::ReadShellCommandOutput { command_id, delay },
                )
            }
            "read_files" => {
                let files_arr = args
                    .get("files")
                    .and_then(Value::as_array)
                    .ok_or_else(|| "read_files requires a 'files' array".to_owned())?;
                let mut files = Vec::with_capacity(files_arr.len());
                for item in files_arr {
                    let file_name = item
                        .get("name")
                        .or_else(|| item.get("path"))
                        .or_else(|| item.get("file_path"))
                        .and_then(Value::as_str)
                        .ok_or_else(|| "read_files entry missing 'name'".to_owned())?
                        .to_owned();
                    let line_ranges = item
                        .get("line_ranges")
                        .and_then(Value::as_array)
                        .map(|ranges| {
                            ranges
                                .iter()
                                .filter_map(|range| {
                                    let start = range.get("start").and_then(Value::as_u64)? as u32;
                                    let end = range.get("end").and_then(Value::as_u64)? as u32;
                                    Some(api::FileContentLineRange { start, end })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    files.push(api::message::tool_call::read_files::File {
                        name: file_name,
                        line_ranges,
                    });
                }
                api::message::tool_call::Tool::ReadFiles(api::message::tool_call::ReadFiles {
                    files,
                })
            }
            "apply_file_diffs" => {
                let summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("Apply file changes")
                    .to_owned();
                let diffs = args
                    .get("diffs")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| {
                                Some(api::message::tool_call::apply_file_diffs::FileDiff {
                                    file_path: item.get("file_path")?.as_str()?.to_owned(),
                                    search: item.get("search")?.as_str()?.to_owned(),
                                    replace: item.get("replace")?.as_str()?.to_owned(),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let new_files = args
                    .get("new_files")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| {
                                Some(api::message::tool_call::apply_file_diffs::NewFile {
                                    file_path: item.get("file_path")?.as_str()?.to_owned(),
                                    content: item.get("content")?.as_str()?.to_owned(),
                                    allow_overwrite: item
                                        .get("allow_overwrite")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let deleted_files = args
                    .get("deleted_files")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| {
                                let path = item
                                    .as_str()
                                    .or_else(|| item.get("file_path").and_then(Value::as_str))?;
                                Some(api::message::tool_call::apply_file_diffs::DeleteFile {
                                    file_path: path.to_owned(),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if diffs.is_empty() && new_files.is_empty() && deleted_files.is_empty() {
                    return Err(
                        "apply_file_diffs requires at least one entry in diffs, new_files, or deleted_files"
                            .to_owned(),
                    );
                }
                api::message::tool_call::Tool::ApplyFileDiffs(
                    api::message::tool_call::ApplyFileDiffs {
                        summary,
                        diffs,
                        new_files,
                        deleted_files,
                        v4a_updates: Vec::new(),
                    },
                )
            }
            "grep" => {
                let queries = args
                    .get("queries")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .or_else(|| {
                        args.get("query")
                            .and_then(Value::as_str)
                            .map(|q| vec![q.to_owned()])
                    })
                    .unwrap_or_default();
                if queries.is_empty() {
                    return Err("grep requires at least one query".to_owned());
                }
                let path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or(".")
                    .to_owned();
                api::message::tool_call::Tool::Grep(api::message::tool_call::Grep { queries, path })
            }
            "file_glob_v2" | "file_glob" => {
                let patterns = args
                    .get("patterns")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if patterns.is_empty() {
                    return Err("file_glob_v2 requires at least one pattern".to_owned());
                }
                api::message::tool_call::Tool::FileGlobV2(api::message::tool_call::FileGlobV2 {
                    patterns,
                    search_dir: args
                        .get("search_dir")
                        .or_else(|| args.get("path"))
                        .and_then(Value::as_str)
                        .unwrap_or(".")
                        .to_owned(),
                    max_matches: args.get("max_matches").and_then(Value::as_i64).unwrap_or(0)
                        as i32,
                    max_depth: args.get("max_depth").and_then(Value::as_i64).unwrap_or(0) as i32,
                    min_depth: args.get("min_depth").and_then(Value::as_i64).unwrap_or(0) as i32,
                })
            }
            "read_mcp_resource" => {
                let uri = req_str(&args, "uri", name)?;
                let server_id = args
                    .get("server_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                api::message::tool_call::Tool::ReadMcpResource(
                    api::message::tool_call::ReadMcpResource {
                        uri,
                        server_id,
                        server_identity: None,
                    },
                )
            }
            "read_skill" => {
                let skill_name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let skill_reference = args
                    .get("skill_path")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|p| {
                        api::message::tool_call::read_skill::SkillReference::SkillPath(p.to_owned())
                    })
                    .or_else(|| {
                        args.get("bundled_skill_id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(|id| {
                                api::message::tool_call::read_skill::SkillReference::BundledSkillId(
                                    id.to_owned(),
                                )
                            })
                    });
                api::message::tool_call::Tool::ReadSkill(api::message::tool_call::ReadSkill {
                    skill_reference,
                    name: skill_name,
                })
            }
            "ask_user_question" => {
                let questions_arr = args
                    .get("questions")
                    .and_then(Value::as_array)
                    .ok_or_else(|| "ask_user_question requires a 'questions' array".to_owned())?;
                let mut questions = Vec::with_capacity(questions_arr.len());
                for (idx, q) in questions_arr.iter().enumerate() {
                    let question_id = q
                        .get("question_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("q_{idx}"));
                    let question = q
                        .get("question")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "ask_user_question item missing 'question'".to_owned())?
                        .to_owned();
                    let options = q
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|opts| {
                            opts.iter()
                                .filter_map(|opt| {
                                    opt.as_str()
                                        .or_else(|| opt.get("label").and_then(Value::as_str))
                                        .map(|label| api::ask_user_question::Option {
                                            label: label.to_owned(),
                                        })
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    questions.push(api::ask_user_question::Question {
                        question_id,
                        question,
                        question_type: Some(
                            api::ask_user_question::question::QuestionType::MultipleChoice(
                                api::ask_user_question::MultipleChoice {
                                    options,
                                    recommended_option_index: 0,
                                    is_multiselect: q
                                        .get("is_multiselect")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                    supports_other: q
                                        .get("supports_other")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(true),
                                },
                            ),
                        ),
                    });
                }
                api::message::tool_call::Tool::AskUserQuestion(api::AskUserQuestion { questions })
            }
            other => return Err(format!("Unsupported local tool '{other}'")),
        };

        Ok(api::message::ToolCall {
            tool_call_id,
            tool: Some(tool),
        })
    }
}

fn req_str(args: &Value, key: &str, tool_name: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("Tool '{tool_name}' missing string field '{key}'"))
}

fn opt_bool(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn sanitize_tool_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "tool".to_owned()
    } else {
        trimmed.chars().take(28).collect()
    }
}

fn make_unique_tool_name(base: String, used: &mut HashSet<String>) -> String {
    let truncated: String = base.chars().take(60).collect();
    if used.insert(truncated.clone()) {
        return truncated;
    }
    for n in 2..1000 {
        let candidate = format!("{}_{n}", truncated.chars().take(55).collect::<String>());
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    format!("mcp_{}", uuid::Uuid::new_v4().simple())
}

fn parse_tolerant_json_object(raw: &str) -> Result<Value, serde_json::Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return Ok(val);
    }
    // Tolerate models that accidentally wrap JSON arguments in Markdown code fences.
    let unfenced = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    serde_json::from_str::<Value>(unfenced)
}

fn prost_struct_to_json(s: &prost_types::Struct) -> Value {
    let map = s
        .fields
        .iter()
        .map(|(k, v)| (k.clone(), prost_value_to_json(v)))
        .collect();
    Value::Object(map)
}

fn prost_value_to_json(v: &prost_types::Value) -> Value {
    match &v.kind {
        Some(prost_types::value::Kind::NullValue(_)) | None => Value::Null,
        Some(prost_types::value::Kind::NumberValue(n)) => serde_json::Number::from_f64(*n)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        Some(prost_types::value::Kind::StringValue(s)) => Value::String(s.clone()),
        Some(prost_types::value::Kind::BoolValue(b)) => Value::Bool(*b),
        Some(prost_types::value::Kind::StructValue(s)) => prost_struct_to_json(s),
        Some(prost_types::value::Kind::ListValue(l)) => {
            Value::Array(l.values.iter().map(prost_value_to_json).collect())
        }
    }
}

fn json_to_prost_struct(value: &Value) -> prost_types::Struct {
    match value {
        Value::Object(map) => prost_types::Struct {
            fields: map
                .iter()
                .map(|(k, v)| (k.clone(), json_to_prost_value(v)))
                .collect(),
        },
        _ => prost_types::Struct::default(),
    }
}

fn json_to_prost_value(value: &Value) -> prost_types::Value {
    let kind = match value {
        Value::Null => prost_types::value::Kind::NullValue(0),
        Value::Bool(b) => prost_types::value::Kind::BoolValue(*b),
        Value::Number(n) => prost_types::value::Kind::NumberValue(n.as_f64().unwrap_or(0.0)),
        Value::String(s) => prost_types::value::Kind::StringValue(s.clone()),
        Value::Array(arr) => prost_types::value::Kind::ListValue(prost_types::ListValue {
            values: arr.iter().map(json_to_prost_value).collect(),
        }),
        Value::Object(_) => prost_types::value::Kind::StructValue(json_to_prost_struct(value)),
    };
    prost_types::Value { kind: Some(kind) }
}
