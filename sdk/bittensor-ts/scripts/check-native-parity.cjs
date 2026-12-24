#!/usr/bin/env node
'use strict'

const fs = require('node:fs')
const path = require('node:path')
const { pathToFileURL } = require('node:url')
let ts = null
try { ts = require('typescript') } catch {}
const { goldenOpaqueMetadataHex, instantiateWasmBindings } = require('./browser-smoke-lib.cjs')

const root = path.resolve(__dirname, '..')
const sdkRoot = path.resolve(root, '..')
const repoRoot = path.resolve(sdkRoot, '..')
const coreRustRoot = path.join(sdkRoot, 'bittensor-core', 'src')
const nativeRustRoot = path.join(root, 'native', 'src')
const wasmRustRoot = path.join(sdkRoot, 'bittensor-core-wasm', 'src')
const nativeGeneratedPath = path.join(root, 'native.generated.d.ts')
const nativeDocumentedPath = path.join(root, 'src', 'native.ts')
const browserPath = path.join(root, 'src', 'browser.ts')
const wasmGeneratedPath = path.join(root, 'dist', 'wasm', 'bittensor_core_wasm.d.ts')

function repoRelative(filePath) {
  return path.relative(repoRoot, filePath)
}

function parse(filePath, hint) {
  if (!ts) {
    throw new Error('typescript package is required to run check-native-parity.cjs; run npm ci in sdk/bittensor-ts first')
  }
  if (!fs.existsSync(filePath)) {
    throw new Error(`missing ${repoRelative(filePath)}; ${hint}`)
  }
  return ts.createSourceFile(
    filePath,
    fs.readFileSync(filePath, 'utf8'),
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TS,
  )
}

function hasModifier(node, kind) {
  return node.modifiers?.some((modifier) => modifier.kind === kind) ?? false
}

function memberName(member) {
  const name = member.name
  if (name == null) return null
  if (ts.isIdentifier(name) || ts.isStringLiteral(name) || ts.isNumericLiteral(name)) {
    return name.text
  }
  return null
}

function declarationNames(statement) {
  if (!ts.isVariableStatement(statement)) return []
  const names = []
  for (const declaration of statement.declarationList.declarations) {
    if (ts.isIdentifier(declaration.name)) names.push(declaration.name.text)
  }
  return names
}

function interfaceMembers(source) {
  const interfaces = new Map()
  for (const statement of source.statements) {
    if (!ts.isInterfaceDeclaration(statement)) continue
    interfaces.set(
      statement.name.text,
      new Set(statement.members.map(memberName).filter((name) => name != null)),
    )
  }
  return interfaces
}

function exportedSurface(source, options = {}) {
  const values = new Set()
  const classes = new Map()
  const ignoredClassMembers = options.ignoredClassMembers ?? new Set()
  const publicOnly = options.publicOnly ?? false

  for (const statement of source.statements) {
    if (!hasModifier(statement, ts.SyntaxKind.ExportKeyword)) continue
    if (ts.isFunctionDeclaration(statement) && statement.name != null) {
      values.add(statement.name.text)
    } else if (ts.isClassDeclaration(statement) && statement.name != null) {
      const className = statement.name.text
      values.add(className)
      const instance = new Set()
      const statics = new Set()
      for (const member of statement.members) {
        if (ts.isConstructorDeclaration(member)) continue
        if (
          publicOnly &&
          (hasModifier(member, ts.SyntaxKind.PrivateKeyword) ||
            hasModifier(member, ts.SyntaxKind.ProtectedKeyword))
        ) {
          continue
        }
        const name = memberName(member)
        if (name == null || ignoredClassMembers.has(name)) continue
        if (hasModifier(member, ts.SyntaxKind.StaticKeyword)) statics.add(name)
        else instance.add(name)
      }
      classes.set(className, { instance, statics })
    } else if (ts.isEnumDeclaration(statement)) {
      values.add(statement.name.text)
    } else {
      for (const name of declarationNames(statement)) values.add(name)
    }
  }

  return { values, classes }
}

function readRustFiles(directory) {
  if (!fs.existsSync(directory)) throw new Error(`missing ${repoRelative(directory)}`)
  const out = []
  for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
    const item = path.join(directory, entry.name)
    if (entry.isDirectory()) out.push(...readRustFiles(item))
    else if (entry.isFile() && entry.name.endsWith('.rs')) out.push(item)
  }
  return out.sort()
}

function snakeToCamel(name) {
  return name.replace(/_([a-zA-Z0-9])/g, (_, value) => value.toUpperCase())
}

function jsNameFrom(attrs, rustName, mode) {
  for (const attr of attrs) {
    const match = attr.match(/\bjs_name\s*=\s*(?:"([^"]+)"|([A-Za-z0-9_]+))/)
    if (match != null) return match[1] ?? match[2]
  }
  return mode === 'napi' ? snakeToCamel(rustName) : rustName
}

function hasAttrFlag(attrs, flag) {
  return attrs.some((attr) => new RegExp(`\\b${flag}\\b`).test(attr))
}

function hasBindingAttr(attrs, mode) {
  return attrs.some((attr) => attr.startsWith(mode))
}

function ensureClass(surface, className) {
  surface.values.add(className)
  let members = surface.classes.get(className)
  if (members == null) {
    members = { instance: new Set(), statics: new Set() }
    surface.classes.set(className, members)
  }
  return members
}

function rustBindingSurface(directory, mode) {
  const surface = { values: new Set(), classes: new Map() }
  for (const filePath of readRustFiles(directory)) {
    const source = fs.readFileSync(filePath, 'utf8')
    parseRustBindingSource(source, mode, surface)
  }
  return surface
}

// L4 + L13: strip Rust line/nested-block comments (and optionally blank string/raw-string/char
// literals) while preserving newlines so brace tracking, attribute parsing, and `pub fn` scans
// never mis-parse braces, `//` inside string literals, or `#[cfg(test)]` modules.
function stripRustCommentsAndStrings(source, { blankStrings = true } = {}) {
  let out = ''
  let i = 0
  while (i < source.length) {
    const ch = source[i]
    const next = source[i + 1]
    if (ch === '/' && next === '/') {
      i += 2
      while (i < source.length && source[i] !== '\n') i += 1
      continue
    }
    if (ch === '/' && next === '*') {
      let depth = 1
      i += 2
      while (i < source.length && depth > 0) {
        if (source[i] === '/' && source[i + 1] === '*') { depth += 1; i += 2; continue }
        if (source[i] === '*' && source[i + 1] === '/') { depth -= 1; i += 2; continue }
        if (source[i] === '\n') out += '\n'
        i += 1
      }
      continue
    }
    if ((ch === 'r' || (ch === 'b' && next === 'r')) && (source[i + (ch === 'b' ? 2 : 1)] === '#' || source[i + (ch === 'b' ? 2 : 1)] === '"')) {
      const start = i
      let j = i + (ch === 'b' ? 2 : 1)
      let hashes = 0
      while (source[j] === '#') { hashes += 1; j += 1 }
      if (source[j] === '"') {
        j += 1
        const closing = '"' + '#'.repeat(hashes)
        while (j < source.length && !source.startsWith(closing, j)) {
          if (blankStrings && source[j] === '\n') out += '\n'
          j += 1
        }
        const end = Math.min(source.length, j + closing.length)
        out += blankStrings ? '""' : source.slice(start, end)
        i = end
        continue
      }
    }
    if (ch === '"') {
      const start = i
      i += 1
      while (i < source.length) {
        const c = source[i]
        i += 1
        if (c === '\\' && i < source.length) { if (blankStrings && source[i] === '\n') out += '\n'; i += 1; continue }
        if (blankStrings && c === '\n') out += '\n'
        if (c === '"') break
      }
      out += blankStrings ? '""' : source.slice(start, i)
      continue
    }
    // L-2: handle char and byte-char literals (`'{'`, `'\''`, `'\\'`, `'\x7f'`, `'\u{10FFFF}'`, `b'\''`)
    // without confusing Rust lifetimes (`'a`, `'static`).
    if (ch === "'" || (ch === 'b' && next === "'" && (i === 0 || !/[A-Za-z0-9_]/.test(source[i - 1])))) {
      const isByte = ch === 'b'
      const q = isByte ? i + 1 : i
      const c1 = source[q + 1]
      let endQuote = -1
      if (c1 === '\\') {
        const esc = source[q + 2]
        if ((esc === 'n' || esc === 'r' || esc === 't' || esc === '\\' || esc === '0' || esc === "'" || esc === '"') && source[q + 3] === "'") {
          endQuote = q + 3
        } else if (esc === 'x') {
          const m = /^\\x[0-9a-fA-F]{2}'/.exec(source.slice(q + 1, q + 6))
          if (m) endQuote = q + m[0].length
        } else if (!isByte && esc === 'u' && source[q + 3] === '{') {
          const m = /^\\u\{[0-9a-fA-F_]{1,12}\}'/.exec(source.slice(q + 1, q + 20))
          if (m) endQuote = q + m[0].length
        }
      } else if (c1 && c1 !== "'" && c1 !== '\\' && c1 !== '\n' && c1 !== '\r') {
        const cp = source.codePointAt(q + 1)
        const charLen = cp > 0xffff ? 2 : 1
        if ((!isByte || cp <= 0x7f) && source[q + 1 + charLen] === "'") {
          endQuote = q + 1 + charLen
        }
      }
      if (endQuote > q) {
        out += blankStrings ? (isByte ? "b' '" : "' '") : source.slice(i, endQuote + 1)
        i = endQuote + 1
        continue
      }
    }
    out += ch
    i += 1
  }
  return out
}

// L-11: Evaluate Rust `cfg(...)` boolean predicates in Kleene 3-valued logic under
// `test = false` (all other predicates UNKNOWN) so `#[cfg(test)]` and `#[cfg(all(test, ...))]`
// are skipped while `#[cfg(not(test))]`, `#[cfg(any(test, feature = "..."))]`, and
// `#[cfg(feature = "test")]` are never misclassified as test-only production modules.
const CFG_TRUE = 1
const CFG_FALSE = 0
const CFG_UNKNOWN = -1

function isCfgTestOnly(attr) {
  const match = /^cfg\s*\(([\s\S]*)\)$/.exec(String(attr ?? '').trim())
  if (!match) return false
  const body = match[1]
  const tokens = []
  let i = 0
  while (i < body.length) {
    const ch = body[i]
    if (/\s/.test(ch)) { i += 1; continue }
    if (ch === '(' || ch === ')' || ch === ',' || ch === '=') {
      tokens.push({ type: ch, value: ch })
      i += 1
      continue
    }
    if (ch === '"') {
      let j = i + 1
      while (j < body.length) {
        if (body[j] === '\\') { j += 2; continue }
        if (body[j] === '"') { j += 1; break }
        j += 1
      }
      tokens.push({ type: 'str', value: body.slice(i, j) })
      i = j
      continue
    }
    if (/[A-Za-z0-9_:]/.test(ch)) {
      let j = i + 1
      while (j < body.length && /[A-Za-z0-9_:]/.test(body[j])) j += 1
      tokens.push({ type: 'ident', value: body.slice(i, j) })
      i = j
      continue
    }
    return false
  }
  let pos = 0
  function parsePred() {
    if (pos >= tokens.length || tokens[pos].type !== 'ident') return null
    const ident = tokens[pos].value
    pos += 1
    if (pos < tokens.length && tokens[pos].type === '=') {
      pos += 1
      if (pos >= tokens.length || (tokens[pos].type !== 'str' && tokens[pos].type !== 'ident')) return null
      pos += 1
      return CFG_UNKNOWN
    }
    if (pos < tokens.length && tokens[pos].type === '(') {
      pos += 1
      const args = []
      while (pos < tokens.length && tokens[pos].type !== ')') {
        const arg = parsePred()
        if (arg === null) return null
        args.push(arg)
        if (pos < tokens.length && tokens[pos].type === ',') {
          pos += 1
        } else {
          break
        }
      }
      if (pos >= tokens.length || tokens[pos].type !== ')') return null
      pos += 1
      if (ident === 'not') {
        if (args.length !== 1) return null
        if (args[0] === CFG_TRUE) return CFG_FALSE
        if (args[0] === CFG_FALSE) return CFG_TRUE
        return CFG_UNKNOWN
      }
      if (ident === 'all') {
        if (args.includes(CFG_FALSE)) return CFG_FALSE
        if (args.every((v) => v === CFG_TRUE)) return CFG_TRUE
        return CFG_UNKNOWN
      }
      if (ident === 'any') {
        if (args.includes(CFG_TRUE)) return CFG_TRUE
        if (args.every((v) => v === CFG_FALSE)) return CFG_FALSE
        return CFG_UNKNOWN
      }
      return CFG_UNKNOWN
    }
    return ident === 'test' ? CFG_FALSE : CFG_UNKNOWN
  }
  const value = parsePred()
  if (value === null || pos !== tokens.length) return false
  return value === CFG_FALSE
}

// L4 + L-2: shared Rust line walker handling multi-attribute lines, inline `#[...] item`,
// `#[cfg(test)] pub/pub(...) mod`, standalone `#[cfg(test)] fn/struct/enum/impl/use/const`,
// and brace-on-next-line items across binding and core source scans.
function consumeRustAttrText(text, startIdx, initialDepth) {
  let depth = initialDepth
  let i = startIdx
  while (i < text.length) {
    const ch = text[i]
    if (ch === '"') {
      i += 1
      while (i < text.length) {
        if (text[i] === '\\') { i += 2; continue }
        if (text[i] === '"') { i += 1; break }
        i += 1
      }
      continue
    }
    if (ch === '[') depth += 1
    else if (ch === ']') {
      depth -= 1
      if (depth === 0) return { closed: true, endIdx: i + 1, depth: 0 }
    }
    i += 1
  }
  return { closed: false, endIdx: text.length, depth }
}

const RUST_ITEM_HEAD_RE = /^(?:pub(?:\s*\([^)]*\))?\s+)?(?:default\s+)?(?:unsafe\s+)?(?:async\s+)?(?:const\s+)?(?:extern(?:\s+"[^"]*")?\s+)?(?:mod|fn|struct|enum|union|trait|impl|type|const|static|use|macro_rules!)\b/

function walkRustNonTestSource(source, onLine) {
  const cleanLines = stripRustCommentsAndStrings(source, { blankStrings: true }).split(/\r?\n/)
  const rawNoCommentLines = stripRustCommentsAndStrings(source, { blankStrings: false }).split(/\r?\n/)
  const stack = []
  let pendingAttrs = []
  let pendingCfgTest = false
  let pendingTestBody = false
  let deferredFrame = null
  let attrBuffer = null
  let attrDepth = 0

  for (let lineIndex = 0; lineIndex < cleanLines.length; lineIndex += 1) {
    let cleanRest = cleanLines[lineIndex]
    let rawRest = rawNoCommentLines[lineIndex] ?? ''

    // Continue an open multi-line outer attribute `#[...]`.
    if (attrBuffer !== null) {
      const res = consumeRustAttrText(rawRest, 0, attrDepth)
      attrBuffer += ' ' + rawRest.slice(0, res.endIdx).trim()
      attrDepth = res.depth
      if (!res.closed) {
        continue
      }
      const full = attrBuffer.replace(/^#\[/, '').replace(/\]\s*$/, '').trim()
      pendingAttrs.push(full)
      if (isCfgTestOnly(full)) pendingCfgTest = true
      attrBuffer = null
      rawRest = rawRest.slice(res.endIdx)
      const cleanRes = consumeRustAttrText(cleanRest, 0, 1)
      cleanRest = cleanRes.closed ? cleanRest.slice(cleanRes.endIdx) : ''
    }

    // Consume zero or more leading `#[...]` outer attributes on this line, preserving any
    // trailing item declaration on the same line (e.g. `#[cfg(test)] #[allow(dead_code)] pub fn f() {}`).
    while (true) {
      const leadRaw = rawRest.trimStart()
      const leadClean = cleanRest.trimStart()
      if (!leadClean.startsWith('#[')) break
      const rawRes = consumeRustAttrText(leadRaw, 1, 0)
      const cleanRes = consumeRustAttrText(leadClean, 1, 0)
      if (!rawRes.closed) {
        attrBuffer = leadRaw
        attrDepth = rawRes.depth
        rawRest = ''
        cleanRest = ''
        break
      }
      const attr = leadRaw.slice(2, rawRes.endIdx - 1).trim()
      pendingAttrs.push(attr)
      if (isCfgTestOnly(attr)) pendingCfgTest = true
      rawRest = leadRaw.slice(rawRes.endIdx)
      cleanRest = cleanRes.closed ? leadClean.slice(cleanRes.endIdx) : ''
    }

    if (attrBuffer !== null) continue

    const line = cleanRest.trim()
    if (line.length === 0) continue

    // Inside an active `#[cfg(test)]` block/module/function/impl.
    if (stack.some((frame) => frame.kind === 'test-item')) {
      updateRustStack(cleanRest, stack)
      pendingAttrs = []
      pendingCfgTest = false
      deferredFrame = null
      continue
    }

    // Waiting for `{` or `;` of a multi-line `#[cfg(test)]` item header (e.g. brace on next line).
    if (pendingTestBody) {
      if (cleanRest.includes('{')) {
        updateRustStack(cleanRest, stack, { kind: 'test-item' })
        pendingTestBody = false
      } else if (cleanRest.includes(';')) {
        pendingTestBody = false
      }
      pendingAttrs = []
      pendingCfgTest = false
      deferredFrame = null
      continue
    }

    // Start skipping ANY `#[cfg(test)]` item (`mod`, `pub mod`, `pub(crate) mod`, `fn`, `struct`, `impl`, `use`, etc.).
    if (pendingCfgTest && RUST_ITEM_HEAD_RE.test(line)) {
      pendingCfgTest = false
      pendingAttrs = []
      deferredFrame = null
      if (cleanRest.includes('{')) {
        updateRustStack(cleanRest, stack, { kind: 'test-item' })
      } else if (!cleanRest.includes(';')) {
        pendingTestBody = true
      }
      continue
    }

    const pendingFrame = onLine({ cleanLines, lineIndex, cleanLine: cleanRest, line, stack, pendingAttrs }) ?? null
    if (!line.startsWith('#')) {
      pendingAttrs = []
      pendingCfgTest = false
    }
    if (pendingFrame != null) {
      if (cleanRest.includes('{')) {
        updateRustStack(cleanRest, stack, pendingFrame)
        deferredFrame = null
      } else if (!cleanRest.includes(';')) {
        deferredFrame = pendingFrame
        updateRustStack(cleanRest, stack)
      }
    } else if (deferredFrame != null && cleanRest.includes('{')) {
      updateRustStack(cleanRest, stack, deferredFrame)
      deferredFrame = null
    } else {
      if (cleanRest.includes(';')) deferredFrame = null
      updateRustStack(cleanRest, stack)
    }
  }
}

function parseRustBindingSource(source, mode, surface) {
  walkRustNonTestSource(source, ({ cleanLines, lineIndex, line, stack, pendingAttrs }) => {
    const modeAttrs = pendingAttrs.filter((a) => a.startsWith(mode))
    let pendingImpl = null

    const implStart = line.match(/^impl(?:<[^>]*>)?\s+([A-Za-z0-9_]+)/)
    if (implStart != null && !line.includes(';')) {
      pendingImpl = {
        kind: 'impl',
        name: implStart[1],
        binding: hasBindingAttr(modeAttrs, mode),
      }
    }

    const classMatch = line.match(/^pub\s+(?:struct|enum)\s+([A-Za-z0-9_]+)/)
    if (classMatch != null && hasBindingAttr(modeAttrs, mode) && !hasAttrFlag(modeAttrs, 'object')) {
      if (line.startsWith('pub enum ')) surface.values.add(classMatch[1])
      else ensureClass(surface, classMatch[1])
    }

    const functionMatch = line.match(/^pub\s+(?:async\s+)?fn\s+([A-Za-z0-9_]+)/)
    const implInfo = currentRustImpl(stack)
    const hasFunctionBinding =
      hasBindingAttr(modeAttrs, mode) || (mode === 'wasm_bindgen' && implInfo?.binding)
    if (functionMatch != null && hasFunctionBinding && !hasAttrFlag(modeAttrs, 'constructor')) {
      const rustName = functionMatch[1]
      const name = jsNameFrom(modeAttrs, rustName, mode)
      if (implInfo == null) {
        surface.values.add(name)
      } else {
        const classMembers = ensureClass(surface, implInfo.name)
        const signature = rustFunctionSignature(cleanLines, lineIndex)
        const isStatic = hasAttrFlag(modeAttrs, 'factory') || !/\bself\b/.test(signature)
        ;(isStatic ? classMembers.statics : classMembers.instance).add(name)
      }
    }

    return pendingImpl
  })
}

function currentRustImpl(stack) {
  for (let index = stack.length - 1; index >= 0; index -= 1) {
    if (stack[index].kind === 'impl') return stack[index]
  }
  return null
}

function updateRustStack(cleanLine, stack, pendingFrame = null) {
  for (const char of cleanLine) {
    if (char === '{') {
      if (pendingFrame != null) stack.push(pendingFrame)
      else stack.push({ kind: 'block' })
      pendingFrame = null
    } else if (char === '}') {
      stack.pop()
    }
  }
}

function rustFunctionSignature(lines, startIndex) {
  const parts = []
  for (let index = startIndex; index < lines.length; index += 1) {
    const line = lines[index]
    parts.push(line)
    if (line.includes(')')) break
  }
  const text = parts.join('\n')
  const start = text.indexOf('(')
  const end = text.indexOf(')', Math.max(0, start))
  return start >= 0 && end >= 0 ? text.slice(start + 1, end) : ''
}

function sorted(values) {
  return [...values].sort()
}

function compareSet(label, actual, expected, actualLabel, expectedLabel) {
  const missing = sorted([...expected].filter((name) => !actual.has(name)))
  const stale = sorted([...actual].filter((name) => !expected.has(name)))
  if (missing.length === 0 && stale.length === 0) return []
  const lines = [`${label} differs:`]
  if (missing.length > 0) lines.push(`  missing from ${actualLabel}: ${missing.join(', ')}`)
  if (stale.length > 0) lines.push(`  not in ${expectedLabel}: ${stale.join(', ')}`)
  return lines
}

function compareSurface(label, actual, expected, actualLabel = 'binding', expectedLabel = 'expected surface') {
  const failures = compareSet(
    `${label} top-level exports`,
    actual.values,
    expected.values,
    actualLabel,
    expectedLabel,
  )

  for (const [className, expectedMembers] of expected.classes) {
    const actualMembers = actual.classes.get(className)
    if (actualMembers == null) {
      failures.push(`${label} is missing class ${className}`)
      continue
    }
    failures.push(
      ...compareSet(
        `${label}.${className} instance members`,
        actualMembers.instance,
        expectedMembers.instance,
        actualLabel,
        expectedLabel,
      ),
      ...compareSet(
        `${label}.${className} static members`,
        actualMembers.statics,
        expectedMembers.statics,
        actualLabel,
        expectedLabel,
      ),
    )
  }

  return failures
}

function compareClassInterfaces(
  label,
  interfaces,
  expected,
  mapping,
  expectedLabel = 'Rust annotations',
) {
  const failures = []
  for (const [className, expectedMembers] of expected.classes) {
    const interfaceNames = mapping[className]
    if (interfaceNames == null) {
      failures.push(`${label} has no interface mapping for ${className}`)
      continue
    }

    const instance = interfaces.get(interfaceNames.instance)
    if (instance == null) {
      failures.push(`${label} is missing interface ${interfaceNames.instance} for ${className}`)
    } else {
      failures.push(
        ...compareSet(
          `${label}.${className} instance members`,
          instance,
          expectedMembers.instance,
          'interface',
          expectedLabel,
        ),
      )
    }

    if (interfaceNames.statics == null && expectedMembers.statics.size > 0) {
      failures.push(`${label} has no static interface mapping for ${className}`)
    } else if (interfaceNames.statics != null) {
      const statics = interfaces.get(interfaceNames.statics)
      if (statics == null) {
        failures.push(`${label} is missing interface ${interfaceNames.statics} for ${className} statics`)
        continue
      }
      failures.push(
        ...compareSet(
          `${label}.${className} static members`,
          statics,
          expectedMembers.statics,
          'interface',
          expectedLabel,
        ),
      )
    }
  }
  return failures
}

function cloneSurface(surface) {
  return {
    values: new Set(surface.values),
    classes: new Map(
      [...surface.classes].map(([className, members]) => [
        className,
        {
          instance: new Set(members.instance),
          statics: new Set(members.statics),
        },
      ]),
    ),
  }
}

function allowlistedSurface(values, classes = {}) {
  return {
    values: new Set(values),
    classes: new Map(
      Object.entries(classes).map(([className, members]) => {
        const instance = new Set(members.instance ?? [])
        const statics = new Set(members.statics ?? [])
        return [className, { instance, statics }]
      }),
    ),
  }
}

function flattenSurface(surface) {
  const out = new Set(surface.values)
  for (const members of surface.classes.values()) {
    for (const name of members.instance) out.add(name)
    for (const name of members.statics) out.add(name)
  }
  return out
}

function rustCorePublicFunctions(directory) {
  const items = []
  for (const filePath of readRustFiles(directory)) {
    const relative = path.relative(directory, filePath).replace(/\\/g, '/')
    walkRustNonTestSource(fs.readFileSync(filePath, 'utf8'), ({ cleanLine }) => {
      const match = cleanLine.match(/^\s*pub\s+(?:async\s+)?fn\s+([A-Za-z0-9_]+)/)
      if (match) {
        items.push({
          key: `${relative}#${match[1]}`,
          file: relative,
          rustName: match[1],
          jsName: snakeToCamel(match[1]),
        })
      }
    })
  }
  return items
}

const coreCoveragePrivateFiles = new Set([
  // Private implementation modules; their public helpers are not crate-public API.
  'keys/base58.rs',
  'keys/encrypted_json.rs',
  'signers/hid.rs',
  // Fixture vectors are test support, not SDK API.
  'timelock/epoch_schedule_vectors.rs',
])

// Every public client.rs operation must have an explicit, class-qualified adapter.
// Multiple Rust overloads share the JS method's options/cancellation argument.
const coreClientCoverage = new Map(Object.entries({
  connect: ['native:NativeClient.connect'],
  connect_many: ['native:NativeClient.connectEndpoints'],
  endpoint: ['native:NativeClient.endpoint'],
  read_catalog: ['native:NativeClient.readCatalog'],
  ss58_format: ['native:NativeClient.ss58Format'],
  genesis_hash: ['native:NativeClient.genesisHash'],
  runtime: ['native:NativeClient.runtime'],
  current_runtime: ['native:NativeClient.currentRuntime'],
  refresh_runtime: ['native:NativeClient.refreshRuntime'],
  rpc_value: ['native:NativeClient.rpcValue'],
  rpc_value_with_options: ['native:NativeClient.rpcValue'],
  block_hash: ['native:NativeClient.blockHash'],
  finalized_head: ['native:NativeClient.finalizedHead'],
  header: ['native:NativeClient.header'],
  block_number: ['native:NativeClient.blockNumber'],
  block_time: ['native:NativeClient.blockTime'],
  blocks: ['node:BrowserChainClient.blocks', 'browser:Client.blocks'],
  at: ['node:BrowserChainClient.at', 'browser:Client.at'],
  compose_call: ['native:NativeClient.composeCall'],
  decode_call: ['native:NativeClient.decodeCall'],
  decode_scale: ['native:NativeClient.decodeScale'],
  constant: ['native:NativeClient.constant'],
  query: ['native:NativeClient.query', 'node:Snapshot.query', 'browser:Snapshot.query'],
  query_batch: ['native:NativeClient.queryBatch'],
  query_map: ['native:NativeClient.queryMap', 'node:Snapshot.queryMap', 'browser:Snapshot.queryMap'],
  runtime_call: ['native:NativeClient.runtimeCall', 'node:Snapshot.runtime', 'browser:Snapshot.runtime'],
  account_next_index: ['native:NativeClient.accountNextIndex'],
  reserve_nonces: ['native:NativeClient.reserveNonces'],
  observe_nonce: ['native:NativeClient.observeNonce'],
  nonce_included: ['native:NativeNonceObservation.included'],
  release_nonces: ['native:NativeClient.releaseNonces'],
  invalidate_nonce: ['native:NativeClient.invalidateNonce'],
  chain_info: ['native:NativeClient.chainInfo'],
  external_signing_plan: ['native:NativeClient.externalSigningPlan'],
  cancel_external_signing_plan: ['native:NativeClient.cancelExternalSigningPlan'],
  estimate_fee_external_plan: ['native:NativeClient.estimateFeeExternal'],
  assemble_external_extrinsic: ['native:NativeClient.assembleExternal'],
  submit_external: ['native:NativeClient.submitExternal'],
  submit_external_with_cancel: ['native:NativeClient.submitExternal'],
  sign_extrinsic: ['native:NativeClient.signExtrinsic'],
  // JS options.metadataHash selects Auto (undefined), Disabled (null), or Explicit (bytes).
  sign_extrinsic_with_metadata_hash: ['node:Client.signExtrinsic', 'browser:Client.signExtrinsic'],
  estimate_fee: ['native:NativeClient.estimateFee'],
  estimate_weight: ['native:NativeClient.estimateWeight', 'node:BrowserChainClient.estimateWeight'],
  submit: ['native:NativeClient.submit'],
  submit_with_wait: ['native:NativeClient.submit'],
  submit_with_metadata_hash: ['node:Client.submit', 'browser:Client.submit'],
  submit_with_cancel: ['native:NativeClient.submit'],
  submit_encoded: ['native:NativeClient.submitEncoded'],
  submit_encoded_with_wait: ['native:NativeClient.submitEncoded'],
  submit_encoded_with_wait_cancelled: ['native:NativeClient.submitEncoded'],
  submit_shielded: ['native:NativeClient.submitShielded'],
  // Both envelopes inherit metadataHash; browser raw submission also uses mevShield: true.
  submit_shielded_with_metadata_hash: ['node:Client.submitRawShielded', 'browser:Client.submit'],
  balance_rao: ['native:NativeClient.balanceRao', 'node:SnapshotBalancesNamespace.get'],
  existential_deposit_rao: ['native:NativeClient.existentialDepositRao'],
  subnets: ['native:NativeClient.subnets'],
  metagraph: ['native:NativeClient.metagraph'],
  neurons: ['native:NativeClient.neurons'],
  subnet_hyperparameters: ['node:BrowserChainClient.subnetHyperparametersRaw'],
  subnet_hyperparameters_typed: ['native:NativeClient.subnetHyperparameters'],
  stake_rao: ['native:NativeClient.stakeRao'],
  quote_stake: ['native:NativeClient.quoteStake'],
  tao: ['node:Client.tao'],
}))
// These are Rust Value pattern-match/accessor conveniences, not network features.
// The JS wire codec already returns strings, booleans, bigint, Uint8Array and
// records/tagged records; JS property access and typeof perform these operations.
const coreClientValueHelpers = new Map([
  ['field', 'decoded record[name]'],
  ['variant', 'decoded tagged record[name]'],
  ['variant_name', 'string discriminant or Object.keys(decoded)[0]'],
  ['as_str', "typeof value === 'string'"],
  ['as_u128', "typeof value === 'bigint' with unsigned range checks"],
  ['as_bool', "typeof value === 'boolean'"],
  ['value_bytes', 'decoded Uint8Array or hexadecimal bytes'],
])
function qualifiedSurface(prefix, surface) {
  const out = new Set()
  for (const [name, members] of surface.classes) {
    for (const member of [...members.instance, ...members.statics]) out.add(`${prefix}:${name}.${member}`)
  }
  return out
}

const coreCoverageAliases = new Map([
  // Both Rust entrypoints share the same versioned JSON operation boundary.
  ['policy/mod.rs#evaluate', ['policyEvaluate']],
  ['policy/mod.rs#evaluate_json', ['policyEvaluate']],
  ['codec/extrinsic.rs#supports_mldsa_accounts', ['supportsMldsaProfile']],
  ['codec/extrinsic.rs#safe_multisig_account_id', ['multisigAccountId']],
  ['codec/extrinsic.rs#encode_pq_migration_extrinsic', ['encodePqCommitmentExtrinsic']],
  ['codec/extrinsic.rs#encode_p384_rolling_extrinsic', ['encodePqCommitmentExtrinsic']],
  ['codec/extrinsic.rs#encode_p384_transition_extrinsic', ['encodePqCommitmentExtrinsic']],
  ['keys/falcon.rs#pq_public_key', ['authorizationPublicKey']],
  ['keys/hashed.rs#verify_hashed_authorization', ['verifyAuthorization']],
  ['keys/hashed.rs#verify_hashed_authorization_for_account', ['verifyAuthorization']],
  ['keys/hashed.rs#hashed_generation', ['authorizationGeneration']],
  ['keys/hashed.rs#hashed_public_key', ['authorizationPublicKey']],
  ['keys/hashed.rs#hashed_signing_public_key', ['authorizationPublicKey']],
  ['keys/hashed.rs#hashed_commitment', ['authorizationCommitment']],
  ['keys/hashed.rs#hashed_next_commitment', ['authorizationNextCommitment']],
  ['keys/mldsa.rs#verify_mldsa_authorization', ['verifyAuthorization']],
  ['keys/mldsa.rs#from_mldsa_descriptor', ['keypairFromDescriptor','fromDescriptor']],
  ['keys/mldsa.rs#mldsa_descriptor', ['authorizationDescriptor']],
  ['keys/mldsa.rs#mldsa_profile', ['pqProfile']],
  ['keys/mldsa.rs#mldsa_generation', ['authorizationGeneration']],
  ['keys/mldsa.rs#mldsa_public_key', ['authorizationPublicKey']],
  ['keys/mldsa.rs#mldsa_commitment', ['authorizationCommitment']],
  ['keys/mldsa.rs#mldsa_current_commitment', ['authorizationCurrentCommitment']],
  ['keys/mldsa.rs#mldsa_next_commitment', ['authorizationNextCommitment']],
  ['keys/mldsa.rs#sign_mldsa', ['signAuthorization']],
  ['keys/p384_rolling.rs#commitment_hash', ['commitment']],
  ['keys/p384_rolling.rs#derive_scalar', ['p384RollingKeypair']],
  ['keys/p384_rolling.rs#sign_next_owned', ['sign', 'signP384Rolling']],
  ['keys/p384_rolling.rs#sign_next', ['sign', 'signP384Rolling']],
  ['keys/p384_rolling.rs#encoded_extrinsic_delta', ['signP384Rolling']],
  ['keys/p384_rolling.rs#verify_transition_signature', ['verifyP384TransitionSignature']],
  ['keys/pq_consensus.rs#decode_for_scheme', ['pqConsensusKeysDecodeForScheme']],
  ['keys/pq_evm.rs#h160_bind_message', ['evmBindMessage']],
  ['keys/pq_evm.rs#commitment_bind_message', ['evmCommitmentBindMessage']],
  ['keys/pq_evm.rs#sign_ethereum_message', ['evmBindFromPrivateKey']],
  ['keys/pq_evm.rs#h160_bind_pq_payload', ['signH160Binding', 'evmBindFromPrivateKey']],
  ['keys/pq_evm.rs#mapped_evm_account', ['evmMappedAccount']],
  ['keys/pq_evm.rs#h160_from_ecdsa_public', ['evmH160FromPublicKey']],
  ['keys/pq_evm.rs#h160_from_compressed_public', ['evmH160FromPublicKey']],
  ['keys/pq_evm.rs#h160_from_private_key', ['evmH160FromPrivateKey']],
  ['keys/pq_evm.rs#eth_path', ['evmPath']],
  ['keys/pq_evm.rs#path_numbers', ['defaultEvmPath']],
  ['keys/pq_evm.rs#derive_h160_bind', ['evmBindFromMnemonic']],
  ['keys/pq_evm.rs#derive_h160_bind_from_private_key', ['evmBindFromPrivateKey']],
  ['keys/pq_migration.rs#from_pq_seed_ref', ['fromPqSeed']],
  ['keys/pq_migration.rs#sign_sudo_binding', ['signEcBinding']],
  ['keys/pq_migration.rs#sign_for_address', ['sign']],
  ['keys/pq_migration.rs#sign_for_address_with_commitment_reveal', ['signReveal']],
  ['keys/pq_migration.rs#sign_for_address_with_randomness', ['sign']],
  ['keys/pq_migration.rs#sign_ec_binding_with_randomness', ['signEcBinding']],
  ['keys/pq_migration.rs#verify_ec_binding', ['signEcBinding']],
  ['keys/pq_migration.rs#verify_slh_ec_binding', ['signEcBinding']],
  ['keys/pq_migration.rs#verify_ml_dsa_44_sudo_binding', ['signEcBinding']],
  ['keys/pq_migration.rs#sign_message_with_randomness', ['sign']],
  ['keys/pq_migration.rs#pq_keyfile_data', ['save']],
  ['keys/pq_migration.rs#pq_keypair_from_keyfile_data', ['load', 'fromKeyfile']],
  ['keys/pq_migration.rs#slh_pq_keyfile_data', ['save']],
  ['keys/pq_migration.rs#slh_pq_keypair_from_keyfile_data', ['load', 'fromKeyfile']],
  ['keys/pq_migration.rs#ml_dsa_44_pq_keyfile_data', ['save']],
  ['keys/pq_migration.rs#ml_dsa_44_pq_keypair_from_keyfile_data', ['load', 'fromKeyfile']],
  ['keys/seed_migration.rs#ledger_pq_keypair', ['deriveLedgerPqSeed']],
  ['keys/seed_migration.rs#evm_pq_keypair', ['evmPqKeyFromMnemonic', 'deriveEvmPqSeed']],
  ['pq_guest.rs#migration_program_binary', ['migrateProof']],
  ['pq_guest.rs#mnemonic_migration_program_binary', ['proveMnemonicMigration']],
  ['pq_guest.rs#seed_program_binary', ['proveMnemonicMigration']],
  ['pq_prover.rs#mnemonic_migration_guest', ['proveMnemonicMigration']],
  ['pq_prover.rs#migration_guest', ['migrateProof']],
  ['pq_prover.rs#prove_mini_secret_with_scheme', ['migrateProof']],
  ['pq_prover.rs#prove_substrate_mnemonic_migration', ['proveMnemonicMigration']],
  ['signers/pq_migration.rs#new', ['signer', 'fromKeyfile']],
  ['signers/pq_migration.rs#key', ['publicKey']],
  ['signers/pq_migration.rs#into_parts', ['publicKey']],
  ['keys/receiving.rs#encode_hashed_receiving_address', ['encodeReceivingAddress']],
  ['keys/receiving.rs#decode_hashed_receiving_address', ['decodeReceivingAddress']],
  ['keys/receiving.rs#encode_mldsa_receiving_address', ['encodeReceivingAddress']],
  ['keys/receiving.rs#decode_mldsa_receiving_address', ['decodeReceivingAddress']],
  ['pow/mod.rs#seal', ['powSeal']],
  ['pow/mod.rs#mine_cpu', ['powMineCpu']],
  ['pow/opencl.rs#gpu_devices', ['powGpuDevices']],
  ['pow/opencl.rs#new', ['create']],
  ['transaction/operations.rs#operation', ['intentOperation']],
  ['transaction/operations.rs#from_descriptor', ['intentDescriptor']],
  ['codec/batch.rs#decode_map_page', ['decodeMapPairs']],
  ['codec/decode.rs#new', ['fromBytes']],
  ['codec/decode.rs#compact_u128', ['decodeCompactU128']],
  ['codec/decode.rs#compact_len', ['decodeCompactLength']],
  ['codec/decode.rs#decode_id', ['decodeTypeId']],
  ['codec/encode.rs#compact', ['encodeCompact']],
  ['codec/encode.rs#encode_era_value', ['encodeEra']],
  ['codec/storage.rs#hash_param', ['hashStorageParam']],
  ['codec/storage.rs#concat_hash_len', ['concatHashLength']],
  ['codec/storage.rs#storage_prefix', ['storagePrefixFor']],
  ['codec/value.rs#str', ['coreValueString']],
  ['codec/value.rs#hex', ['coreValueHex']],
  ['codec/value.rs#record', ['coreValueRecord']],
  ['codec/value.rs#to_corpus_json', ['valueToCorpusJson', 'coreValueDescriptorToCorpusJson']],
  ['codec/value.rs#u256_decimal', ['u256LeToDecimal']],
  ['keyfiles/mod.rs#serialized_keypair_to_keyfile_data', ['serializeKeypair']],
  ['keyfiles/mod.rs#deserialize_keypair_from_keyfile_data', ['deserializeKeypair']],
  ['keyfiles/mod.rs#read_keypair_from_keyfile', ['readKeypairKeyfile']],
  ['keyfiles/mod.rs#save_keypair_to_keyfile', ['writeKeypairKeyfile']],
  ['keyfiles/mod.rs#save_keypair_pair_to_keyfiles', ['writeKeypairPairKeyfile']],
  ['keyfiles/mod.rs#save_wallet_keypairs_to_keyfiles', ['writeWalletKeyfiles']],
  ['keyfiles/mod.rs#write_keyfile_atomic', ['writeKeypairKeyfile']],
  ['keys/mod.rs#new', ['keypairNew', 'Keypair']],
  ['keys/mod.rs#from_mnemonic', ['keypairFromMnemonic', 'fromMnemonic']],
  ['keys/mod.rs#from_seed', ['keypairFromSeed', 'fromSeed']],
  ['keys/mod.rs#from_uri', ['keypairFromUri', 'fromUri']],
  ['keys/mod.rs#from_private_key', ['keypairFromPrivateKey', 'fromPrivateKey']],
  ['keys/mod.rs#from_encrypted_json', ['keypairFromEncryptedJson', 'fromEncryptedJson']],
  ['keys/mod.rs#public_key_bytes', ['publicKey']],
  ['keys/mod.rs#verify', ['verifySignature', 'verify']],
  ['mlkem/mod.rs#twox_128', ['mlkemTwox128', 'twox_128']],
  ['mlkem/mod.rs#seal', ['mlkemSeal', 'sealMevShieldTransaction']],
  ['runtime/mod.rs#parse', ['fromMetadata', 'Runtime']],
  ['runtime/mod.rs#resolve', ['resolveType']],
  ['runtime/type_string.rs#from_name', ['primitiveFromName']],
  ['transaction.rs#new', ['rawCall', 'fromClient']],
  ['transaction.rs#function', ['callFunction']],
  ['transaction.rs#raw', ['forceRaw']],
  ['timelock/constants.rs#max_simulation_blocks', ['timelockMaxSimulationBlocks', 'maxSimulationBlocks']],
  ['timelock/epoch_schedule.rs#should_run_epoch', ['epochShouldRun', 'shouldRunEpoch']],
  ['timelock/epoch_schedule.rs#current_epoch_with_lookahead', ['epochCurrentWithLookahead', 'currentEpochWithLookahead']],
  ['timelock/epoch_schedule.rs#simulate_run_coinbase', ['epochSimulateRunCoinbase', 'simulateRunCoinbase']],
  ['timelock/epoch_schedule.rs#advance_blocks', ['epochAdvanceBlocks', 'advanceBlocks']],
  ['timelock/epoch_schedule.rs#predict_first_reveal_block', ['epochPredictFirstRevealBlock', 'predictFirstRevealBlock']],
  ['timelock/mod.rs#reveal_round', ['revealRound']],
  ['timelock/mod.rs#encrypt_and_compress', ['timelockEncryptAndCompress', 'encryptAndCompress']],
  ['timelock/mod.rs#decrypt_and_decompress', ['timelockDecryptAndDecompress', 'decryptAndDecompress']],
  ['timelock/mod.rs#generate_commit_v2', ['timelockGenerateCommitV2', 'generateCommitV2']],
  ['timelock/mod.rs#encrypt_commitment', ['timelockEncryptCommitment', 'encryptCommitment']],
  ['timelock/mod.rs#encrypt_n_blocks', ['timelockEncryptNBlocks', 'encryptNBlocks']],
  ['timelock/mod.rs#encrypt_at_round', ['timelockEncryptAtRound', 'encryptAtRound']],
  ['timelock/mod.rs#get_round_info', ['timelockGetRoundInfo', 'getRoundInfo']],
  ['timelock/mod.rs#get_reveal_round_signature', ['timelockGetRevealRoundSignature', 'getRevealRoundSignature']],
  ['timelock/mod.rs#decrypt', ['timelockDecrypt', 'decrypt']],
  ['timelock/mod.rs#decrypt_with_signature', ['timelockDecryptWithSignature', 'decryptWithSignature']],
])

const coreCoverageIntentionalCoreOnly = new Map([
  ['keyfiles/mod.rs#read_keyfile_bytes', 'no-follow keyfile reader used internally by native keyfile loaders; raw keyfile bytes are not exposed directly to JS'],
  ['keyfiles/mod.rs#save_password_to_environment', 'Rust std::env::set_var is unsafe to expose across multi-threaded Node workers; legacySavePasswordToEnvironment encodes via encodePasswordForEnvironment and sets process.env on the JS main thread'],
  ['keys/mldsa.rs#sign_mldsa_with_randomness', 'JS signAuthorization uses Rust system randomness; caller-supplied deterministic randomness is reserved for core offline-device and golden-vector tests'],
  ['keys/mod.rs#has_private_key', 'private-key presence is represented by Keypair.kind, not exported as a raw core method'],
  ['keys/mod.rs#private_key_bytes', 'secret key bytes must not be exportable to JavaScript'],
  ['keys/mod.rs#mnemonic', 'retained recovery phrases are used by Rust keyfile serialization and must not be exported to JavaScript'],
  ['keys/mod.rs#seed_bytes', 'retained recovery seeds are used by Rust keyfile serialization and must not be exported to JavaScript'],
  ['runtime/mod.rs#type_ident', 'internal runtime type-name helper; exposed surfaces use typeNameOf/typeSpec'],
  ['transaction.rs#signer', 'Wallet signer selection is internal to the Rust executor wrapper'],
  ['transaction.rs#spend', 'compatibility policy-floor mutator is intentionally not exposed to JS callers'],
  ['transaction.rs#touches', 'compatibility subnet-scope mutator is intentionally not exposed to JS callers'],
  ['transaction.rs#affects_all_subnets', 'scope can only broaden through trusted/raw Rust constructors exposed to JS'],
  ['transaction.rs#ok', 'Plan.ok is exposed as the NativePlan.ok data field, not a callable method'],
])

function compareCoreCoverage(nativeExpected, wasmExpected, browserWrapperExpected) {
  const bindingNames = new Set([
    // Crypto identifier helpers are pure portable TypeScript, shared by both entries.
    ...flattenSurface(exportedSurface(parse(path.join(root, 'src', 'wallet-types.ts'), 'restore wallet-types.ts'))),
    ...flattenSurface(nativeExpected),
    ...flattenSurface(wasmExpected),
    ...flattenSurface(browserWrapperExpected),
  ])
  const qualified = new Set([
    ...qualifiedSurface('native', nativeExpected),
    ...qualifiedSurface('node', exportedSurface(parse(path.join(root, 'src', 'client.ts'), 'restore client.ts'), { publicOnly: true })),
    ...qualifiedSurface('browser', exportedSurface(parse(path.join(root, 'src', 'browser-client.ts'), 'restore browser-client.ts'), { publicOnly: true })),
  ])
  const failures = []
  for (const item of rustCorePublicFunctions(coreRustRoot)) {
    if (item.file === 'client.rs') {
      if (coreClientValueHelpers.has(item.rustName)) continue
      const targets = coreClientCoverage.get(item.rustName)
      if (!targets) failures.push(`bittensor-core public function ${item.key} needs an explicit client API mapping`)
      else for (const target of targets) if (!qualified.has(target)) failures.push(`bittensor-core public function ${item.key} is missing adapter ${target}`)
      continue
    }
    if (coreCoveragePrivateFiles.has(item.file)) continue
    if (coreCoverageIntentionalCoreOnly.has(item.key)) continue
    const candidates = coreCoverageAliases.get(item.key) ?? [item.jsName]
    if (!candidates.some((name) => bindingNames.has(name))) {
      failures.push(
        `bittensor-core public function ${item.key} is not covered by N-API/WASM bindings ` +
          `(checked names: ${candidates.join(', ')})`,
      )
    }
  }
  return failures
}

function goldenMetadataBytes(nativeSdk) {
  const opaque = Buffer.from(
    goldenOpaqueMetadataHex(path.join(root, '..', 'python', 'tests', 'fixtures', 'golden.json')),
    'hex',
  )
  const decoded = nativeSdk.decodeOptionalOpaqueMetadata(opaque)
  if (!decoded || decoded.length === 0) throw new Error('failed to decode golden v15 metadata')
  return decoded
}

function bytesHex(value) {
  return Buffer.from(value).toString('hex')
}

function canonical(value) {
  if (Buffer.isBuffer(value) || value instanceof Uint8Array) {
    return { bytes: bytesHex(value) }
  }
  if (typeof value === 'bigint') {
    return { bigint: value.toString() }
  }
  if (value instanceof Map) {
    return {
      map: [...value.entries()].map(([key, entryValue]) => [
        canonical(key),
        canonical(entryValue),
      ]),
    }
  }
  if (Array.isArray(value)) return value.map(canonical)
  if (value != null && typeof value === 'object') {
    const out = {}
    for (const key of Object.keys(value).sort()) out[key] = canonical(value[key])
    return out
  }
  return value
}

function stableJson(value) {
  return JSON.stringify(canonical(value))
}

function assertSameBytes(label, nativeValue, browserValue) {
  const nativeHex = bytesHex(nativeValue)
  const browserHex = bytesHex(browserValue)
  if (nativeHex !== browserHex) {
    throw new Error(`${label} bytes differ: native ${nativeHex}, browser ${browserHex}`)
  }
}

function assertSameValue(label, nativeValue, browserValue) {
  const nativeJson = stableJson(nativeValue)
  const browserJson = stableJson(browserValue)
  if (nativeJson !== browserJson) {
    throw new Error(
      `${label} values differ: native ${nativeJson.slice(0, 512)}, browser ${browserJson.slice(0, 512)}`,
    )
  }
}

function rustStorageEntryFields(entry) {
  return {
    pallet: entry.pallet,
    name: entry.name,
    prefix: entry.prefix,
    modifier: entry.modifier,
    valueType: entry.valueType,
    valueTypeId: entry.valueTypeId,
    paramTypes: entry.paramTypes,
    paramTypeIds: entry.paramTypeIds,
    paramHashers: entry.paramHashers,
    defaultBytes: entry.defaultBytes,
  }
}

async function loadBrowserWasmModule() {
  const wasmBindings = await import(
    pathToFileURL(path.join(root, 'dist', 'wasm', 'bittensor_core_wasm_bg.js')).href
  )
  const wasmBytes = fs.readFileSync(
    path.join(root, 'dist', 'wasm', 'bittensor_core_wasm_bg.wasm'),
  )
  return instantiateWasmBindings(wasmBindings, wasmBytes)
}

async function semanticParityFailures() {
  const failures = []
  const check = (label, fn) => {
    try {
      fn()
    } catch (error) {
      failures.push(
        `semantic parity ${label}: ${error instanceof Error ? error.message : String(error)}`,
      )
    }
  }

  let nativeSdk
  let browserSdk
  try {
    nativeSdk = require(path.join(root, 'dist', 'index.js'))
    browserSdk = require(path.join(root, 'dist', 'browser.js'))
    browserSdk.configureBrowserWasm(loadBrowserWasmModule)
    await browserSdk.initBrowser()
  } catch (error) {
    failures.push(
      `semantic parity setup failed: ${error instanceof Error ? error.message : String(error)}`,
    )
    return failures
  }

  const metadata = goldenMetadataBytes(nativeSdk)
  const specVersion = 419
  const transactionVersion = 1
  const ss58Format = 42
  const specName = 'node-subtensor'
  const nativeRuntime = new nativeSdk.Runtime(
    metadata,
    specVersion,
    transactionVersion,
    ss58Format,
  )
  const browserRuntime = new browserSdk.Runtime(
    new Uint8Array(metadata),
    specVersion,
    transactionVersion,
    ss58Format,
  )
  const mnemonic =
    'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about'
  const nativeKeypair = nativeSdk.Keypair.fromMnemonic(mnemonic)
  const browserKeypair = browserSdk.Keypair.fromMnemonic(mnemonic)

  for (const [name, cryptoType] of Object.entries(nativeSdk.WALLET_TYPES)) {
    check('wallet ' + name, () => {
      const seed = new Uint8Array(32).fill(23)
      const nativeKey = nativeSdk.Keypair.fromSeed(seed,cryptoType), browserKey = browserSdk.Keypair.fromSeed(seed,cryptoType)
      assertSameBytes(name + ' account',nativeKey.publicKey,browserKey.publicKey)
      if (!nativeSdk.isProtectedCrypto(cryptoType)) return
      const generation = nativeSdk.isRotatingCrypto(cryptoType) ? 4n : 0n
      const left = nativeKey.atGeneration(generation), right = browserKey.atGeneration(generation), payload = new Uint8Array(400).fill(7)
      assertSameBytes(name + ' descriptor',left.authorizationDescriptor(),right.authorizationDescriptor())
      assertSameBytes(name + ' commitment',left.authorizationCurrentCommitment(),right.authorizationCurrentCommitment())
      assertSameBytes(name + ' dummy fee proof',left.dummyAuthorization(),right.dummyAuthorization())
      if (!browserSdk.verifyAuthorization(left.signAuthorization(payload),payload,right.authorizationDescriptor(),generation,right.authorizationCurrentCommitment())) throw new Error('browser rejected native proof')
      if (!nativeSdk.verifyAuthorization(right.signAuthorization(payload),payload,left.authorizationDescriptor(),generation,left.authorizationCurrentCommitment())) throw new Error('native rejected browser proof')
    })
  }

  check('SS58', () => {
    assertSameBytes('public key', nativeKeypair.publicKey, browserKeypair.publicKey)
    if (nativeKeypair.ss58Address !== browserKeypair.ss58Address) {
      throw new Error(
        `address differs: native ${nativeKeypair.ss58Address}, browser ${browserKeypair.ss58Address}`,
      )
    }
    if (
      nativeSdk.ss58FromPublic(nativeKeypair.publicKey, ss58Format) !==
      browserSdk.ss58FromPublic(browserKeypair.publicKey, ss58Format)
    ) {
      throw new Error('ss58FromPublic differs')
    }
    assertSameBytes(
      'publicKeyFromSs58',
      nativeSdk.publicKeyFromSs58(nativeKeypair.ss58Address),
      browserSdk.publicKeyFromSs58(browserKeypair.ss58Address),
    )
  })

  const remark = Uint8Array.of(1, 2, 3, 4)
  const nativeCall = nativeRuntime.composeCall('System', 'remark', {
    remark: Buffer.from(remark),
  })
  const browserCall = browserRuntime.composeCall('System', 'remark', { remark })

  check('call encoding', () => {
    assertSameBytes('System.remark call', nativeCall, browserCall)
    assertSameValue(
      'decoded System.remark call',
      nativeRuntime.decodeCall(nativeCall),
      browserRuntime.decodeCall(browserCall),
    )
  })

  check('storage keys and map conversion', () => {
    const nativeEntry = nativeRuntime.storageEntry('System', 'Account')
    const browserEntry = browserRuntime.storageEntry('System', 'Account')
    assertSameValue(
      'storage entry',
      rustStorageEntryFields(nativeEntry),
      rustStorageEntryFields(browserEntry),
    )
    const nativeStorageKey = nativeRuntime.storageKey('System', 'Account', [
      nativeKeypair.publicKey,
    ])
    const browserStorageKey = browserRuntime.storageKey('System', 'Account', [
      browserKeypair.publicKey,
    ])
    assertSameBytes('System.Account storage key', nativeStorageKey, browserStorageKey)
    assertSameValue(
      'System.Account storage key params',
      nativeRuntime.decodeStorageKeyParams('System', 'Account', nativeStorageKey),
      browserRuntime.decodeStorageKeyParams('System', 'Account', browserStorageKey),
    )
    assertSameValue(
      'System.Account map pair',
      nativeRuntime.decodeMapPairs(
        'System',
        'Account',
        [nativeStorageKey],
        [nativeEntry.defaultBytes],
      ),
      browserRuntime.decodeMapPairs(
        'System',
        'Account',
        [browserStorageKey],
        [browserEntry.defaultBytes],
      ),
    )
  })

  const genesisHash = Buffer.alloc(32, 1)
  const eraBlockHash = Buffer.alloc(32, 2)
  const nativeTxParams = {
    era: '00',
    nonce: 7n,
    tip: 0n,
    tipAssetId: null,
    genesisHash,
    eraBlockHash,
  }
  const browserTxParams = {
    era: '00',
    nonce: 7n,
    tip: 0n,
    tipAssetId: null,
    genesisHash: new Uint8Array(genesisHash),
    eraBlockHash: new Uint8Array(eraBlockHash),
  }
  const nativeParts = nativeRuntime.signaturePayloadParts(nativeTxParams)
  const browserParts = browserRuntime.signaturePayloadParts(browserTxParams)

  check('signed payloads', () => {
    assertSameValue('signature payload parts', nativeParts, browserParts)
    assertSameBytes(
      'signature payload',
      nativeRuntime.signaturePayload(nativeCall, nativeTxParams),
      browserRuntime.signaturePayload(browserCall, browserTxParams),
    )
  })

  check('signed extrinsics', () => {
    const signature = Buffer.from(Array.from({ length: 64 }, (_, index) => index))
    const nativeSigned = nativeRuntime.encodeSignedExtrinsic(
      nativeCall,
      nativeKeypair.publicKey,
      signature,
      nativeKeypair.cryptoType,
      { era: '00', nonce: 7n, tip: 0n, tipAssetId: null, metadataHashEnabled: false },
    )
    const browserSigned = browserRuntime.encodeSignedExtrinsic(
      browserCall,
      browserKeypair.publicKey,
      new Uint8Array(signature),
      browserKeypair.cryptoType,
      { era: '00', nonce: 7n, tip: 0n, tipAssetId: null, metadataHashEnabled: false },
    )
    assertSameValue('signed extrinsic', nativeSigned, browserSigned)
  })

  check('metadata digest and proof', () => {
    const info = {
      specVersion,
      specName,
      base58Prefix: ss58Format,
      decimals: 9,
      tokenSymbol: 'TAO',
    }
    assertSameBytes(
      'metadata digest',
      nativeSdk.metadataDigest(metadata, info),
      browserSdk.metadataDigest(
        new Uint8Array(metadata),
        specVersion,
        specName,
        ss58Format,
        9,
        'TAO',
      ),
    )
    assertSameBytes(
      'extrinsic proof',
      nativeSdk.generateExtrinsicProof(
        nativeCall,
        nativeParts.includedInExtrinsic,
        nativeParts.includedInSignedData,
        metadata,
        info,
      ),
      browserSdk.generateExtrinsicProof(
        browserCall,
        browserParts.includedInExtrinsic,
        browserParts.includedInSignedData,
        new Uint8Array(metadata),
        specVersion,
        specName,
        ss58Format,
        9,
        'TAO',
      ),
    )
  })

  check('SCALE integer boundaries', () => {
    const vectors = [
      ['u8', 255],
      ['u16', 65_535],
      ['u32', 4_294_967_295],
      ['u64', 18_446_744_073_709_551_615n],
      ['u128', 340_282_366_920_938_463_463_374_607_431_768_211_455n],
      ['i8', -128],
      ['i16', -32_768],
      ['i32', -2_147_483_648],
      ['i64', -9_223_372_036_854_775_808n],
      ['i128', -170_141_183_460_469_231_731_687_303_715_884_105_728n],
    ]
    for (const [typeName, value] of vectors) {
      const nativeEncoded = nativeRuntime.encode(typeName, value)
      const browserEncoded = browserRuntime.encode(typeName, value)
      assertSameBytes(`${typeName} encoded`, nativeEncoded, browserEncoded)
      assertSameValue(
        `${typeName} decoded`,
        nativeRuntime.decode(typeName, nativeEncoded),
        browserRuntime.decode(typeName, browserEncoded),
      )
    }
  })

  check('enum conversion', () => {
    assertSameBytes(
      'immortal era',
      nativeRuntime.encodeEra('00'),
      browserRuntime.encodeEra('00'),
    )
    assertSameBytes(
      'mortal era',
      nativeRuntime.encodeEra({ period: 64, current: 12 }),
      browserRuntime.encodeEra({ period: 64, current: 12 }),
    )
  })

  check('runtime API and metadata IR', () => {
    assertSameValue('runtime API map', nativeRuntime.runtimeApiMap(), browserRuntime.runtimeApiMap())
    assertSameValue('metadata IR', nativeRuntime.metadataIr(), browserRuntime.metadataIr())
  })

  return failures
}

const nativeClassInterfaces = {
  NativePowGpuMiner: { instance: 'NativePowGpuMinerHandle', statics: 'NativePowGpuMinerConstructor' },
  NativeKeypair: { instance: 'NativeKeypairHandle' },
  NativeRuntime: { instance: 'NativeRuntimeHandle', statics: 'NativeRuntimeConstructor' },
  NativeCursor: { instance: 'NativeCursorHandle', statics: 'NativeCursorConstructor' },
  NativeLedgerDevice: { instance: 'NativeLedgerHandle', statics: 'NativeLedgerConstructor' },
  NativePolicy: { instance: 'NativePolicyHandle', statics: 'NativePolicyConstructor' },
  NativeIntentCall: { instance: 'NativeIntentCallHandle', statics: 'NativeIntentCallConstructor' },
  NativeExternalSigningPlan: { instance: 'NativeExternalSigningPlanHandle' },
  NativeNonceObservation: { instance: 'NativeNonceObservationHandle' },
  NativeCancellationToken: { instance: 'NativeCancellationTokenHandle', statics: 'NativeCancellationTokenConstructor' },
  NativeClient: { instance: 'NativeClientHandle', statics: 'NativeClientConstructor' },
  NativeWallet: { instance: 'NativeWalletHandle', statics: 'NativeWalletConstructor' },
  NativeExecutor: { instance: 'NativeExecutorHandle', statics: 'NativeExecutorConstructor' },
  NativeP384RollingKeypair: { instance: 'NativeP384RollingKeypairHandle', statics: 'NativeP384RollingKeypairConstructor' },
  NativePqMigrationKeypair: { instance: 'NativePqMigrationKeypairHandle', statics: 'NativePqMigrationKeypairConstructor' },
  NativePqMigrationSigner: { instance: 'NativePqMigrationSignerHandle', statics: 'NativePqMigrationSignerConstructor' },
  NativeSlhPqMigrationKeypair: { instance: 'NativeSlhPqMigrationKeypairHandle', statics: 'NativeSlhPqMigrationKeypairConstructor' },
  NativeSlhPqMigrationSigner: { instance: 'NativeSlhPqMigrationSignerHandle', statics: 'NativeSlhPqMigrationSignerConstructor' },
  NativeMlDsa44PqMigrationKeypair: { instance: 'NativeMlDsa44PqMigrationKeypairHandle', statics: 'NativeMlDsa44PqMigrationKeypairConstructor' },
  NativeMlDsa44PqMigrationSigner: { instance: 'NativeMlDsa44PqMigrationSignerHandle', statics: 'NativeMlDsa44PqMigrationSignerConstructor' },
  NativeLoadedPqKeypair: { instance: 'NativeLoadedPqKeypairHandle' },
  NativeLoadedSlhPqKeypair: { instance: 'NativeLoadedSlhPqKeypairHandle' },
  NativeLoadedMlDsa44PqKeypair: { instance: 'NativeLoadedMlDsa44PqKeypairHandle' },
}

const wasmClassInterfaces = {
  Keypair: { instance: 'BrowserWasmKeypair', statics: 'BrowserWasmKeypairConstructor' },
  Runtime: { instance: 'BrowserWasmRuntime', statics: 'BrowserWasmRuntimeConstructor' },
  P384RollingKeypair: { instance: 'BrowserWasmP384RollingKeypair', statics: 'BrowserWasmP384RollingKeypairConstructor' },
  PqMigrationKeypair: { instance: 'BrowserWasmPqMigrationKeypair', statics: 'BrowserWasmPqMigrationKeypairConstructor' },
  PqMigrationSigner: { instance: 'BrowserWasmPqMigrationSigner' },
  SlhPqMigrationKeypair: { instance: 'BrowserWasmFixedPqMigrationKeypair', statics: 'BrowserWasmFixedPqMigrationKeypairConstructor' },
  SlhPqMigrationSigner: { instance: 'BrowserWasmFixedPqMigrationSigner' },
  MlDsa44PqMigrationKeypair: { instance: 'BrowserWasmFixedPqMigrationKeypair', statics: 'BrowserWasmFixedPqMigrationKeypairConstructor' },
  MlDsa44PqMigrationSigner: { instance: 'BrowserWasmFixedPqMigrationSigner' },
}

const browserWrapperExpected = allowlistedSurface(
  [
    'decodeReceivingAddress', 'encodeReceivingAddress', 'verifyAuthorization',
    'rejectsLegacyPublicKeys', 'hashedV1AlgByte', 'deriveHashedV1MigrationSeed', 'scopeHashedV1MigrationSeed', 'deriveSubstrateSuriHashedV1Seed',
    'P384RollingKeypair', 'PqMigrationKeypair', 'PqMigrationSigner', 'SlhPqMigrationKeypair', 'SlhPqMigrationSigner', 'MlDsa44PqMigrationKeypair', 'MlDsa44PqMigrationSigner',
    'pqMigrationSignatureVersion', 'pqSlhMigrationSignatureVersion', 'pqMlDsa44SignatureVersion',
    'verifyPqTransaction', 'verifySlhPqTransaction', 'verifyMlDsa44PqTransaction', 'verifyP384RollingSignature', 'verifyP384TransitionSignature',
    'miniSecretFromMnemonic', 'derivePqSeed', 'deriveSlhPqSeed', 'deriveMlDsa44Seed', 'deriveSubstrateSuriAddress', 'deriveSubstrateSuriPqSeed',
    'bip39SeedFromMnemonic', 'parseBip32Path', 'ledgerPath', 'defaultEvmPath',
    'deriveLedgerAddress', 'deriveEvmAddress', 'deriveLedgerPqSeed', 'deriveEvmPqSeed', 'deriveLedgerHashedV1Seed', 'deriveEvmHashedV1Seed',
    'evmPath', 'evmBindMessage', 'evmCommitmentBindMessage', 'evmH160FromPublicKey', 'evmH160FromPrivateKey', 'evmMappedAccount',
    'evmPqKeyFromMnemonic', 'evmCommitmentSignatureFromPrivateKey', 'evmBindFromMnemonic', 'evmBindFromPrivateKey',
    'shouldRunEpoch', 'currentEpochPreRunCoinbase', 'currentEpochWithLookahead', 'simulateRunCoinbase', 'advanceBlocks', 'predictFirstRevealBlock', 'predictFirstRevealBlockResult',
    'CRYPTO_ED25519',
    'CRYPTO_SR25519',
    'CRYPTO_ECDSA',
    'DEFAULT_SS58_FORMAT',
    'blake2_256', 'decodeOptionalOpaqueMetadata', 'httpAuth', 'services', 'evmAddresses', 'timelock', 'encryptTimelocked', 'decryptTimelocked', 'parseTimelocked',
    'Keypair',
    'Runtime',
    'configureBrowserWasm',
    'coreVersion',
    'decryptWithSignature',
    'encrypt',
    'encryptAtRound',
    'encryptMlkem768',
    'encrypt_mlkem768',
    'eraBirth',
    'evaluatePolicy',
    'generateCommitV2',
    'generateExtrinsicProof',
    'getEncryptedCommitment',
    'initBrowser',
    'loadBrowser',
    'metadataDigest',
    'mlkemKdfId',
    'multisigAccountId',
    'policyEvaluate',
    'publicKeyFromSs58',
    'ready',
    'revealRound',
    'sealMevShieldTransaction',
    'setDefaultBrowserWasmLoader',
    'ss58FromPublic',
    'accountIdFromEcdsaPublic',
    'ss58FromEcdsaPublic',
    'storagePrefixFor',
    'verifySignature',
    'verifyStrict',
    'verify_strict',
    'encodePasswordForEnvironment',
    'encode_password_for_environment',
    'decodePasswordFromEnvironment',
    'decode_password_from_environment',
  ],
  {
    Runtime: {
      instance: [
        'supportsMldsaProfile',
        'composeCall',
        'constant',
        'decode',
        'decodeBatch',
        'decodeCall',
        'decodeExtrinsic',
        'decodeMapChanges',
        'decodeMapPairs',
        'decodeStorageKeyParams',
        'encode',
        'encodeEra',
        'encodeSignedExtrinsic',
        'encodePqCommitmentExtrinsic',
        'encodeSlhPqMigrationExtrinsic',
        'encodeMlDsa44PqMigrationExtrinsic',
        'extrinsicVersion',
        'isV15',
        'metadataIr',
        'moduleError',
        'pqSignaturePayload',
        'registryJson',
        'runtimeApiMap',
        'runtimeApis',
        'signaturePayload',
        'signaturePayloadParts',
        'signerPayload',
        'signedExtensionIdentifiers',
        'specVersion',
        'ss58Format',
        'storageEntry',
        'storageKey',
        'storageKeyBatch',
        'storagePrefix',
        'transactionVersion',
        'typeIdOf',
        'typeNameOf',
      ],
    },
    Keypair: {
      statics: [
        'fromDescriptor',
        'fromHashedDescriptorForAccount',
        'fromMigratedSeed',
        'createFromMnemonic',
        'createFromPrivateKey',
        'createFromSeed',
        'createFromUri',
        'fromMnemonic',
        'fromPrivateKey',
        'fromSeed',
        'fromUri',
        'generateMnemonic',
        'generate',
        'generateWithMnemonic',
      ],
      instance: [
        'accountType', 'signingScheme', 'atGeneration', 'authorizationCommitment', 'authorizationCurrentCommitment', 'authorizationDescriptor', 'authorizationGeneration', 'authorizationNextCommitment', 'authorizationPublicKey', 'dummyAuthorization', 'pqProfile', 'publicOnly', 'receivingAddress', 'signAuthorization',
        'address',
        'addressRaw',
        'cryptoType',
        'derive',
        'isLocked',
        'kind',
        'migratedAccountId',
        'withMigratedAccount',
        'meta',
        'publicKey',
        'scheme',
        'setMeta',
        'sign',
        'ss58Address',
        'ss58Format',
        'type',
        'verify',
      ],
    },
  },
)

async function main() {
  const nativeExpected = rustBindingSurface(nativeRustRoot, 'napi')
  const wasmExpected = rustBindingSurface(wasmRustRoot, 'wasm_bindgen')
  if (process.argv.includes('--core-only')) {
    const failures = compareCoreCoverage(nativeExpected, wasmExpected, browserWrapperExpected)
    if (failures.length) throw new Error(failures.join('\n'))
    console.log('Core API source coverage OK, including every client.rs public operation')
    return
  }
  const nativeGenerated = exportedSurface(
    parse(nativeGeneratedPath, 'run npm run build:native first'),
  )
  const nativeSource = parse(nativeDocumentedPath, 'restore src/native.ts')
  const nativeDocumented = interfaceMembers(nativeSource)
  const nativeBinding = nativeDocumented.get('NativeBinding')
  if (nativeBinding == null) throw new Error('src/native.ts does not declare NativeBinding')

  const wasmGenerated = exportedSurface(
    parse(wasmGeneratedPath, 'run npm run build:wasm first'),
    { ignoredClassMembers: new Set(['free']) },
  )
  const browserSource = parse(browserPath, 'restore src/browser.ts')
  const browserInterfaces = interfaceMembers(browserSource)
  const browserPublic = exportedSurface(browserSource, { publicOnly: true })
  const browserModule = browserInterfaces.get('BrowserWasmModule')
  if (browserModule == null) throw new Error('src/browser.ts does not declare BrowserWasmModule')
  const expectedBrowserModule = cloneSurface(wasmExpected)
  expectedBrowserModule.values.add('default')

  const failures = [
    ...compareSurface(
      'native N-API generated declarations',
      nativeGenerated,
      nativeExpected,
      'generated declarations',
      'Rust #[napi] annotations',
    ),
    ...compareSet(
      'src/native.ts NativeBinding',
      nativeBinding,
      nativeExpected.values,
      'interface',
      'Rust #[napi] annotations',
    ),
    ...compareClassInterfaces(
      'src/native.ts class handles',
      nativeDocumented,
      nativeExpected,
      nativeClassInterfaces,
    ),
    ...compareSurface(
      'browser WASM generated declarations',
      wasmGenerated,
      wasmExpected,
      'generated declarations',
      'Rust #[wasm_bindgen] annotations',
    ),
    ...compareSet(
      'src/browser.ts BrowserWasmModule',
      browserModule,
      expectedBrowserModule.values,
      'interface',
      'Rust #[wasm_bindgen] annotations',
    ),
    ...compareClassInterfaces(
      'src/browser.ts WASM class handles',
      browserInterfaces,
      wasmExpected,
      wasmClassInterfaces,
    ),
    ...compareSurface(
      'src/browser.ts public browser wrapper',
      browserPublic,
      browserWrapperExpected,
      'wrapper',
      'browser wrapper allowlist',
    ),
    ...compareCoreCoverage(nativeExpected, wasmExpected, browserWrapperExpected),
  ]
  failures.push(...(await semanticParityFailures()))

  if (failures.length > 0) {
    console.error('Bittensor core binding parity check failed:')
    for (const failure of failures) console.error(failure)
    process.exit(1)
  }
  console.log(
    `Binding parity OK: native ${nativeExpected.values.size} Rust exports, ` +
      `WASM ${wasmExpected.values.size} Rust exports, browser portable wrapper ${browserWrapperExpected.values.size} exports`,
  )
}

if (require.main === module) {
  main().catch((error) => {
    console.error(error instanceof Error ? error.message : String(error))
    process.exit(1)
  })
}

module.exports = {
  isCfgTestOnly,
  stripRustCommentsAndStrings,
  parseRustBindingSource,
  exportedSurface,
  compareSurface,
  browserWrapperExpected,
}
