import { getPolicyWasm } from './policy-wasm'

type PolicyBinding = { policyEvaluate(operation: string, input: string): string }
type PolicyScopeStorage = { run<T>(store: boolean, fn: () => T): T; getStore(): boolean | undefined }
let nativeBinding: PolicyBinding | undefined
let nativeLoadError: unknown
let nativeLoadAttempted = false
let browserPolicyScope: PolicyScopeStorage | undefined

try {
  // M-6: AsyncLocalStorage propagates `@bittensor/sdk/browser` policy scope across both
  // sync and async re-exported helpers without polluting concurrent Node SDK calls.
  // eslint-disable-next-line @typescript-eslint/no-var-requires
  const { AsyncLocalStorage } = require('node:async_hooks') as typeof import('node:async_hooks')
  browserPolicyScope = new AsyncLocalStorage<boolean>()
} catch {
  browserPolicyScope = undefined
}

export function isInBrowserPolicyScope(): boolean {
  return browserPolicyScope?.getStore() === true
}

export function runWithBrowserPolicyScope<T>(inBrowser: boolean, fn: () => T): T {
  return browserPolicyScope ? browserPolicyScope.run(inBrowser, fn) : fn()
}

export function runInBrowserPolicyScope<T>(fn: () => T): T {
  return runWithBrowserPolicyScope(true, fn)
}

function loadNativeBinding(): PolicyBinding | undefined {
  if (!nativeLoadAttempted) {
    nativeLoadAttempted = true
    try {
      // Lazy-load so `@bittensor/sdk/browser` can be imported in Node/SSR without
      // `--conditions=browser` or a platform native addon (L10/L13).
      // eslint-disable-next-line @typescript-eslint/no-var-requires
      const mod = require('./native') as { default?: PolicyBinding } & Partial<PolicyBinding>
      nativeBinding = (mod.default ?? mod) as PolicyBinding
    } catch (err) {
      nativeBinding = undefined
      nativeLoadError = err
    }
  }
  return nativeBinding
}

export function policyEvaluate(operation: string, input: string): string {
  // M-6: when invoked through `@bittensor/sdk/browser` (direct OR re-exported helpers),
  // prefer the configured browser WASM policy evaluator before falling back to native.
  if (browserPolicyScope?.getStore() === true) {
    const wasm = getPolicyWasm()
    if (wasm) return wasm(operation, input)
  }
  // M12: keep ordinary Node SDK policy isolated on the native addon when present;
  // fall back to configured browser WASM only in addon-free Node/SSR environments.
  const native = loadNativeBinding()
  if (native) return native.policyEvaluate(operation, input)
  const wasm = getPolicyWasm()
  if (wasm) return wasm(operation, input)
  const detail = nativeLoadError instanceof Error ? nativeLoadError.message : String(nativeLoadError ?? 'unknown error')
  throw new Error(
    `SDK policy requires either the @bittensor/sdk native addon or browser WASM (call await initBrowser() before using SDK policy). Native load error: ${detail}`,
    nativeLoadError instanceof Error ? { cause: nativeLoadError } : undefined,
  )
}
