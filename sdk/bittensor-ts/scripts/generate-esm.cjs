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
        ]
      : []),
    ...sorted.map((name) => `export const ${name} = sdk.${name}`),
    '',
    'export default sdk',
    '',
  ]
  writeFileSync(esmPath, lines.join('\n'))
}

writeWasmUrlModule()
generate('index')
generate('browser')
