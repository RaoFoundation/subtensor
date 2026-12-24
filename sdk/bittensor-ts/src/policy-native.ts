import { getPolicyWasm } from './policy-wasm'

type PolicyBinding = { policyEvaluate(operation: string, input: string): string }
let nativeBinding: PolicyBinding | undefined
let nativeLoadAttempted = false

function loadNativeBinding(): PolicyBinding | undefined {
  if (!nativeLoadAttempted) {
    nativeLoadAttempted = true
    try {
      // Lazy-load so `@bittensor/sdk/browser` can be imported in Node/SSR without
      // `--conditions=browser` or a platform native addon (L10).
      // eslint-disable-next-line @typescript-eslint/no-var-requires
      const mod = require('./native') as { default?: PolicyBinding } & Partial<PolicyBinding>
      nativeBinding = (mod.default ?? mod) as PolicyBinding
    } catch {
      nativeBinding = undefined
    }
  }
  return nativeBinding
}

export function policyEvaluate(operation: string, input: string): string {
  const native = loadNativeBinding()
  if (native) return native.policyEvaluate(operation, input)
  const wasm = getPolicyWasm()
  if (wasm) return wasm(operation, input)
  // Re-trigger the native loader so missing-addon errors surface cleanly.
  // eslint-disable-next-line @typescript-eslint/no-var-requires
  const mod = require('./native') as { default?: PolicyBinding } & Partial<PolicyBinding>
  return ((mod.default ?? mod) as PolicyBinding).policyEvaluate(operation, input)
}
