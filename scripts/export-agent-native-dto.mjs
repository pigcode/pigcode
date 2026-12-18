#!/usr/bin/env node
'use strict';

import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(__dirname, '..');
const defaultOutPath = resolve(repoRoot, 'crates/pigcode-agent-napi/dto.d.ts');

function parseArgs(argv) {
  let check = false;
  let schemaPath = null;
  let outPath = defaultOutPath;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--check') {
      check = true;
    } else if (arg === '--schema') {
      schemaPath = argv[++i];
    } else if (arg === '-o' || arg === '--output') {
      outPath = resolve(argv[++i]);
    } else if (arg === '-h' || arg === '--help') {
      console.log('Usage: export-agent-native-dto.mjs [--check] [--schema <FILE>] [-o <FILE>]');
      process.exit(0);
    } else {
      console.error(`Unrecognized argument: ${arg}`);
      process.exit(2);
    }
  }
  return { check, schemaPath, outPath };
}

function loadSchema(schemaPath) {
  if (schemaPath) {
    return JSON.parse(readFileSync(resolve(schemaPath), 'utf8'));
  }
  const raw = execFileSync(
    'cargo',
    ['run', '--quiet', '-p', 'pigcode-agent-napi', '--bin', 'export_agent_napi_schema'],
    { cwd: repoRoot, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 },
  );
  return JSON.parse(raw);
}

const IDENT_RE = /^[A-Za-z_$][A-Za-z0-9_$]*$/;

function sanitizeTypeName(name) {
  return name.replace(/[^A-Za-z0-9_$]/g, '_');
}

function formatKey(key) {
  return IDENT_RE.test(key) ? key : JSON.stringify(key);
}

function formatJsDoc(description, indent = '') {
  if (!description || typeof description !== 'string') {
    return '';
  }
  const lines = description
    .trim()
    .split(/\r?\n/)
    .map((line) => `${indent} * ${line.replace(/\*\//g, '*\\/')}`);
  return `${indent}/**\n${lines.join('\n')}\n${indent} */\n`;
}

function renderObject(schema, indent) {
  const props = schema.properties ?? {};
  const required = new Set(schema.required ?? []);
  const entries = Object.entries(props);
  const additional = schema.additionalProperties;

  if (entries.length === 0) {
    if (additional && typeof additional === 'object') {
      return `Record<string, ${renderType(additional, indent)}>`;
    }
    if (additional === false) {
      return 'Record<string, never>';
    }
    return 'Record<string, unknown>';
  }

  const innerIndent = `${indent}  `;
  const lines = ['{'];
  for (const [key, propSchema] of entries) {
    const doc = formatJsDoc(propSchema?.description, innerIndent);
    const opt = required.has(key) ? '' : '?';
    const propType = renderType(propSchema, innerIndent);
    if (doc) {
      lines.push(doc.trimEnd());
    }
    lines.push(`${innerIndent}${formatKey(key)}${opt}: ${propType};`);
  }
  if (additional && typeof additional === 'object') {
    lines.push(`${innerIndent}[key: string]: ${renderType(additional, innerIndent)};`);
  }
  lines.push(`${indent}}`);
  return lines.join('\n');
}

function renderType(schema, indent = '') {
  if (schema === true || schema === null || schema === undefined) {
    return 'unknown';
  }
  if (schema === false) {
    return 'never';
  }
  if (typeof schema.$ref === 'string') {
    const prefix = '#/$defs/';
    const raw = schema.$ref.startsWith(prefix) ? schema.$ref.slice(prefix.length) : schema.$ref;
    const refName = sanitizeTypeName(decodeURIComponent(raw));
    // Draft 2020-12 permits sibling keywords (e.g. `properties` / `required` on internally tagged newtype variants).
    if (schema.properties || (schema.additionalProperties && typeof schema.additionalProperties === 'object')) {
      return `(${refName} & ${renderObject(schema, indent)})`;
    }
    return refName;
  }
  if (Object.prototype.hasOwnProperty.call(schema, 'const')) {
    return JSON.stringify(schema.const);
  }
  if (Array.isArray(schema.enum)) {
    return schema.enum.map((v) => JSON.stringify(v)).join(' | ') || 'never';
  }
  if (Array.isArray(schema.oneOf)) {
    return schema.oneOf.map((s) => renderType(s, indent)).join(' | ') || 'never';
  }
  if (Array.isArray(schema.anyOf)) {
    return schema.anyOf.map((s) => renderType(s, indent)).join(' | ') || 'never';
  }
  if (Array.isArray(schema.allOf)) {
    const parts = schema.allOf.map((s) => renderType(s, indent));
    if (parts.length === 1) {
      return parts[0];
    }
    return parts.map((p) => (p.includes(' | ') ? `(${p})` : p)).join(' & ');
  }
  if (Array.isArray(schema.type)) {
    const parts = [];
    for (const t of schema.type) {
      parts.push(renderType({ ...schema, type: t }, indent));
    }
    return parts.join(' | ');
  }
  switch (schema.type) {
    case 'string':
      return 'string';
    case 'number':
    case 'integer':
      return 'number';
    case 'boolean':
      return 'boolean';
    case 'null':
      return 'null';
    case 'array':
      if (Array.isArray(schema.prefixItems)) {
        const tuple = schema.prefixItems.map((s) => renderType(s, indent)).join(', ');
        return `[${tuple}]`;
      }
      if (schema.items) {
        const elem = renderType(schema.items, indent);
        return elem.includes(' | ') || elem.includes(' & ') || elem.includes('\n')
          ? `Array<${elem}>`
          : `${elem}[]`;
      }
      return 'unknown[]';
    case 'object':
      return renderObject(schema, indent);
    default:
      if (schema.properties || schema.additionalProperties) {
        return renderObject(schema, indent);
      }
      return 'unknown';
  }
}

function generateDts(rootSchema) {
  const defs = rootSchema.$defs ?? {};
  const names = Object.keys(defs).sort((a, b) => a.localeCompare(b));
  const chunks = [
    '// Auto-generated from Rust `schemars` definitions via `scripts/export-agent-native-dto.mjs`.',
    '// Do not edit by hand; run `node scripts/export-agent-native-dto.mjs` (or `pnpm run dto`) to regenerate.',
    '',
  ];

  for (const name of names) {
    const def = defs[name];
    const tsName = sanitizeTypeName(name);
    const doc = formatJsDoc(def?.description, '');
    const body = renderType(def, '');
    if (doc) {
      chunks.push(doc.trimEnd());
    }
    if (
      def &&
      def.type === 'object' &&
      !def.oneOf &&
      !def.anyOf &&
      !def.allOf &&
      body.startsWith('{')
    ) {
      chunks.push(`export interface ${tsName} ${body}`);
    } else {
      chunks.push(`export type ${tsName} = ${body};`);
    }
    chunks.push('');
  }

  return `${chunks.join('\n')}`;
}

const { check, schemaPath, outPath } = parseArgs(process.argv.slice(2));
const schema = loadSchema(schemaPath);
const rendered = generateDts(schema);

if (check) {
  if (!existsSync(outPath)) {
    console.error(`dto.d.ts missing at ${outPath}. Run \`node scripts/export-agent-native-dto.mjs\`.`);
    process.exit(1);
  }
  const existing = readFileSync(outPath, 'utf8');
  if (existing !== rendered) {
    console.error(`dto.d.ts drift detected at ${outPath}. Run \`node scripts/export-agent-native-dto.mjs\`.`);
    process.exit(1);
  }
  console.log('export-agent-native-dto: dto.d.ts is up to date.');
} else {
  writeFileSync(outPath, rendered, 'utf8');
  console.log(`export-agent-native-dto: wrote ${outPath} (${rendered.length} bytes).`);
}
