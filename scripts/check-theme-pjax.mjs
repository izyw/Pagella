#!/usr/bin/env node
/*
 * 主题 PJAX URL 分类行为回归（无需浏览器，直接执行两内置主题的 pjaxUsable 逻辑）
 *
 * 背景：pjaxUsable() 曾用一条「路径带任意扩展名即跳过」的守卫，把
 * /{year}/{month}/{slug}.html 这类文章永久链接误判为静态资源，导致：
 *   - 页面不自动预取、悬停不预取；
 *   - 点击不走 fetch 换页，直接整页刷新（看起来像 PJAX/AJAX 完全失效）。
 *
 * 该脚本从每个主题的 theme.js（源码）与 theme.min.js（线上实际下发产物）
 * 中原样提取 pjaxUsable 函数与 PJAX_EXCLUDE 正则，执行同一组 URL 夹具；
 * 任一主题、任一产物分类错误都会以非零退出，供 scripts/e2e.sh 与 CI 调用。
 *
 * 用法：node scripts/check-theme-pjax.mjs [仓库根目录]
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(process.argv[2] || path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..'));
const THEMES = ['paper2', 'default'];
const ORIGIN = 'https://blog.example';

// [路径, 是否应交给 PJAX]
const FIXTURES = [
  ['/', true],
  ['/about/', true],
  ['/archives/', true],
  ['/page/2/', true],
  ['/2026/12/pagella/', true],
  ['/2026/12/pagella.html', true],
  ['/legacy/about.htm', true],
  ['/2026/12/NOTES.HTML', true],
  ['/notes/read.HTM', true],
  // 静态文件与明确排除的路由不得被 PJAX 接管
  ['/assets/themes/paper2/theme.min.js', false],
  ['/media/2026/12/photo.webp', false],
  ['/favicon.ico', false],
  ['/favicon.svg', false],
  ['/robots.txt', false],
  ['/sitemap.xml', false],
  ['/foo.xhtml', false],
  ['/feed/', false],
  ['/atom.xml', false],
  ['/sw.js', false],
  ['/manifest.webmanifest', false],
  ['/admin', false],
  ['/admin/posts', false],
  ['/comment/1', false],
  ['/search/', false],
  ['/search?q=abc', false],
  ['/notes/read.pdf', false],
];

function fail(msg) {
  throw new Error(msg);
}

// 从源码里提取具名函数（忽略行注释与字符串，按花括号配对）
function extractNamedFunction(src, name) {
  const re = new RegExp(`function\\s+${name}\\s*\\(`);
  const m = re.exec(src);
  if (!m) fail(`未找到函数 ${name}`);
  const start = m.index;
  let i = src.indexOf('{', start);
  if (i < 0) fail(`${name} 缺少函数体`);
  let depth = 0;
  let quote = null;
  let lineComment = false;
  let blockComment = false;
  for (; i < src.length; i++) {
    const ch = src[i];
    const nx = src[i + 1];
    if (lineComment) {
      if (ch === '\n') lineComment = false;
      continue;
    }
    if (blockComment) {
      if (ch === '*' && nx === '/') { blockComment = false; i++; }
      continue;
    }
    if (quote) {
      if (ch === '\\') { i++; continue; }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '/' && nx === '/') { lineComment = true; i++; continue; }
    if (ch === '/' && nx === '*') { blockComment = true; i++; continue; }
    if (ch === "'" || ch === '"' || ch === '`') { quote = ch; continue; }
    if (ch === '{') depth++;
    else if (ch === '}') {
      depth--;
      if (depth === 0) return src.slice(start, i + 1);
    }
  }
  fail(`${name} 函数体没有闭合`);
}

// 从压缩产物里按特征找 pjaxUsable（变量名已被压缩，不依赖具名）
function extractMinifiedGuard(src) {
  const re = /function\s+([A-Za-z_$][\w$]*)\s*\(([A-Za-z_$][\w$]*)\)\s*\{return!\(![^{}]*html\?\$\/i\.test[^{}]*\)\}/;
  const m = re.exec(src);
  if (!m) fail('压缩产物中未找到 pjaxUsable 的放行条件（是否忘了重压 theme.min.js？）');
  return { fnSrc: m[0], arg: m[2], index: m.index };
}

function readRegexLiteral(src, start) {
  if (src[start] !== '/') fail(`位置 ${start} 不是正则字面量`);
  let i = start + 1;
  let inClass = false;
  for (; i < src.length; i++) {
    const ch = src[i];
    if (ch === '\\') { i++; continue; }
    if (ch === '[') { inClass = true; continue; }
    if (ch === ']') { inClass = false; continue; }
    if (ch === '/' && !inClass) { i++; break; }
  }
  while (i < src.length && /[a-z]/i.test(src[i])) i++;
  return src.slice(start, i);
}

// 从源码/min 里取 PJAX_EXCLUDE 的变量名与正则字面量
function extractExclude(src, fnSrc, arg, fnIndex, variant) {
  let varName = 'PJAX_EXCLUDE';
  if (variant === 'min') {
    const re = new RegExp(`([A-Za-z_$][\\w$]*)\\.test\\(${arg}\\.pathname\\)`);
    const m = re.exec(fnSrc);
    if (!m) fail('无法从 pjaxUsable 中解析排除前缀正则变量');
    varName = m[1];
  }
  const assign = new RegExp(`(?:var\\s+|[,;]\\s*)${varName.replace(/\$/g, '\\$')}\\s*=\\s*`, 'g');
  let hit = null;
  for (let m; (m = assign.exec(src));) {
    if (m.index < fnIndex) hit = m;
    else break;
  }
  if (!hit) fail(`未找到 ${varName} 正则赋值`);
  const pos = hit.index + hit[0].length;
  if (src[pos] !== '/') fail(`${varName} 赋值不是正则字面量`);
  return { varName, regexSrc: readRegexLiteral(src, pos) };
}

function loadGuard(file, variant) {
  const src = fs.readFileSync(file, 'utf8');
  let fnSrc, arg, fnIndex;
  if (variant === 'source') {
    fnSrc = extractNamedFunction(src, 'pjaxUsable');
    fnIndex = src.indexOf(fnSrc);
    const m = /^function\s+pjaxUsable\s*\(\s*([A-Za-z_$][\w$]*)/.exec(fnSrc);
    arg = m ? m[1] : 'u';
  } else {
    const g = extractMinifiedGuard(src);
    fnSrc = g.fnSrc; arg = g.arg; fnIndex = g.index;
  }
  const { varName, regexSrc } = extractExclude(src, fnSrc, arg, fnIndex, variant);
  // eslint-disable-next-line no-new-func
  const guard = new Function('location', varName, `return (${fnSrc});`)({ origin: ORIGIN }, eval(regexSrc));
  if (typeof guard !== 'function') fail('pjaxUsable 提取结果不是函数');
  return guard;
}

function assertGuard(guard, label) {
  const errors = [];
  for (const [urlPath, expected] of FIXTURES) {
    const u = new URL(urlPath, ORIGIN);
    let actual;
    try { actual = !!guard(u); } catch (e) { errors.push(`${urlPath}: 抛错 ${e.message}`); continue; }
    if (actual !== expected) errors.push(`${urlPath}: 期望 ${expected}，实际 ${actual}`);
  }
  // 非页面对象 / 跨站链接
  if (guard(null) !== false) errors.push('null 输入应为 false');
  if (guard(new URL('https://other.example/post.html')) !== false) errors.push('跨站 URL 应为 false');
  if (errors.length) fail(`${label} 分类错误：\n  - ${errors.join('\n  - ')}`);
  return FIXTURES.length + 2;
}

let total = 0;
const details = [];
for (const theme of THEMES) {
  for (const [variant, file] of [
    ['source', path.join(ROOT, 'themes', theme, 'theme.js')],
    ['min', path.join(ROOT, 'themes', theme, 'theme.min.js')],
  ]) {
    if (!fs.existsSync(file)) fail(`缺少主题文件：${file}`);
    const guard = loadGuard(file, variant);
    const n = assertGuard(guard, `${theme}/${path.basename(file)}`);
    total += n;
    details.push(`${theme}/${path.basename(file)}=${n}`);
  }
  // 防止只改源码忘记重压：线上产物必须保留放行 .html/.htm 的条件
  const minSrc = fs.readFileSync(path.join(ROOT, 'themes', theme, 'theme.min.js'), 'utf8');
  if (!/html\?\$\/i\.test/.test(minSrc)) fail(`${theme}/theme.min.js 缺少 .html/.htm 放行条件（是否忘了重压？）`);
}
console.log(`PJAX URL 分类回归通过：${details.join('，')}（共 ${total} 项断言）`);
