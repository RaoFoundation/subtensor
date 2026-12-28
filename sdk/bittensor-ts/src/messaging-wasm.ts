type Caller = (operation: string, input: string, signer?: unknown) => string
let call: Caller | undefined

export function configureMessagingWasm(binding: Caller): void { call = binding }
export function messagingCall(operation: string, input: string, signer?: unknown): string {
  if (!call) throw new Error('Call await initBrowser() before using SDK messaging')
  return call(operation, input, signer)
}
