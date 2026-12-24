type Evaluator = (operation: string, input: string) => string
let evaluate: Evaluator | undefined

export function configurePolicyWasm(binding: Evaluator | undefined): void { evaluate = binding }
export function getPolicyWasm(): Evaluator | undefined { return evaluate }
export function isInBrowserPolicyScope(): boolean { return true }
export function runWithBrowserPolicyScope<T>(_inBrowser: boolean, fn: () => T): T { return fn() }
export function runInBrowserPolicyScope<T>(fn: () => T): T { return fn() }
export function policyEvaluate(operation: string, input: string): string {
  if (!evaluate) throw new Error('Call await initBrowser() before using SDK policy')
  return evaluate(operation, input)
}
