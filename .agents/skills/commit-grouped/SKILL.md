---
name: commit-grouped
description: 智能的、基于项目配置的 git 分组提交助手。当需要将工作区变更按逻辑或模块拆分为多个规范化 commit 时触发。支持自定义 Scope 和依赖顺序，并持久化在项目中。不适用于单纯的单文件小修复。
tags: [git, commit, conventional-commit, code-management]
disable-model-invocation: true
---

# Commit Grouped (按逻辑分组提交)

你的任务是帮助用户分析当前的 git 变更，依据项目配置将其分组，并生成符合 Conventional Commit 规范的提交信息。

提交语言按命令参数 `lang`、项目配置 `.commit-grouped.json` 的 `lang`、默认 `zh` 的顺序确定；`zh` 使用中文，`en` 使用英文。

## 工作流 (Workflow)

1. **项目配置初始化**:
   - 检查项目根目录是否存在 `.commit-grouped.json`。
   - 如果不存在，请阅读工作区结构，向用户提议一套适合该项目的 `scopes` 划分和提交 `order`，并在用户确认后将配置写入 `.commit-grouped.json`（可参考本技能目录下的 [assets/default-config.json](assets/default-config.json)）。
2. **执行确定性分组脚本**:
   - 在目标仓库根目录运行本技能目录下的脚本 `scripts/plan-commits.js`（`node <skill-dir>/scripts/plan-commits.js`）。
   - 该脚本会读取配置，执行 `git status`，并返回结构化的分组与排序结果。
3. **意图理解与生成 Message**:
   - 针对脚本返回的每组文件，使用工具读取 `git diff <files>`，理解变更意图。
   - 结合 `references/expert_rules.md` 中的规范，为每个分组生成对应的 Commit Message。
4. **展示计划与确认**:
   - 向用户清晰地展示完整的提交流水线（分组、文件列表、Commit Message）。
   - **严格遵循** `references/anti_patterns.md`，等待用户确认。
5. **执行提交**:
   - 在用户明确批准后，按计划顺序依次执行 `git add <files>` 和 `git commit -m "..."`。
