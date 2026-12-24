'use strict'

/**
 * Shared Chromium/CDP/CSP static server, WASM loader, TypeScript AST export
 * collector, and golden-metadata fixture helpers used by
 * `sdk/bittensor-ts/scripts/{browser-smoke,generate-esm,check-native-parity}.cjs`
 * and `.github/scripts/smoke-test-ts-tarballs.cjs`.
 */

const { spawn, spawnSync } = require('node:child_process')
const fs = require('node:fs')
const http = require('node:http')
const path = require('node:path')

function goldenOpaqueMetadataHex(goldenJsonPath) {
  return JSON.parse(fs.readFileSync(goldenJsonPath, 'utf8')).metadata.v15_hex.slice(2)
}

const HEX_TO_BYTES_SOURCE = `function hexToBytes(hex) {
  const out = new Uint8Array(hex.length / 2)
  for (let i = 0; i < out.length; i += 1) out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16)
  return out
}`

async function instantiateWasmBindings(wasmBindings, wasmBytes) {
  const { instance } = await WebAssembly.instantiate(wasmBytes, {
    './bittensor_core_wasm_bg.js': wasmBindings,
  })
  wasmBindings.__wbg_set_wasm(instance.exports)
  if (typeof instance.exports.__wbindgen_start === 'function') {
    instance.exports.__wbindgen_start()
  }
  const module = { ...wasmBindings }
  delete module.default
  return module
}

function wasmInstantiateBodyLines(bindingsIdent = 'wasmBindings', bytesExpr = 'await response.arrayBuffer()') {
  return [`  return (${instantiateWasmBindings.toString()})(${bindingsIdent}, ${bytesExpr})`]
}

// L12: use TypeScript's real TypeChecker to resolve runtime value exports across
// `export *`, `export * as ns`, `export type`, re-exports, and directory index files.
function collectModuleExports(entryPath, ts) {
  const resolved = path.resolve(entryPath)
  let compilerOptions = {
    target: ts.ScriptTarget.ES2022,
    module: ts.ModuleKind.CommonJS,
    moduleResolution: ts.ModuleResolutionKind.Node10,
    esModuleInterop: true,
    allowJs: true,
    skipLibCheck: true,
    noEmit: true,
  }
  const configPath = ts.findConfigFile(path.dirname(resolved), ts.sys.fileExists, 'tsconfig.json')
  if (configPath) {
    const read = ts.readConfigFile(configPath, ts.sys.readFile)
    if (!read.error && read.config) {
      const parsed = ts.parseJsonConfigFileContent(read.config, ts.sys, path.dirname(configPath))
      compilerOptions = { ...parsed.options, allowJs: true, noEmit: true }
    }
  }

  const program = ts.createProgram([resolved], compilerOptions)
  const checker = program.getTypeChecker()
  const sf = program.getSourceFile(resolved)
  if (!sf) throw new Error(`TypeScript could not load source file: ${resolved}`)
  const moduleSymbol = checker.getSymbolAtLocation(sf)
  if (!moduleSymbol) return new Set()

  const isTypeOnlyDecl = (decl) => {
    if (typeof ts.isTypeOnlyImportOrExportDeclaration === 'function' && ts.isTypeOnlyImportOrExportDeclaration(decl)) {
      return true
    }
    if (ts.isExportSpecifier(decl) && (decl.isTypeOnly || decl.parent?.parent?.isTypeOnly)) return true
    if (ts.isNamespaceExport(decl) && decl.parent?.isTypeOnly) return true
    return false
  }

  const hasRuntimeValue = (sym, seen = new Set()) => {
    if (!sym || seen.has(sym)) return false
    seen.add(sym)
    const decls = sym.declarations ?? []
    if (decls.length > 0 && decls.every(isTypeOnlyDecl)) return false
    let target = sym
    while ((target.flags & ts.SymbolFlags.Alias) !== 0) {
      const next = checker.getAliasedSymbol(target)
      if (!next || next === target || next.escapedName === 'unknown') return false
      if ((next.declarations ?? []).length > 0 && next.declarations.every(isTypeOnlyDecl)) return false
      target = next
    }
    if ((target.flags & ts.SymbolFlags.Value) !== 0) return true
    if ((target.flags & ts.SymbolFlags.NamespaceModule) !== 0) {
      return checker.getExportsOfModule(target).some((child) => hasRuntimeValue(child, seen))
    }
    return false
  }

  // L5: resolve module exports while excluding erased wildcard `export type * from '...'`
  // declarations (TypeScript's checker.getExportsOfModule includes target value symbols from
  // `export type *` without marking their declarations as type-only) and never leaking `default`
  // across `export * from` boundaries.
  const collectValueExportsFromFile = (sourceFile, out, visitedFiles, isRoot) => {
    if (!sourceFile || visitedFiles.has(sourceFile.fileName)) return
    visitedFiles.add(sourceFile.fileName)
    const modSym = checker.getSymbolAtLocation(sourceFile)
    if (!modSym) return

    for (const stmt of sourceFile.statements) {
      if (ts.isExportDeclaration(stmt)) {
        if (stmt.isTypeOnly) continue
        if (!stmt.exportClause && stmt.moduleSpecifier) {
          const targetModSym = checker.getSymbolAtLocation(stmt.moduleSpecifier)
          const targetDecl = targetModSym?.valueDeclaration ?? targetModSym?.declarations?.[0]
          if (targetDecl && ts.isSourceFile(targetDecl)) {
            collectValueExportsFromFile(targetDecl, out, visitedFiles, false)
          } else if (targetModSym) {
            for (const sym of checker.getExportsOfModule(targetModSym)) {
              if (sym.getName() !== 'default' && hasRuntimeValue(sym)) out.add(sym.getName())
            }
          }
        } else if (stmt.exportClause && ts.isNamespaceExport(stmt.exportClause)) {
          const sym = checker.getSymbolAtLocation(stmt.exportClause.name)
          const name = sym?.getName()
          if (sym && (isRoot || name !== 'default') && hasRuntimeValue(sym)) out.add(name)
        } else if (stmt.exportClause && ts.isNamedExports(stmt.exportClause)) {
          for (const el of stmt.exportClause.elements) {
            if (el.isTypeOnly) continue
            const sym = checker.getSymbolAtLocation(el.name)
            const name = sym?.getName()
            if (sym && (isRoot || name !== 'default') && hasRuntimeValue(sym)) out.add(name)
          }
        }
      } else if (isRoot && ts.isExportAssignment(stmt) && !stmt.isExportEquals) {
        out.add('default')
      }
    }
    for (const sym of checker.getExportsOfModule(modSym)) {
      const name = sym.getName()
      if (!isRoot && name === 'default') continue
      const decls = sym.declarations ?? []
      const definedHere = decls.some((d) => d.getSourceFile?.() === sourceFile)
      if (definedHere && hasRuntimeValue(sym)) out.add(name)
    }
  }

  const names = new Set()
  collectValueExportsFromFile(sf, names, new Set(), true)
  return names
}

function serveStatic(directory, { extraConnectSrc = '' } = {}) {
  const rootDir = path.resolve(directory), realRoot = fs.realpathSync(rootDir)
  const connectSrc = extraConnectSrc ? `'self' ${extraConnectSrc}` : "'self'"
  const server = http.createServer((request, response) => {
    // L-7: reject malformed URLs, invalid percent-encoding, null bytes, and symlink escapes.
    let pathname
    try {
      pathname = decodeURIComponent(new URL(request.url ?? '/', 'http://127.0.0.1').pathname)
    } catch {
      response.writeHead(400); response.end('bad request'); return
    }
    if (pathname.includes('\0')) {
      response.writeHead(400); response.end('bad request'); return
    }
    const filePath = path.resolve(rootDir, `.${pathname === '/' ? '/index.html' : pathname}`)
    const rel = path.relative(rootDir, filePath)
    if (rel.startsWith('..') || path.isAbsolute(rel)) {
      response.writeHead(404); response.end('not found'); return
    }
    let realFile, stat
    try {
      realFile = fs.realpathSync(filePath)
      stat = fs.statSync(realFile)
    } catch {
      response.writeHead(404); response.end('not found'); return
    }
    const realRel = path.relative(realRoot, realFile)
    if (realRel.startsWith('..') || path.isAbsolute(realRel) || !stat.isFile()) {
      response.writeHead(404); response.end('not found'); return
    }
    const ext = path.extname(realFile)
    const contentType = ext === '.html'
      ? 'text/html; charset=utf-8'
      : ext === '.js' || ext === '.mjs'
        ? 'text/javascript; charset=utf-8'
        : ext === '.wasm'
          ? 'application/wasm'
          : 'application/octet-stream'
    response.writeHead(200, {
      'content-type': contentType,
      'content-security-policy': `default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src ${connectSrc}; base-uri 'none'; object-src 'none'`,
    })
    response.end(fs.readFileSync(realFile))
  })
  return new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => { server.off('error', reject); resolve({ server, url: `http://127.0.0.1:${server.address().port}/` }) })
  })
}

function findChrome({ required = true } = {}) {
  const candidates = [
    process.env.CHROME_BIN, process.env.CHROMIUM_BIN, 'chromium', 'chromium-browser',
    'google-chrome', 'google-chrome-stable', '/usr/bin/chromium', '/usr/bin/chromium-browser',
    '/snap/bin/chromium', '/opt/google/chrome/chrome',
  ].filter(Boolean)
  for (const c of candidates) if (spawnSync(c, ['--version'], { stdio: 'ignore' }).status === 0) return c
  if (!required) return undefined
  throw new Error('Chromium is required for browser smoke tests; install chromium or set CHROME_BIN')
}

function launchChrome(chrome, url, profileDir) {
  fs.mkdirSync(profileDir, { recursive: true })
  const child = spawn(
    chrome, ['--headless=new', '--disable-gpu', '--no-sandbox', '--disable-dev-shm-usage', '--remote-debugging-port=0', `--user-data-dir=${profileDir}`, url],
    { stdio: ['ignore', 'ignore', 'pipe'] },
  )
  let stderr = ''
  const devtools = new Promise((resolve, reject) => {
    let settled = false
    const cleanup = () => {
      clearTimeout(timeout)
      child.off('error', onError)
      child.off('exit', onExit)
      child.stderr.off('data', onData)
    }
    const finish = (fn, val) => {
      if (settled) return
      settled = true
      cleanup()
      fn(val)
    }
    // L20: handle spawn errors cleanly instead of crashing with an uncaught error event.
    const onError = (err) => finish(reject, new Error(`failed to launch Chromium (${chrome}): ${err.message}`))
    const onExit = (code, signal) => finish(reject, new Error(`Chromium exited before DevTools was ready: ${code ?? signal}\n${stderr}`))
    const onData = (chunk) => {
      stderr += String(chunk)
      const m = stderr.match(/DevTools listening on (ws:\/\/[^\s]+)/)
      if (m) finish(resolve, m[1])
    }
    const timeout = setTimeout(() => finish(reject, new Error(`timed out waiting for Chromium DevTools\n${stderr}`)), 15_000)
    child.once('error', onError)
    child.once('exit', onExit)
    child.stderr.on('data', onData)
  })
  return { child, devtools }
}

function stopChrome(child) {
  // L-7: also check signalCode, remove exit listener on cleanup, guard kill() against ESRCH, and unref timers.
  if (child == null || child.exitCode != null || child.signalCode != null) return Promise.resolve()
  return new Promise((resolve) => {
    let settled = false
    const finish = () => {
      if (settled) return
      settled = true
      child.off('exit', finish)
      clearTimeout(force)
      clearTimeout(giveUp)
      resolve()
    }
    child.once('exit', finish)
    const force = setTimeout(() => {
      if (child.exitCode == null && child.signalCode == null) {
        try { child.kill('SIGKILL') } catch {}
      }
    }, 2_000)
    const giveUp = setTimeout(finish, 5_000)
    force.unref?.()
    giveUp.unref?.()
    try { child.kill() } catch { finish() }
  })
}

function cdp(wsUrl, { requestTimeoutMs = 15_000, connectTimeoutMs = 15_000 } = {}) {
  const socket = new WebSocket(wsUrl), pending = new Map(), events = []
  let nextId = 1, closedErr = null
  const failAll = (err) => {
    if (closedErr) return
    closedErr = err
    for (const { reject, timer } of pending.values()) { clearTimeout(timer); reject(err) }
    pending.clear()
  }
  // L27: reject `ready` on error, premature close, or connect deadline.
  const ready = new Promise((resolve, reject) => {
    let settled = false
    const done = (fn, val) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      fn(val)
    }
    const timer = setTimeout(() => {
      const err = new Error(`timed out connecting to Chromium DevTools after ${connectTimeoutMs}ms`)
      failAll(err)
      try { socket.close() } catch {}
      done(reject, err)
    }, connectTimeoutMs)
    socket.addEventListener('open', () => done(resolve), { once: true })
    socket.addEventListener('error', () => done(reject, new Error('failed to connect to Chromium DevTools')), { once: true })
    socket.addEventListener('close', (ev) => done(reject, new Error(`Chromium DevTools WebSocket closed before open (${ev.code})`)), { once: true })
  })
  socket.addEventListener('error', () => failAll(new Error('Chromium DevTools WebSocket error')))
  socket.addEventListener('close', (ev) => failAll(new Error(`Chromium DevTools WebSocket closed (${ev.code})`)))
  socket.addEventListener('message', (event) => {
    let message
    try {
      message = JSON.parse(String(event.data))
    } catch (err) {
      failAll(new Error(`Malformed Chromium DevTools JSON frame: ${err.message}`))
      return
    }
    if (message.id != null) {
      const entry = pending.get(message.id)
      if (!entry) return
      pending.delete(message.id); clearTimeout(entry.timer)
      if (message.error) entry.reject(new Error(message.error.message))
      else entry.resolve(message.result)
      return
    }
    // L20: bound stored CDP event buffer to avoid unbounded memory growth on noisy pages.
    if (events.length >= 1024) events.shift()
    events.push(message)
  })
  return {
    ready, events,
    send(method, params = {}, timeoutMs = requestTimeoutMs) {
      if (closedErr) return Promise.reject(closedErr)
      if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) {
        return Promise.reject(new Error(`CDP request ${method} timed out after 0ms`))
      }
      const id = nextId++
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => { pending.delete(id); reject(new Error(`CDP request ${method} timed out after ${timeoutMs}ms`)) }, timeoutMs)
        pending.set(id, { resolve, reject, timer })
        try { socket.send(JSON.stringify({ id, method, params })) }
        catch (err) { clearTimeout(timer); pending.delete(id); reject(err) }
      })
    },
    close() {
      failAll(new Error('Chromium DevTools client closed'))
      try { socket.close() } catch {}
    },
  }
}

async function pageWebSocketUrl(browserWsUrl) {
  const httpUrl = new URL(browserWsUrl.replace(/^ws:/, 'http:').replace(/^wss:/, 'https:'))
  const resp = await fetch(`${httpUrl.origin}/json/list`, { signal: AbortSignal.timeout(10_000) })
  if (!resp.ok) throw new Error(`Chromium DevTools /json/list returned HTTP ${resp.status}`)
  const targets = await resp.json()
  const page = targets.find((target) => target.type === 'page')
  if (page?.webSocketDebuggerUrl == null) throw new Error(`could not find Chromium page target: ${JSON.stringify(targets)}`)
  return page.webSocketDebuggerUrl
}

async function waitForBrowserResult(client, timeoutMs = 30_000) {
  const deadline = Date.now() + timeoutMs
  for (;;) {
    const remainingBefore = deadline - Date.now()
    if (remainingBefore <= 0) throw new Error('timed out waiting for browser smoke result')
    const response = await client.send(
      'Runtime.evaluate',
      { expression: 'window.__SDK_BROWSER_RESULT__ || window.__SDK_BROWSER_ERROR__ || null', returnByValue: true, awaitPromise: false },
      remainingBefore,
    )
    const remainingAfter = deadline - Date.now()
    if (remainingAfter < 0) throw new Error('timed out waiting for browser smoke result')
    const value = response.result?.value
    if (value?.ok) return value
    if (value?.message) throw new Error(`${value.message}\n${value.stack ?? ''}`)
    const exc = client.events.find((event) => event.method === 'Runtime.exceptionThrown')
    if (exc != null) throw new Error(JSON.stringify(exc.params?.exceptionDetails ?? exc.params))
    const sleepMs = Math.min(100, deadline - Date.now())
    if (sleepMs <= 0) throw new Error('timed out waiting for browser smoke result')
    await new Promise((resolve) => setTimeout(resolve, sleepMs))
  }
}

async function withChromeSession(chromePath, url, profileDir, fn) {
  let chrome, client
  try {
    chrome = launchChrome(chromePath, url, profileDir)
    client = cdp(await pageWebSocketUrl(await chrome.devtools))
    await client.ready
    return await fn(client)
  } finally {
    client?.close()
    await stopChrome(chrome?.child)
  }
}

function writeModuleHtml(filePath, scriptSrc, title = 'Bittensor SDK Browser Smoke') {
  fs.mkdirSync(path.dirname(filePath), { recursive: true })
  fs.writeFileSync(
    filePath,
    `<!doctype html><meta charset="utf-8"><title>${title}</title><script type="module" src="${scriptSrc}"></script>`,
  )
}

async function buildBrowserEsmBundle(
  esbuild,
  { entryPoints, outdir, outfile = undefined, splitting = false, entryNames = '[name]', conditions = undefined, target = ['chrome110'], absWorkingDir = undefined, logLevel = undefined },
) {
  const opts = {
    entryPoints,
    bundle: true,
    format: 'esm',
    platform: 'browser',
    assetNames: 'assets/[name]-[hash]',
    loader: { '.wasm': 'file' },
  }
  if (target) opts.target = target
  if (conditions) opts.conditions = conditions
  if (absWorkingDir) opts.absWorkingDir = absWorkingDir
  if (logLevel) opts.logLevel = logLevel
  if (splitting) {
    fs.mkdirSync(outdir, { recursive: true })
    return esbuild.build({ ...opts, splitting: true, outdir, entryNames, chunkNames: 'chunks/[name]-[hash]' })
  }
  if (outfile) {
    fs.mkdirSync(path.dirname(outfile), { recursive: true })
    return esbuild.build({ ...opts, outfile })
  }
  fs.mkdirSync(outdir, { recursive: true })
  return esbuild.build({ ...opts, outdir, entryNames })
}

async function runBrowserSmokePage(chromePath, url, profileDir, { timeoutMs = 30_000 } = {}) {
  return withChromeSession(chromePath, url, profileDir, async (client) => {
    await client.send('Runtime.enable')
    await client.send('Page.enable')
    return waitForBrowserResult(client, timeoutMs)
  })
}

// L-11: shared static-server + Chromium page smoke runner used by both browser-smoke.cjs and smoke-test-ts-tarballs.cjs.
async function runServedBrowserPages(
  directory,
  pages,
  { chromePath = findChrome(), profileDir, extraConnectSrc = '', timeoutMs = 30_000 } = {},
) {
  const { server, url } = await serveStatic(directory, { extraConnectSrc })
  try {
    const results = []
    for (const page of pages) {
      const route = typeof page === 'string' ? page : page.route
      const pageProfile = (typeof page === 'object' && page.profileDir) || profileDir
      const pageTimeout = (typeof page === 'object' && page.timeoutMs) || timeoutMs
      const result = await runBrowserSmokePage(chromePath, new URL(route, url).href, pageProfile, {
        timeoutMs: pageTimeout,
      })
      results.push({ route, result })
    }
    return results
  } finally {
    await new Promise((r) => server.close(r))
  }
}

module.exports = {
  HEX_TO_BYTES_SOURCE, buildBrowserEsmBundle, cdp, collectModuleExports, findChrome, goldenOpaqueMetadataHex,
  instantiateWasmBindings, launchChrome, pageWebSocketUrl, runBrowserSmokePage, runServedBrowserPages, serveStatic,
  stopChrome, waitForBrowserResult, wasmInstantiateBodyLines, withChromeSession, writeModuleHtml,
}
