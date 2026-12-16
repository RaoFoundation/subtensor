'use strict'
// Loads the Python SDK sources of truth that the TypeScript catalogs are generated
// from (see scripts/python-catalog-snapshot.py), so tests compare against them
// instead of hardcoded counts.
const { execFileSync } = require('node:child_process')
const fs = require('node:fs')
const path = require('node:path')

let cached
function pythonCatalogSnapshot() {
  if (cached) return cached
  const pythonRoot = path.resolve(__dirname, '../../python')
  const venv = path.join(pythonRoot, '.venv/bin/python')
  const python = process.env.PYTHON ?? (fs.existsSync(venv) ? venv : 'python3')
  const output = execFileSync(python, [path.resolve(__dirname, '../scripts/python-catalog-snapshot.py')], {
    cwd: pythonRoot,
    encoding: 'utf8',
    env: { ...process.env, PYTHONPATH: [pythonRoot, process.env.PYTHONPATH].filter(Boolean).join(path.delimiter) },
  })
  cached = JSON.parse(output)
  return cached
}

module.exports = { pythonCatalogSnapshot }
