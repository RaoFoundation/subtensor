'use strict'

const { writeFileSync } = require('node:fs')
const { join } = require('node:path')
const ts = require('typescript')
const { collectModuleExports, wasmInstantiateBodyLines } = require('./browser-smoke-lib.cjs')

const root = join(__dirname, '..')
const identifier = /^[A-Za-z_$][A-Za-z0-9_$]*$/

// M6: emit a tiny static-import wrapper module dynamically imported by `dist/browser.mjs`
// so `wasmAsset` and `import.meta.url` ALWAYS live in the same bundle chunk under
// code-splitting (`splitting: true`, `chunkNames: 'chunks/[name]-[hash]'`) and sub-path deploys.
function writeWasmUrlModule() {
  const wasmUrlPath = join(root, 'dist', 'wasm-url.mjs')
  const lines = [
    "import wasmAsset from './wasm/bittensor_core_wasm_bg.wasm'",
    '',
    'export function resolveBittensorCoreWasmUrl() {',
    "  return typeof wasmAsset === 'string' && typeof import.meta?.url === 'string'",
    '    ? new URL(wasmAsset, import.meta.url)',
    '    : wasmAsset',
    '}',
    '',
  ]
  writeFileSync(wasmUrlPath, lines.join('\n'))
}

const BROWSER_LIFECYCLE_EXPORTS = new Set([
  'configureBrowserWasm',
  'initBrowser',
  'loadBrowser',
  'ready',
  'setDefaultBrowserWasmLoader',
])

function generate(entry) {
  const srcPath = join(root, 'src', `${entry}.ts`)
  const esmPath = join(root, 'dist', `${entry}.mjs`)
  const names = collectModuleExports(srcPath, ts)
  names.delete('default')

  const sorted = [...names].sort()
  for (const name of sorted) {
    if (!identifier.test(name)) {
      throw new Error(`Cannot emit ESM named export for ${JSON.stringify(name)}`)
    }
  }

  const lines = [
    `import * as sdk from './${entry}.js'`,
    ...(entry === 'browser'
      ? ["import { runInBrowserPolicyScope as __runInBrowserPolicyScope } from './policy.js'"]
      : []),
    '',
    ...(entry === 'browser'
      ? [
          'async function __loadBittensorCoreWasm() {',
          "  const wasmBindings = await import('./wasm/bittensor_core_wasm_bg.js')",
          '  let wasmBytes',
          "  if (typeof process !== 'undefined' && process.versions?.node && typeof globalThis.window === 'undefined') {",
          "    const fsSpecifier = ['node', 'fs/promises'].join(':')",
          '    const { readFile } = await import(/* @vite-ignore */ /* webpackIgnore: true */ fsSpecifier)',
          "    wasmBytes = await readFile(new URL('./wasm/bittensor_core_wasm_bg.wasm', import.meta.url))",
          '  } else {',
          "    const { resolveBittensorCoreWasmUrl } = await import('./wasm-url.mjs')",
          '    const response = await fetch(resolveBittensorCoreWasmUrl())',
          '    if (!response.ok) throw new Error(`failed to fetch bittensor-core WASM: ${response.status}`)',
          '    wasmBytes = await response.arrayBuffer()',
          '  }',
          ...wasmInstantiateBodyLines('wasmBindings', 'wasmBytes'),
          '}',
          'sdk.setDefaultBrowserWasmLoader(__loadBittensorCoreWasm)',
          '',
          '// M-6: in Node/SSR (where `#bittensor-policy` resolves to `./policy-native.js`),',
          '// run every browser-exported helper inside `runInBrowserPolicyScope` so direct AND',
          '// re-exported policy-dependent helpers consistently use browser WASM without',
          '// hijacking ordinary Node SDK (`@bittensor/sdk`) imports. In real browsers, this',
          '// is an immediate no-op because `#bittensor-policy` already binds `./policy-wasm.js`.',
          'function __wrapBrowserExport(value) {',
          "  if (typeof process === 'undefined' || !process.versions?.node || typeof globalThis.window !== 'undefined') {",
          '    return value',
          '  }',
          "  if (typeof value === 'function') {",
          '    const wrappedMethods = new Map()',
          '    const proxy = new Proxy(value, {',
          '      apply(target, thisArg, args) {',
          '        return __runInBrowserPolicyScope(() => Reflect.apply(target, thisArg, args))',
          '      },',
          '      construct(target, args, newTarget) {',
          '        const actualNewTarget = newTarget === proxy ? target : newTarget',
          '        return __runInBrowserPolicyScope(() => Reflect.construct(target, args, actualNewTarget))',
          '      },',
          '      get(target, prop, receiver) {',
          '        const propValue = Reflect.get(target, prop, target)',
          '        if (',
          "          typeof prop === 'string' &&",
          "          typeof propValue === 'function' &&",
          "          prop !== 'prototype' &&",
          "          prop !== 'constructor' &&",
          "          prop !== 'apply' &&",
          "          prop !== 'call' &&",
          "          prop !== 'bind'",
          '        ) {',
          '          const desc = Object.getOwnPropertyDescriptor(target, prop)',
          "          if (desc && !desc.configurable && !desc.writable && 'value' in desc) {",
          '            return propValue',
          '          }',
          '          let cached = wrappedMethods.get(prop)',
          '          if (!cached || cached.raw !== propValue) {',
          '            const bound = function (...args) {',
          '              const self = this === receiver ? target : this',
          '              return __runInBrowserPolicyScope(() => Reflect.apply(propValue, self, args))',
          '            }',
          '            cached = { raw: propValue, wrapped: bound }',
          '            wrappedMethods.set(prop, cached)',
          '          }',
          '          return cached.wrapped',
          '        }',
          '        return propValue',
          '      },',
          '    })',
          '    return proxy',
          '  }',
          "  if (value !== null && typeof value === 'object' && Object.getPrototypeOf(value) === Object.prototype) {",
          '    const entries = Object.entries(value)',
          "    if (!entries.some(([, v]) => typeof v === 'function')) return value",
          '    const wrapped = {}',
          '    for (const [k, v] of entries) {',
          "      wrapped[k] = typeof v === 'function'",
          '        ? function (...args) {',
          '            const self = this === wrapped ? value : this',
          '            return __runInBrowserPolicyScope(() => Reflect.apply(v, self, args))',
          '          }',
          '        : v',
          '    }',
          '    return Object.isFrozen(value) ? Object.freeze(wrapped) : wrapped',
          '  }',
          '  return value',
          '}',
          '',
        ]
      : []),
    ...sorted.map((name) =>
      entry === 'browser' && !BROWSER_LIFECYCLE_EXPORTS.has(name)
        ? `export const ${name} = __wrapBrowserExport(sdk.${name})`
        : `export const ${name} = sdk.${name}`,
    ),
    '',
    ...(entry === 'browser'
      ? [
          'const __defaultExport = {',
          '  ...sdk,',
          ...sorted.map((name) => `  ${name},`),
          '}',
          'export default __defaultExport',
        ]
      : ['export default sdk']),
    '',
  ]
  writeFileSync(esmPath, lines.join('\n'))
}

writeWasmUrlModule()
generate('index')
generate('browser')
