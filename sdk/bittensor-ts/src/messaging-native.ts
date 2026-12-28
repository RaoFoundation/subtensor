import nativeBinding, { type NativeKeypairHandle } from './native'

export function messagingCall(operation: string, input: string, signer?: unknown): string {
  return nativeBinding.messagingCall(operation, input, (signer as NativeKeypairHandle | null | undefined) ?? null)
}
