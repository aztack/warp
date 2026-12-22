#!/usr/bin/env node
// @ts-nocheck
import fs from 'node:fs';
import path from 'node:path';
import { execSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const PROJECT_CONFIG_PATH = path.join(process.cwd(), '.commit-grouped.json');
const DEFAULT_CONFIG_PATH = fileURLToPath(new URL('../assets/default-config.json', import.meta.url));

// 1. 读取项目配置或回退到默认配置
let config;
if (fs.existsSync(PROJECT_CONFIG_PATH)) {
  config = JSON.parse(fs.readFileSync(PROJECT_CONFIG_PATH, 'utf-8'));
} else {
  config = JSON.parse(fs.readFileSync(DEFAULT_CONFIG_PATH, 'utf-8'));
}

// 2. 获取变更文件
let statusOutput = '';
try {
  statusOutput = execSync('git status --porcelain -uall').toString();
} catch (e) {
  console.error('Failed to run git status');
  process.exit(1);
}

const files = statusOutput
  .split('\n')
  .map((line) => line.trimEnd())
  .filter((line) => line.trim().length > 0)
  .map((line) => line.substring(3).trim())
  .filter((f) => !f.endsWith('.bootstrap.ts')); // 过滤特定文件

// 3. 动态逻辑分组
const groups = {};
config.scopes.forEach((scope) => {
  groups[scope.name] = [];
});
groups['global'] = [];
groups['lock'] = [];
groups['docs'] = [];

files.forEach((file) => {
  // 固定逻辑匹配
  if (file.match(/package-lock\.json|yarn\.lock|pnpm-lock\.yaml/)) {
    groups['lock'].push(file);
    return;
  }
  // 基于配置的正则/路径匹配优先于 docs 兜底，避免已声明 scope 的 markdown 被拆散。
  let matched = false;
  for (const scope of config.scopes) {
    if (scope.patterns.some((p) => file.includes(p.replace(/\*/g, '')))) {
      groups[scope.name].push(file);
      matched = true;
      break;
    }
  }
  if (!matched) {
    if (file.match(/\.md$/) || file.startsWith('docs/')) {
      groups['docs'].push(file);
      return;
    }
    groups['global'].push(file);
  }
});

// 4. 按配置要求排序并输出 JSON 供大模型读取
const result = [];
config.order.forEach((scopeName) => {
  if (groups[scopeName] && groups[scopeName].length > 0) {
    result.push({ scope: scopeName, files: groups[scopeName] });
  }
});

console.log(JSON.stringify(result, null, 2));
