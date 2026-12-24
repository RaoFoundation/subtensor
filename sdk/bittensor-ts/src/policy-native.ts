import { getPolicyWasm } from './policy-wasm'

type PolicyBinding = { policyEvaluate(operation: string, input: string): string }
let nativeBinding: PolicyBinding | undefined
let nativeLoadError: unknown
let nativeLoadAttempted = false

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
