import { CryptoError, nativeAsync, nativeCall } from './errors'
import native, {
  type NativeEvmPqDerivation,
  type NativeLoadedMlDsa44PqKeypairHandle,
  type NativeLoadedPqKeypairHandle,
  type NativeLoadedSlhPqKeypairHandle,
  type NativeMlDsa44PqMigrationKeypairHandle,
  type NativeMlDsa44PqMigrationSignerHandle,
  type NativeP384RollingKeypairHandle,
  type NativePqConsensusKeys,
  type NativePqMigrationKeypairHandle,
  type NativePqMigrationSignerHandle,
  type NativeSlhPqMigrationKeypairHandle,
  type NativeSlhPqMigrationSignerHandle,
} from './native'
import type { ByteLike } from './types'
import { toBuffer } from './wire'

const handles = new WeakMap<object, unknown>()
function unwrapHandle<T>(wrapper: object): T {
  const handle = handles.get(wrapper)
  if (!handle) throw new TypeError('invalid PQ migration wrapper instance')
  return handle as T
}
function wrapHandle<T extends object, H>(Ctor: { prototype: T }, handle: H): T {
  const instance = Object.create(Ctor.prototype) as T
  handles.set(instance, handle)
  return instance
}

/** Rolling P-384 fallback keypair for post-quantum migration. */
export class P384RollingKeypair {
  private constructor() {}
  static fromPqSeed(pqSeed: ByteLike, index: number): P384RollingKeypair {
    return wrapHandle(P384RollingKeypair, nativeCall(() => native.NativeP384RollingKeypair.fromPqSeed(toBuffer(pqSeed, 'pqSeed'), index)))
  }
  static fromMiniSecret(miniSecret: ByteLike, index: number): P384RollingKeypair {
    return wrapHandle(P384RollingKeypair, nativeCall(() => native.NativeP384RollingKeypair.fromMiniSecret(toBuffer(miniSecret, 'miniSecret'), index)))
  }
  static fromSeed(seed: ByteLike, index: number): P384RollingKeypair {
    return wrapHandle(P384RollingKeypair, nativeCall(() => native.NativeP384RollingKeypair.fromSeed(toBuffer(seed, 'seed'), index)))
  }
  static recover(seed: ByteLike, commitment: ByteLike, scanLimit: number): P384RollingKeypair {
    return wrapHandle(P384RollingKeypair, nativeCall(() => native.NativeP384RollingKeypair.recover(toBuffer(seed, 'seed'), toBuffer(commitment, 'commitment'), scanLimit)))
  }
  static recoverFrom(seed: ByteLike, expectedCommitment: ByteLike, startIndex: number, maxSteps: number): P384RollingKeypair | null {
    const found = nativeCall(() => native.NativeP384RollingKeypair.recoverFrom(toBuffer(seed, 'seed'), toBuffer(expectedCommitment, 'expectedCommitment'), startIndex, maxSteps))
    return found ? wrapHandle(P384RollingKeypair, found) : null
  }
  get publicKey(): Buffer { return unwrapHandle<NativeP384RollingKeypairHandle>(this).publicKey }
  get commitment(): Buffer { return unwrapHandle<NativeP384RollingKeypairHandle>(this).commitment }
  get index(): number { return unwrapHandle<NativeP384RollingKeypairHandle>(this).index }
  sign(payload: ByteLike): Buffer { return nativeCall(() => unwrapHandle<NativeP384RollingKeypairHandle>(this).sign(toBuffer(payload, 'payload'))) }
  signTransition(payload: ByteLike, nextAlg: number, nextHash: ByteLike): Buffer {
    return nativeCall(() => unwrapHandle<NativeP384RollingKeypairHandle>(this).signTransition(toBuffer(payload, 'payload'), nextAlg, toBuffer(nextHash, 'nextHash')))
  }
  nextKeypair(): P384RollingKeypair {
    return wrapHandle(P384RollingKeypair, nativeCall(() => unwrapHandle<NativeP384RollingKeypairHandle>(this).nextKeypair()))
  }
}

export interface LoadedPqMigrationKeypair<K> {
  readonly keypair: K
  readonly boundAddress: Buffer
}

/** ML-DSA-65 migration keypair for post-quantum account migration and EVM binding. */
export class PqMigrationKeypair {
  private constructor() {}
  static generate(): PqMigrationKeypair {
    return wrapHandle(PqMigrationKeypair, nativeCall(() => native.NativePqMigrationKeypair.generate()))
  }
  static fromMiniSecret(miniSecret: ByteLike): PqMigrationKeypair {
    return wrapHandle(PqMigrationKeypair, nativeCall(() => native.NativePqMigrationKeypair.fromMiniSecret(toBuffer(miniSecret, 'miniSecret'))))
  }
  static fromMnemonic(mnemonic: string, password?: string | null): PqMigrationKeypair {
    return wrapHandle(PqMigrationKeypair, nativeCall(() => native.NativePqMigrationKeypair.fromMnemonic(mnemonic, password)))
  }
  static fromPqSeed(seed: ByteLike): PqMigrationKeypair {
    return wrapHandle(PqMigrationKeypair, nativeCall(() => native.NativePqMigrationKeypair.fromPqSeed(toBuffer(seed, 'seed'))))
  }
  static load(path: string, password: string, boundAddress?: ByteLike | null): LoadedPqMigrationKeypair<PqMigrationKeypair> {
    const loaded: NativeLoadedPqKeypairHandle = nativeCall(() => native.NativePqMigrationKeypair.load(path, password, boundAddress == null ? undefined : toBuffer(boundAddress, 'boundAddress')))
    return { keypair: wrapHandle(PqMigrationKeypair, loaded.keypair), boundAddress: loaded.boundAddress }
  }
  get publicKey(): Buffer { return unwrapHandle<NativePqMigrationKeypairHandle>(this).publicKey }
  get pqSeedBytes(): Buffer { return unwrapHandle<NativePqMigrationKeypairHandle>(this).pqSeedBytes }
  p384RollingKeypair(index: number): P384RollingKeypair {
    return wrapHandle(P384RollingKeypair, nativeCall(() => unwrapHandle<NativePqMigrationKeypairHandle>(this).p384RollingKeypair(index)))
  }
  recoverP384Rolling(expectedCommitment: ByteLike, startIndex?: number | null, maxSteps?: number | null): P384RollingKeypair | null {
    const found = nativeCall(() => unwrapHandle<NativePqMigrationKeypairHandle>(this).recoverP384Rolling(toBuffer(expectedCommitment, 'expectedCommitment'), startIndex, maxSteps))
    return found ? wrapHandle(P384RollingKeypair, found) : null
  }
  signEcBinding(genesisHash: ByteLike, account: ByteLike): Buffer {
    return nativeCall(() => unwrapHandle<NativePqMigrationKeypairHandle>(this).signEcBinding(toBuffer(genesisHash, 'genesisHash'), toBuffer(account, 'account')))
  }
  signer(boundAddress: ByteLike): PqMigrationSigner {
    return wrapHandle(PqMigrationSigner, nativeCall(() => unwrapHandle<NativePqMigrationKeypairHandle>(this).signer(toBuffer(boundAddress, 'boundAddress'))))
  }
  save(path: string, password: string, boundAddress: ByteLike, overwrite = false): void {
    nativeCall(() => unwrapHandle<NativePqMigrationKeypairHandle>(this).save(path, password, toBuffer(boundAddress, 'boundAddress'), overwrite))
  }
}

/** Account-bound ML-DSA-65 / P-384 transaction signer. */
export class PqMigrationSigner {
  private constructor() {}
  static fromKeyfile(path: string, password: string, boundAddress: ByteLike): PqMigrationSigner {
    return wrapHandle(PqMigrationSigner, nativeCall(() => native.NativePqMigrationSigner.fromKeyfile(path, password, toBuffer(boundAddress, 'boundAddress'))))
  }
  get address(): Buffer { return unwrapHandle<NativePqMigrationSignerHandle>(this).address }
  get boundAddress(): Buffer { return unwrapHandle<NativePqMigrationSignerHandle>(this).boundAddress }
  get publicKey(): Buffer { return unwrapHandle<NativePqMigrationSignerHandle>(this).publicKey }
  get pqSeed(): Buffer { return unwrapHandle<NativePqMigrationSignerHandle>(this).pqSeed }
  get signatureVersion(): number { return unwrapHandle<NativePqMigrationSignerHandle>(this).signatureVersion }
  p384RollingKeypair(index: number): P384RollingKeypair {
    return wrapHandle(P384RollingKeypair, nativeCall(() => unwrapHandle<NativePqMigrationSignerHandle>(this).p384RollingKeypair(index)))
  }
  recoverP384Rolling(expectedCommitment: ByteLike, startIndex?: number | null, maxSteps?: number | null): P384RollingKeypair | null {
    const found = nativeCall(() => unwrapHandle<NativePqMigrationSignerHandle>(this).recoverP384Rolling(toBuffer(expectedCommitment, 'expectedCommitment'), startIndex, maxSteps))
    return found ? wrapHandle(P384RollingKeypair, found) : null
  }
  signP384Rolling(index: number, payload: ByteLike): Buffer {
    return nativeCall(() => unwrapHandle<NativePqMigrationSignerHandle>(this).signP384Rolling(index, toBuffer(payload, 'payload')))
  }
  signP384Transition(index: number, payload: ByteLike, nextAlg: number, nextHash: ByteLike): Buffer {
    return nativeCall(() => unwrapHandle<NativePqMigrationSignerHandle>(this).signP384Transition(index, toBuffer(payload, 'payload'), nextAlg, toBuffer(nextHash, 'nextHash')))
  }
  signReveal(payload: ByteLike): Buffer {
    return nativeCall(() => unwrapHandle<NativePqMigrationSignerHandle>(this).signReveal(toBuffer(payload, 'payload')))
  }
  sign(payload: ByteLike): Buffer {
    return nativeCall(() => unwrapHandle<NativePqMigrationSignerHandle>(this).sign(toBuffer(payload, 'payload')))
  }
  signH160Binding(genesisHash: ByteLike, h160: ByteLike): Buffer {
    return nativeCall(() => unwrapHandle<NativePqMigrationSignerHandle>(this).signH160Binding(toBuffer(genesisHash, 'genesisHash'), toBuffer(h160, 'h160')))
  }
}

interface MigrationSignerHandle {
  readonly address: Buffer
  readonly boundAddress: Buffer
  readonly publicKey: Buffer
  readonly signatureVersion: number
  sign(payload: Buffer): Buffer
}
interface MigrationKeypairHandle<S extends MigrationSignerHandle> {
  readonly publicKey: Buffer
  readonly pqSeedBytes: Buffer
  signEcBinding(genesisHash: Buffer, account: Buffer): Buffer
  signer(boundAddress: Buffer): S
  save(path: string, password: string, boundAddress: Buffer, overwrite?: boolean | null): void
}

export interface FixedPqMigrationSigner {
  readonly address: Buffer
  readonly boundAddress: Buffer
  readonly publicKey: Buffer
  readonly signatureVersion: number
  sign(payload: ByteLike): Buffer
}
export interface FixedPqMigrationKeypair {
  readonly publicKey: Buffer
  readonly pqSeedBytes: Buffer
  signEcBinding(genesisHash: ByteLike, account: ByteLike): Buffer
  signer(boundAddress: ByteLike): FixedPqMigrationSigner
  save(path: string, password: string, boundAddress: ByteLike, overwrite?: boolean): void
}

function makeFixedMigrationPair<S extends MigrationSignerHandle, K extends MigrationKeypairHandle<S>>(
  nativeKeypair: {
    generate(): K
    fromMiniSecret(miniSecret: Buffer): K
    fromMnemonic(mnemonic: string, password?: string | null): K
    fromPqSeed(seed: Buffer): K
    load(path: string, password: string, boundAddress?: Buffer | null): { readonly keypair: K; readonly boundAddress: Buffer }
  },
  nativeSigner: { fromKeyfile(path: string, password: string, boundAddress: Buffer): S },
) {
  class Signer implements FixedPqMigrationSigner {
    private constructor() {}
    static fromKeyfile(path: string, password: string, boundAddress: ByteLike): FixedPqMigrationSigner {
      return wrapHandle(Signer, nativeCall(() => nativeSigner.fromKeyfile(path, password, toBuffer(boundAddress, 'boundAddress'))))
    }
    get address(): Buffer { return unwrapHandle<S>(this).address }
    get boundAddress(): Buffer { return unwrapHandle<S>(this).boundAddress }
    get publicKey(): Buffer { return unwrapHandle<S>(this).publicKey }
    get signatureVersion(): number { return unwrapHandle<S>(this).signatureVersion }
    sign(payload: ByteLike): Buffer { return nativeCall(() => unwrapHandle<S>(this).sign(toBuffer(payload, 'payload'))) }
  }
  class Keypair implements FixedPqMigrationKeypair {
    private constructor() {}
    static generate(): FixedPqMigrationKeypair { return wrapHandle(Keypair, nativeCall(() => nativeKeypair.generate())) }
    static fromMiniSecret(miniSecret: ByteLike): FixedPqMigrationKeypair {
      return wrapHandle(Keypair, nativeCall(() => nativeKeypair.fromMiniSecret(toBuffer(miniSecret, 'miniSecret'))))
    }
    static fromMnemonic(mnemonic: string, password?: string | null): FixedPqMigrationKeypair {
      return wrapHandle(Keypair, nativeCall(() => nativeKeypair.fromMnemonic(mnemonic, password)))
    }
    static fromPqSeed(seed: ByteLike): FixedPqMigrationKeypair {
      return wrapHandle(Keypair, nativeCall(() => nativeKeypair.fromPqSeed(toBuffer(seed, 'seed'))))
    }
    static load(path: string, password: string, boundAddress?: ByteLike | null): LoadedPqMigrationKeypair<FixedPqMigrationKeypair> {
      const loaded = nativeCall(() => nativeKeypair.load(path, password, boundAddress == null ? undefined : toBuffer(boundAddress, 'boundAddress')))
      return { keypair: wrapHandle(Keypair, loaded.keypair), boundAddress: loaded.boundAddress }
    }
    get publicKey(): Buffer { return unwrapHandle<K>(this).publicKey }
    get pqSeedBytes(): Buffer { return unwrapHandle<K>(this).pqSeedBytes }
    signEcBinding(genesisHash: ByteLike, account: ByteLike): Buffer {
      return nativeCall(() => unwrapHandle<K>(this).signEcBinding(toBuffer(genesisHash, 'genesisHash'), toBuffer(account, 'account')))
    }
    signer(boundAddress: ByteLike): FixedPqMigrationSigner {
      return wrapHandle(Signer, nativeCall(() => unwrapHandle<K>(this).signer(toBuffer(boundAddress, 'boundAddress'))))
    }
    save(path: string, password: string, boundAddress: ByteLike, overwrite = false): void {
      nativeCall(() => unwrapHandle<K>(this).save(path, password, toBuffer(boundAddress, 'boundAddress'), overwrite))
    }
  }
  return { Keypair, Signer }
}

const slhMigration = makeFixedMigrationPair<NativeSlhPqMigrationSignerHandle, NativeSlhPqMigrationKeypairHandle>(
  native.NativeSlhPqMigrationKeypair as {
    generate(): NativeSlhPqMigrationKeypairHandle
    fromMiniSecret(miniSecret: Buffer): NativeSlhPqMigrationKeypairHandle
    fromMnemonic(mnemonic: string, password?: string | null): NativeSlhPqMigrationKeypairHandle
    fromPqSeed(seed: Buffer): NativeSlhPqMigrationKeypairHandle
    load(path: string, password: string, boundAddress?: Buffer | null): NativeLoadedSlhPqKeypairHandle
  },
  native.NativeSlhPqMigrationSigner,
)
export const SlhPqMigrationKeypair = slhMigration.Keypair
export const SlhPqMigrationSigner = slhMigration.Signer
export type SlhPqMigrationKeypair = FixedPqMigrationKeypair
export type SlhPqMigrationSigner = FixedPqMigrationSigner

const mldsa44Migration = makeFixedMigrationPair<NativeMlDsa44PqMigrationSignerHandle, NativeMlDsa44PqMigrationKeypairHandle>(
  native.NativeMlDsa44PqMigrationKeypair as {
    generate(): NativeMlDsa44PqMigrationKeypairHandle
    fromMiniSecret(miniSecret: Buffer): NativeMlDsa44PqMigrationKeypairHandle
    fromMnemonic(mnemonic: string, password?: string | null): NativeMlDsa44PqMigrationKeypairHandle
    fromPqSeed(seed: Buffer): NativeMlDsa44PqMigrationKeypairHandle
    load(path: string, password: string, boundAddress?: Buffer | null): NativeLoadedMlDsa44PqKeypairHandle
  },
  native.NativeMlDsa44PqMigrationSigner,
)
export const MlDsa44PqMigrationKeypair = mldsa44Migration.Keypair
export const MlDsa44PqMigrationSigner = mldsa44Migration.Signer
export type MlDsa44PqMigrationKeypair = FixedPqMigrationKeypair
export type MlDsa44PqMigrationSigner = FixedPqMigrationSigner

export const PQ_PROVER_ENABLED = nativeCall(() => native.pqProverEnabled())
export function pqProverEnabled(): boolean { return nativeCall(() => native.pqProverEnabled()) }
export function pqMigrationSignatureVersion(): number { return nativeCall(() => native.pqMigrationSignatureVersion()) }
export function pqSlhMigrationSignatureVersion(): number { return nativeCall(() => native.pqSlhMigrationSignatureVersion()) }
export function pqMlDsa44SignatureVersion(): number { return nativeCall(() => native.pqMlDsa44SignatureVersion()) }

export function verifyPqTransaction(publicKey: ByteLike, payload: ByteLike, signature: ByteLike): boolean {
  return nativeCall(() => native.verifyPqTransaction(toBuffer(publicKey, 'publicKey'), toBuffer(payload, 'payload'), toBuffer(signature, 'signature')))
}
export function verifySlhPqTransaction(publicKey: ByteLike, payload: ByteLike, signature: ByteLike): boolean {
  return nativeCall(() => native.verifySlhPqTransaction(toBuffer(publicKey, 'publicKey'), toBuffer(payload, 'payload'), toBuffer(signature, 'signature')))
}
export function verifyMlDsa44PqTransaction(publicKey: ByteLike, payload: ByteLike, signature: ByteLike): boolean {
  return nativeCall(() => native.verifyMlDsa44PqTransaction(toBuffer(publicKey, 'publicKey'), toBuffer(payload, 'payload'), toBuffer(signature, 'signature')))
}
export function verifyP384RollingSignature(publicKey: ByteLike, signature: ByteLike, payload: ByteLike, next: ByteLike): boolean {
  return nativeCall(() => native.verifyP384RollingSignature(toBuffer(publicKey, 'publicKey'), toBuffer(signature, 'signature'), toBuffer(payload, 'payload'), toBuffer(next, 'next')))
}
export function verifyP384TransitionSignature(publicKey: ByteLike, signature: ByteLike, payload: ByteLike, nextAlg: number, nextHash: ByteLike): boolean {
  return nativeCall(() => native.verifyP384TransitionSignature(toBuffer(publicKey, 'publicKey'), toBuffer(signature, 'signature'), toBuffer(payload, 'payload'), nextAlg, toBuffer(nextHash, 'nextHash')))
}

export function miniSecretFromMnemonic(mnemonic: string, password?: string | null): Buffer {
  return nativeCall(() => native.miniSecretFromMnemonic(mnemonic, password))
}
export function derivePqSeed(miniSecret: ByteLike): Buffer {
  return nativeCall(() => native.derivePqSeed(toBuffer(miniSecret, 'miniSecret')))
}
export function deriveSlhPqSeed(miniSecret: ByteLike): Buffer {
  return nativeCall(() => native.deriveSlhPqSeed(toBuffer(miniSecret, 'miniSecret')))
}
export function deriveMlDsa44Seed(miniSecret: ByteLike): Buffer {
  return nativeCall(() => native.deriveMlDsa44Seed(toBuffer(miniSecret, 'miniSecret')))
}
export function deriveSubstrateSuriAddress(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Buffer {
  return nativeCall(() => native.deriveSubstrateSuriAddress(mnemonic, password, suriPath, classicalScheme))
}
export function deriveSubstrateSuriPqSeed(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Buffer {
  return nativeCall(() => native.deriveSubstrateSuriPqSeed(mnemonic, password, suriPath, classicalScheme))
}
export function bip39SeedFromMnemonic(phrase: string, passphrase?: string | null): Buffer {
  return nativeCall(() => native.bip39SeedFromMnemonic(phrase, passphrase))
}
export function parseBip32Path(path: string): number[] { return nativeCall(() => native.parseBip32Path(path)) }
export function ledgerPath(account?: number | null, index?: number | null): number[] { return nativeCall(() => native.ledgerPath(account, index)) }
export function defaultEvmPath(index?: number | null): number[] { return nativeCall(() => native.defaultEvmPath(index)) }
export function deriveLedgerAddress(seed: ByteLike, path: number[]): Buffer { return nativeCall(() => native.deriveLedgerAddress(toBuffer(seed, 'seed'), path)) }
export function deriveEvmAddress(seed: ByteLike, path: number[]): Buffer { return nativeCall(() => native.deriveEvmAddress(toBuffer(seed, 'seed'), path)) }
export function deriveLedgerPqSeed(seed: ByteLike, path: number[]): Buffer { return nativeCall(() => native.deriveLedgerPqSeed(toBuffer(seed, 'seed'), path)) }
export function deriveEvmPqSeed(seed: ByteLike, path: number[]): Buffer { return nativeCall(() => native.deriveEvmPqSeed(toBuffer(seed, 'seed'), path)) }
export function deriveLedgerHashedV1Seed(seed: ByteLike, path: number[]): Buffer { return nativeCall(() => native.deriveLedgerHashedV1Seed(toBuffer(seed, 'seed'), path)) }
export function deriveEvmHashedV1Seed(seed: ByteLike, path: number[]): Buffer { return nativeCall(() => native.deriveEvmHashedV1Seed(toBuffer(seed, 'seed'), path)) }

export function pqConsensusKeysDecode(data: ByteLike): NativePqConsensusKeys {
  return nativeCall(() => native.pqConsensusKeysDecode(toBuffer(data, 'data')))
}
export function pqConsensusKeysDecodeForScheme(data: ByteLike, scheme: string): NativePqConsensusKeys {
  return nativeCall(() => native.pqConsensusKeysDecodeForScheme(toBuffer(data, 'data'), scheme))
}

export function evmPath(index: number): string { return nativeCall(() => native.evmPath(index)) }
export function evmBindMessage(genesisHash: ByteLike, address: ByteLike, pqPublic: ByteLike): string {
  return nativeCall(() => native.evmBindMessage(toBuffer(genesisHash, 'genesisHash'), toBuffer(address, 'address'), toBuffer(pqPublic, 'pqPublic')))
}
export function evmCommitmentBindMessage(genesisHash: ByteLike, address: ByteLike, alg: number, commitment: ByteLike): Buffer {
  return nativeCall(() => native.evmCommitmentBindMessage(toBuffer(genesisHash, 'genesisHash'), toBuffer(address, 'address'), alg, toBuffer(commitment, 'commitment')))
}
export function evmH160FromPublicKey(publicKey: ByteLike): Buffer { return nativeCall(() => native.evmH160FromPublicKey(toBuffer(publicKey, 'publicKey'))) }
export function evmH160FromPrivateKey(privateKey: ByteLike): Buffer { return nativeCall(() => native.evmH160FromPrivateKey(toBuffer(privateKey, 'privateKey'))) }
export function evmMappedAccount(address: ByteLike): Buffer { return nativeCall(() => native.evmMappedAccount(toBuffer(address, 'address'))) }
export function evmPrivateKeyFromMnemonic(mnemonic: string, path?: string | null, passphrase?: string | null): Buffer {
  return nativeCall(() => native.evmPrivateKeyFromMnemonic(mnemonic, path, passphrase))
}
export function evmPqKeyFromMnemonic(mnemonic: string, path?: string | null, passphrase?: string | null): PqMigrationKeypair {
  return wrapHandle(PqMigrationKeypair, nativeCall(() => native.evmPqKeyFromMnemonic(mnemonic, path, passphrase)))
}
export function evmCommitmentSignatureFromPrivateKey(privateKey: ByteLike, genesisHash: ByteLike, address: ByteLike, publicKey: ByteLike, keyAlg?: number | null): Buffer {
  return nativeCall(() => native.evmCommitmentSignatureFromPrivateKey(toBuffer(privateKey, 'privateKey'), toBuffer(genesisHash, 'genesisHash'), toBuffer(address, 'address'), toBuffer(publicKey, 'publicKey'), keyAlg))
}
export function evmBindFromMnemonic(mnemonic: string, genesisHash: ByteLike, path?: string | null, passphrase?: string | null): NativeEvmPqDerivation {
  return nativeCall(() => native.evmBindFromMnemonic(mnemonic, toBuffer(genesisHash, 'genesisHash'), path, passphrase))
}
export function evmBindFromPrivateKey(privateKey: ByteLike, pqKey: PqMigrationKeypair, genesisHash: ByteLike): NativeEvmPqDerivation {
  return nativeCall(() => native.evmBindFromPrivateKey(toBuffer(privateKey, 'privateKey'), unwrapHandle<NativePqMigrationKeypairHandle>(pqKey), toBuffer(genesisHash, 'genesisHash')))
}

type PqProverFunctionName =
  | 'migrateProof'
  | 'proveMnemonicMigration'
  | 'proveLedgerMigration'
  | 'proveEvmMigration'
  | 'proveLedgerMnemonicMigration'
  | 'proveEvmMnemonicMigration'

function requirePqProver<K extends PqProverFunctionName>(name: K): NonNullable<(typeof native)[K]> {
  const fn = native[name]
  if (!PQ_PROVER_ENABLED || typeof fn !== 'function') {
    throw new CryptoError(
      `PQ migration proving (${name}) is not supported on this platform (${process.platform}-${process.arch}); check PQ_PROVER_ENABLED or pqProverEnabled() before calling.`,
    )
  }
  return fn as NonNullable<(typeof native)[K]>
}

export function migrateProof(miniSecret: ByteLike, pqPublic: ByteLike, keyAlg: number, genesisHash: ByteLike, classicalScheme?: number | null): Promise<unknown> {
  return nativeAsync(() => requirePqProver('migrateProof')(toBuffer(miniSecret, 'miniSecret'), toBuffer(pqPublic, 'pqPublic'), keyAlg, toBuffer(genesisHash, 'genesisHash'), classicalScheme))
}
export function proveMnemonicMigration(mnemonic: string, pqPublic: ByteLike, keyAlg: number, genesisHash: ByteLike, password?: string | null, suriPath?: string | null, expectedAddress?: ByteLike | null, classicalScheme?: number | null): Promise<unknown> {
  return nativeAsync(() => requirePqProver('proveMnemonicMigration')(mnemonic, toBuffer(pqPublic, 'pqPublic'), keyAlg, toBuffer(genesisHash, 'genesisHash'), password, suriPath, expectedAddress == null ? undefined : toBuffer(expectedAddress, 'expectedAddress'), classicalScheme))
}
export function proveLedgerMigration(seed: ByteLike, path: number[], addr: ByteLike, pqPublic: ByteLike, keyAlg: number, genesisHash: ByteLike): Promise<unknown> {
  return nativeAsync(() => requirePqProver('proveLedgerMigration')(toBuffer(seed, 'seed'), path, toBuffer(addr, 'addr'), toBuffer(pqPublic, 'pqPublic'), keyAlg, toBuffer(genesisHash, 'genesisHash')))
}
export function proveEvmMigration(seed: ByteLike, path: number[], addr: ByteLike, pqPublic: ByteLike, keyAlg: number, genesisHash: ByteLike): Promise<unknown> {
  return nativeAsync(() => requirePqProver('proveEvmMigration')(toBuffer(seed, 'seed'), path, toBuffer(addr, 'addr'), toBuffer(pqPublic, 'pqPublic'), keyAlg, toBuffer(genesisHash, 'genesisHash')))
}
export function proveLedgerMnemonicMigration(mnemonic: string, path: number[], addr: ByteLike, pqPublic: ByteLike, keyAlg: number, genesisHash: ByteLike, passphrase?: string | null): Promise<unknown> {
  return nativeAsync(() => requirePqProver('proveLedgerMnemonicMigration')(mnemonic, path, toBuffer(addr, 'addr'), toBuffer(pqPublic, 'pqPublic'), keyAlg, toBuffer(genesisHash, 'genesisHash'), passphrase))
}
export function proveEvmMnemonicMigration(mnemonic: string, path: number[], addr: ByteLike, pqPublic: ByteLike, keyAlg: number, genesisHash: ByteLike, passphrase?: string | null): Promise<unknown> {
  return nativeAsync(() => requirePqProver('proveEvmMnemonicMigration')(mnemonic, path, toBuffer(addr, 'addr'), toBuffer(pqPublic, 'pqPublic'), keyAlg, toBuffer(genesisHash, 'genesisHash'), passphrase))
}
