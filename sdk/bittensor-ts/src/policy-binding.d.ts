// Runtime resolution belongs to package.json's browser/native conditions.
// A tsconfig path would also override those conditions in browser bundlers.
declare module '#bittensor-policy' {
  export function policyEvaluate(operation: string, input: string): string
  export function isInBrowserPolicyScope(): boolean
  export function runInBrowserPolicyScope<T>(fn: () => T): T
  export function runWithBrowserPolicyScope<T>(inBrowser: boolean, fn: () => T): T
}
