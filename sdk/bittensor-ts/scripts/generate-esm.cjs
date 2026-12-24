'use strict'

const { writeFileSync } = require('node:fs')
const { join } = require('node:path')
const ts = require('typescript')
const { collectModuleExports, wasmInstantiateBodyLines } = require('./browser-smoke-lib.cjs')

const root = join(__dirname, '..')
const identifier = /^[A-Za-z_$][A-Za-z0-9_$]*$/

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
          "    const wasmAsset = await import('./wasm/bittensor_core_wasm_bg.wasm')",
          '    const rawUrl = wasmAsset.default ?? wasmAsset',
          "    const wasmUrl = typeof rawUrl === 'string' && typeof import.meta?.url === 'string' ? new URL(rawUrl, import.meta.url) : rawUrl",
          '    const response = await fetch(wasmUrl)',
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

generate('index')
generate('browser')
