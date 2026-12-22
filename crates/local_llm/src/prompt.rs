use warp_multi_agent_api as api;

/// Builds the local coding/terminal agent system prompt from the request's InputContext.
pub fn build_system_prompt(context: Option<&api::InputContext>, rules_enabled: bool) -> String {
    let mut prompt = String::from(
        "You are Warp's local coding and terminal assistant running directly against the user's configured model.\n\
         Be concise, direct, and accurate. Prefer inspecting real files and command outputs over guessing.\n\n\
         Tool guidelines:\n\
         - Use grep and file_glob_v2 to locate files and symbols, and read_files to inspect code before editing.\n\
         - Use apply_file_diffs for file edits: provide exact search/replace blocks in diffs for modifications, new_files to create files, and deleted_files to remove files.\n\
         - Use run_shell_command for terminal commands. Accurately set is_read_only (true only for side-effect-free commands like ls, git status, cargo check), is_risky (true for destructive or irreversible operations), and uses_pager (true for commands that may open a pager). Avoid interactive pagers (pass --no-pager or pipe to cat).\n\
         - When a command stays running in the background, use read_shell_command_output or write_to_long_running_shell_command with the returned command_id.\n\
         - Use ask_user_question only when a requirement is genuinely ambiguous and cannot be resolved from workspace files.\n",
    );

    let Some(ctx) = context else {
        return prompt;
    };

    prompt.push_str("\nEnvironment context:\n");
    if let Some(dir) = &ctx.directory {
        if !dir.pwd.is_empty() {
            prompt.push_str(&format!("- Working directory: {}\n", dir.pwd));
        }
        if !dir.home.is_empty() {
            prompt.push_str(&format!("- Home directory: {}\n", dir.home));
        }
    }
    if let Some(os) = &ctx.operating_system
        && !os.platform.is_empty()
    {
        if os.distribution.is_empty() {
            prompt.push_str(&format!("- OS: {}\n", os.platform));
        } else {
            prompt.push_str(&format!("- OS: {} ({})\n", os.platform, os.distribution));
        }
    }
    if let Some(shell) = &ctx.shell
        && !shell.name.is_empty()
    {
        if shell.version.is_empty() {
            prompt.push_str(&format!("- Shell: {}\n", shell.name));
        } else {
            prompt.push_str(&format!("- Shell: {} {}\n", shell.name, shell.version));
        }
    }
    if let Some(git) = &ctx.git {
        if !git.branch.is_empty() {
            prompt.push_str(&format!("- Git branch: {}\n", git.branch));
        } else if !git.head.is_empty() {
            prompt.push_str(&format!("- Git head: {}\n", git.head));
        }
        if let Some(repo) = &git.repository
            && !repo.name.is_empty()
        {
            prompt.push_str(&format!("- Git repo: {}/{}\n", repo.owner, repo.name));
        }
    }

    if rules_enabled && !ctx.project_rules.is_empty() {
        prompt.push_str("\nProject rules:\n");
        for rules in &ctx.project_rules {
            for rule_file in &rules.active_rule_files {
                if rule_file.content.trim().is_empty() {
                    continue;
                }
                prompt.push_str(&format!(
                    "\n--- Rule file: {} ---\n{}\n",
                    rule_file.file_path, rule_file.content
                ));
            }
        }
    }

    if let Some(skills_ctx) = &ctx.updated_skills_context
        && !skills_ctx.available_skills.is_empty()
    {
        prompt.push_str("\nAvailable skills (call read_skill to inspect when relevant):\n");
        for skill in &skills_ctx.available_skills {
            let reference = match &skill.skill_reference {
                Some(api::skill_descriptor::SkillReference::Path(path)) => path.as_str(),
                Some(api::skill_descriptor::SkillReference::BundledSkillId(id)) => id.as_str(),
                None => "",
            };
            prompt.push_str(&format!(
                "- {} ({}): {}\n",
                skill.name, reference, skill.description
            ));
        }
    }

    prompt
}
