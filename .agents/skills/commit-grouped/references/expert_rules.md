# Conventional Commit 专家规则

1. **类型 (Type)**:
   - `feat`: 新功能
   - `fix`: 修复 bug
   - `docs`: 文档更新
   - `style`: 代码格式调整（不影响功能）
   - `refactor`: 重构
   - `perf`: 性能优化
   - `test`: 测试相关
   - `chore`: 构建、配置、依赖等
2. **格式**: `<type>(<scope>): <description>`，其中 description 使用本次选择的 `lang` 语言。
3. **全局 Scope**: 对于不属于任何具体模块的全局更改（如配置文件），省略 `(<scope>)`，直接写 `<type>: <description>`。
4. **Lock 文件**: Lock 文件的提交必须固定为 `chore: update lock file`，且总是位于提交流水线的最后一步。
