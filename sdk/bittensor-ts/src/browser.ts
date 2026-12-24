export { SubmissionUncertainError, SubmissionNotSentError } from './transport'
import { evaluatePolicyWith, policyEvaluate as defaultPolicyEvaluate } from './policy'
import { configurePolicyWasm, getPolicyWasm } from './policy-wasm'

// M12: browser entrypoints prefer explicit browser WASM policy when configured via
// `initBrowser()`, without hijacking ordinary Node SDK `index.ts` native policy evaluation.
export function policyEvaluate(operation: string, input: string): string {
  const wasm = getPolicyWasm()
  if (wasm) return wasm(operation, input)
  return defaultPolicyEvaluate(operation, input)
}

export function evaluatePolicy<T = unknown>(operation: string, input: unknown): T {
  return evaluatePolicyWith(policyEvaluate, operation, input)
}
import type {
  ModuleError,
  ScaleValue,
} from './types'
import { createHttpAuth } from './http-auth'
import { createServices } from './services'
import { createEvmAddressUtilities } from './evm'
import { createTimelock } from './timelock-workflow'
import { hexBytes } from './portable'
import type {
  RustEpochScheduleState,
  RustKeypairKind,
  RustKeypairMetadata,
  RustKeypairPublic,
  RustKeypairSignOptions,
  RustMapPair,
  RustMetadataIr,
  RustMultisigAccount,
  RustPayloadParts,
  RustRuntimeApiMap,
  RustRuntimePublic,
  RustSignedExtrinsic,
  RustSignedExtrinsicParams,
  RustStorageChange,
  RustStorageEntry,
  RustSubstrateKeyType,
  RustTransactionParams,
} from './rust-bindings'

export const CRYPTO_ED25519 = 0
export const CRYPTO_SR25519 = 1
export const CRYPTO_ECDSA = 2
export const DEFAULT_SS58_FORMAT = 42

export type BrowserByteLike = Uint8Array | ArrayBuffer | ArrayBufferView
export type BrowserMessage = string | BrowserByteLike
export type BrowserIntegerLike = number | bigint
export type SubstrateKeyType = RustSubstrateKeyType
export type KeypairKind = RustKeypairKind
export interface KeypairMetadata extends RustKeypairMetadata {}
export interface KeypairSignOptions extends RustKeypairSignOptions {}
export interface BrowserStorageEntry extends RustStorageEntry<Uint8Array> {}
export interface BrowserStorageChange extends RustStorageChange {}
export interface BrowserMapPair<K = ScaleValue, V = ScaleValue> extends RustMapPair<K, V> {}
export interface BrowserPayloadParts extends RustPayloadParts<Uint8Array> {}
export interface BrowserTransactionParams
  extends RustTransactionParams<BrowserByteLike, BrowserIntegerLike> {}
export interface BrowserSignedExtrinsicParams
  extends RustSignedExtrinsicParams<BrowserIntegerLike> {}
export interface BrowserSignedExtrinsic extends RustSignedExtrinsic<Uint8Array> {}
export interface BrowserMultisigAccount extends RustMultisigAccount<Uint8Array> {}
export interface BrowserEpochScheduleState
  extends RustEpochScheduleState<BrowserIntegerLike> {}
export interface BrowserEpochScheduleResult {
  ok: boolean
  block?: bigint | null
  error?: string | null
}
export interface BrowserEvmPqDerivation {
  h160: Uint8Array
  mappedAccount: Uint8Array
  pqPublic: Uint8Array
  ethSignature: Uint8Array
  pqSignature: Uint8Array
}
export interface BrowserWasmP384RollingKeypair {
  readonly publicKey: Uint8Array
  readonly commitment: Uint8Array
  readonly index: number
  sign(payload: Uint8Array): Uint8Array
  signTransition(payload: Uint8Array, nextAlg: number, nextHash: Uint8Array): Uint8Array
  nextKeypair(): BrowserWasmP384RollingKeypair
}
export interface BrowserWasmP384RollingKeypairConstructor {
  fromPqSeed(pqSeed: Uint8Array, index: number): BrowserWasmP384RollingKeypair
  fromMiniSecret(miniSecret: Uint8Array, index: number): BrowserWasmP384RollingKeypair
  fromSeed(seed: Uint8Array, index: number): BrowserWasmP384RollingKeypair
  recover(seed: Uint8Array, commitment: Uint8Array, scanLimit: number): BrowserWasmP384RollingKeypair
  recoverFrom(seed: Uint8Array, expectedCommitment: Uint8Array, startIndex: number, maxSteps: number): BrowserWasmP384RollingKeypair | undefined
}
export interface BrowserWasmPqMigrationKeypair {
  readonly publicKey: Uint8Array
  readonly pqSeedBytes: Uint8Array
  p384RollingKeypair(index: number): BrowserWasmP384RollingKeypair
  recoverP384Rolling(expectedCommitment: Uint8Array, startIndex?: number | null, maxSteps?: number | null): BrowserWasmP384RollingKeypair | undefined
  signEcBinding(genesisHash: Uint8Array, account: Uint8Array): Uint8Array
  signer(boundAddress: Uint8Array): BrowserWasmPqMigrationSigner
}
export interface BrowserWasmPqMigrationKeypairConstructor {
  generate(): BrowserWasmPqMigrationKeypair
  fromMiniSecret(miniSecret: Uint8Array): BrowserWasmPqMigrationKeypair
  fromMnemonic(mnemonic: string, password?: string | null): BrowserWasmPqMigrationKeypair
  fromPqSeed(seed: Uint8Array): BrowserWasmPqMigrationKeypair
}
export interface BrowserWasmPqMigrationSigner {
  readonly address: Uint8Array
  readonly boundAddress: Uint8Array
  readonly publicKey: Uint8Array
  readonly pqSeed: Uint8Array
  readonly signatureVersion: number
  p384RollingKeypair(index: number): BrowserWasmP384RollingKeypair
  recoverP384Rolling(expectedCommitment: Uint8Array, startIndex?: number | null, maxSteps?: number | null): BrowserWasmP384RollingKeypair | undefined
  signP384Rolling(index: number, payload: Uint8Array): Uint8Array
  signP384Transition(index: number, payload: Uint8Array, nextAlg: number, nextHash: Uint8Array): Uint8Array
  signReveal(payload: Uint8Array): Uint8Array
  sign(payload: Uint8Array): Uint8Array
  signH160Binding(genesisHash: Uint8Array, h160: Uint8Array): Uint8Array
}
export interface BrowserWasmFixedPqMigrationKeypair {
  readonly publicKey: Uint8Array
  readonly pqSeedBytes: Uint8Array
  signEcBinding(genesisHash: Uint8Array, account: Uint8Array): Uint8Array
  signer(boundAddress: Uint8Array): BrowserWasmFixedPqMigrationSigner
}
export interface BrowserWasmFixedPqMigrationKeypairConstructor {
  generate(): BrowserWasmFixedPqMigrationKeypair
  fromMiniSecret(miniSecret: Uint8Array): BrowserWasmFixedPqMigrationKeypair
  fromMnemonic(mnemonic: string, password?: string | null): BrowserWasmFixedPqMigrationKeypair
  fromPqSeed(seed: Uint8Array): BrowserWasmFixedPqMigrationKeypair
}
export interface BrowserWasmFixedPqMigrationSigner {
  readonly address: Uint8Array
  readonly boundAddress: Uint8Array
  readonly publicKey: Uint8Array
  readonly signatureVersion: number
  sign(payload: Uint8Array): Uint8Array
}
export type BrowserRuntimeApiMap = RustRuntimeApiMap
export type BrowserMetadataIr = RustMetadataIr

export interface BrowserWasmModule {
  policyEvaluate(operation: string, input: string): string
  decodeReceivingAddress(address: string): Uint8Array
  encodeReceivingAddress(descriptor: Uint8Array): string
  verifyAuthorization(proof: Uint8Array, payload: Uint8Array, descriptor: Uint8Array, generation: bigint, commitment: Uint8Array, account?: Uint8Array | null): boolean
  rejectsLegacyPublicKeys(account: Uint8Array): boolean
  hashedV1AlgByte(cryptoType: number): number
  deriveHashedV1MigrationSeed(miniSecret: Uint8Array): Uint8Array
  scopeHashedV1MigrationSeed(seed: Uint8Array, account: Uint8Array, genesis: Uint8Array, algorithm: number): Uint8Array
  deriveSubstrateSuriHashedV1Seed(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Uint8Array
  pqMigrationSignatureVersion(): number
  pqSlhMigrationSignatureVersion(): number
  pqMlDsa44SignatureVersion(): number
  verifyPqTransaction(publicKey: Uint8Array, payload: Uint8Array, signature: Uint8Array): boolean
  verifySlhPqTransaction(publicKey: Uint8Array, payload: Uint8Array, signature: Uint8Array): boolean
  verifyMlDsa44PqTransaction(publicKey: Uint8Array, payload: Uint8Array, signature: Uint8Array): boolean
  verifyP384RollingSignature(publicKey: Uint8Array, signature: Uint8Array, payload: Uint8Array, next: Uint8Array): boolean
  verifyP384TransitionSignature(publicKey: Uint8Array, signature: Uint8Array, payload: Uint8Array, nextAlg: number, nextHash: Uint8Array): boolean
  miniSecretFromMnemonic(mnemonic: string, password?: string | null): Uint8Array
  derivePqSeed(miniSecret: Uint8Array): Uint8Array
  deriveSlhPqSeed(miniSecret: Uint8Array): Uint8Array
  deriveMlDsa44Seed(miniSecret: Uint8Array): Uint8Array
  deriveSubstrateSuriAddress(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Uint8Array
  deriveSubstrateSuriPqSeed(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Uint8Array
  bip39SeedFromMnemonic(phrase: string, passphrase?: string | null): Uint8Array
  parseBip32Path(path: string): Uint32Array
  ledgerPath(account?: number | null, index?: number | null): Uint32Array
  defaultEvmPath(index?: number | null): Uint32Array
  deriveLedgerAddress(seed: Uint8Array, path: Uint32Array): Uint8Array
  deriveEvmAddress(seed: Uint8Array, path: Uint32Array): Uint8Array
  deriveLedgerPqSeed(seed: Uint8Array, path: Uint32Array): Uint8Array
  deriveEvmPqSeed(seed: Uint8Array, path: Uint32Array): Uint8Array
  deriveLedgerHashedV1Seed(seed: Uint8Array, path: Uint32Array): Uint8Array
  deriveEvmHashedV1Seed(seed: Uint8Array, path: Uint32Array): Uint8Array
  evmBindFromMnemonic(mnemonic: string, genesisHash: Uint8Array, path?: string | null, passphrase?: string | null): BrowserEvmPqDerivation
  evmBindFromPrivateKey(privateKey: Uint8Array, pqKey: BrowserWasmPqMigrationKeypair, genesisHash: Uint8Array): BrowserEvmPqDerivation
  evmPqKeyFromMnemonic(mnemonic: string, path?: string | null, passphrase?: string | null): BrowserWasmPqMigrationKeypair
  evmCommitmentBindMessage(genesisHash: Uint8Array, address: Uint8Array, alg: number, commitment: Uint8Array): Uint8Array
  evmCommitmentSignatureFromPrivateKey(privateKey: Uint8Array, genesisHash: Uint8Array, address: Uint8Array, publicKey: Uint8Array, keyAlg?: number | null): Uint8Array
  evmH160FromPrivateKey(privateKey: Uint8Array): Uint8Array
  evmH160FromPublicKey(publicKey: Uint8Array): Uint8Array
  evmMappedAccount(address: Uint8Array): Uint8Array
  evmBindMessage(genesisHash: Uint8Array, address: Uint8Array, pqPublic: Uint8Array): string
  evmPath(index: number): string
  epochShouldRun(state: BrowserEpochScheduleState, block: BrowserIntegerLike): boolean
  epochCurrentPreRunCoinbase(state: BrowserEpochScheduleState, block: BrowserIntegerLike): bigint
  epochCurrentWithLookahead(state: BrowserEpochScheduleState, block: BrowserIntegerLike): bigint
  epochSimulateRunCoinbase(state: BrowserEpochScheduleState, block: BrowserIntegerLike): BrowserEpochScheduleState
  epochAdvanceBlocks(state: BrowserEpochScheduleState, start: BrowserIntegerLike, end: BrowserIntegerLike): BrowserEpochScheduleState
  epochPredictFirstRevealBlock(state: BrowserEpochScheduleState, revealPeriodEpochs: BrowserIntegerLike): bigint
  epochPredictFirstRevealBlockResult(state: BrowserEpochScheduleState, revealPeriodEpochs: BrowserIntegerLike): BrowserEpochScheduleResult
  storagePrefixFor(pallet: string, item: string): Uint8Array
  blake2_256(data: Uint8Array): Uint8Array
  decodeOptionalOpaqueMetadata(data: Uint8Array): Uint8Array | undefined
  default?: () => Promise<unknown> | unknown
  coreVersion(): string
  Keypair: BrowserWasmKeypairConstructor
  Runtime: BrowserWasmRuntimeConstructor
  P384RollingKeypair: BrowserWasmP384RollingKeypairConstructor
  PqMigrationKeypair: BrowserWasmPqMigrationKeypairConstructor
  PqMigrationSigner: { readonly prototype: BrowserWasmPqMigrationSigner }
  SlhPqMigrationKeypair: BrowserWasmFixedPqMigrationKeypairConstructor
  SlhPqMigrationSigner: { readonly prototype: BrowserWasmFixedPqMigrationSigner }
  MlDsa44PqMigrationKeypair: BrowserWasmFixedPqMigrationKeypairConstructor
  MlDsa44PqMigrationSigner: { readonly prototype: BrowserWasmFixedPqMigrationSigner }
  CryptoType: {
    Ed25519: number
    Sr25519: number
    Ecdsa: number
  }
  verifySignature(
    message: BrowserMessage,
    signature: Uint8Array,
    ss58Address: string,
    cryptoType?: number,
  ): boolean
  ss58Decode(ss58Address: string): Uint8Array
  verifyStrict(message: BrowserMessage, signature: Uint8Array, ss58Address: string, cryptoType?: number): boolean
  encodePasswordForEnvironment(name: string, password: string): string
  decodePasswordFromEnvironment(name: string, value: string): string
  ss58Encode(publicKey: Uint8Array, ss58Format?: number): string
  accountIdFromEcdsaPublic(publicKey: Uint8Array): Uint8Array
  ss58FromEcdsaPublic(publicKey: Uint8Array, ss58Format?: number): string
  metadataDigest(
    metadataBytes: Uint8Array,
    specVersion: number,
    specName: string,
    base58Prefix?: number,
    decimals?: number,
    tokenSymbol?: string,
  ): Uint8Array
  generateExtrinsicProof(
    callData: Uint8Array,
    includedInExtrinsic: Uint8Array,
    includedInSignedData: Uint8Array,
    metadataBytes: Uint8Array,
    specVersion: number,
    specName: string,
    base58Prefix?: number,
    decimals?: number,
    tokenSymbol?: string,
  ): Uint8Array
  getEncryptedCommitment(
    data: string,
    blocksUntilReveal: BrowserIntegerLike,
    blockTime?: number,
  ): [Uint8Array, number]
  getEncryptedCommitV2(
    uids: Uint16Array,
    weights: Uint16Array,
    versionKey: BrowserIntegerLike,
    lastEpochBlock: BrowserIntegerLike,
    pendingEpochAt: BrowserIntegerLike,
    subnetEpochIndex: BrowserIntegerLike,
    tempo: number,
    blocksSinceLastStep: BrowserIntegerLike,
    currentBlock: BrowserIntegerLike,
    subnetRevealPeriodEpochs: BrowserIntegerLike,
    blockTime: number,
    hotkey: Uint8Array,
  ): [Uint8Array, number]
  encrypt(data: Uint8Array, nBlocks: BrowserIntegerLike, blockTime?: number): [Uint8Array, number]
  encryptAtRound(data: Uint8Array, revealRound: BrowserIntegerLike): [Uint8Array, number]
  revealRound(encryptedData: Uint8Array): number
  innerCiphertext(encryptedData: Uint8Array): Uint8Array
  decryptWithSignature(encryptedData: Uint8Array, signatureHex: string): Uint8Array
  encryptMlkem768(
    publicKey: Uint8Array,
    plaintext: Uint8Array,
    includeKeyHash?: boolean,
  ): Uint8Array
  mlkemKdfId(): Uint8Array
  eraBirth(period: BrowserIntegerLike, current: BrowserIntegerLike): number
  multisigAccountId(signatories: Uint8Array[], threshold: number, safe?: boolean): [Uint8Array, Uint8Array[]]
}

export interface BrowserWasmKeypair {
  hashedDescriptor(): Uint8Array
  hashedCurrentCommitment(): Uint8Array
  hashedReceivingAddress(): string
  signHashed(payload: Uint8Array): Uint8Array
  dummyAuthorization(): Uint8Array
  readonly accountType: string
  readonly signingScheme: string
  publicOnly(): BrowserWasmKeypair
  atGeneration(generation: bigint): BrowserWasmKeypair
  authorizationGeneration(): bigint
  authorizationDescriptor(): Uint8Array
  authorizationPublicKey(): Uint8Array
  authorizationCommitment(generation: bigint): Uint8Array
  authorizationCurrentCommitment(): Uint8Array
  authorizationNextCommitment(): Uint8Array
  receivingAddress(): string
  signAuthorization(payload: Uint8Array): Uint8Array
  pqProfile(): number
  withMigratedAccount(account: Uint8Array): BrowserWasmKeypair
  readonly migratedAccountId?: Uint8Array | null
  readonly cryptoType: number
  readonly kind: KeypairKind
  readonly publicKey: Uint8Array
  readonly ss58Address: string
  readonly ss58Format: number
  derive(path: string): BrowserWasmKeypair
  sign(message: BrowserMessage): Uint8Array
  verify(message: BrowserMessage, signature: Uint8Array): boolean
}

export interface BrowserWasmKeypairConstructor {
  fromHashedDescriptor(descriptor: Uint8Array, ss58Format?: number): BrowserWasmKeypair
  fromHashedDescriptorForAccount(descriptor: Uint8Array, account: Uint8Array, ss58Format?: number | null): BrowserWasmKeypair
  fromMigratedSeed(masterSeed: Uint8Array, account: Uint8Array, cryptoType?: number | null, ss58Format?: number | null): BrowserWasmKeypair
  new (
    ss58Address?: string | null,
    publicKey?: Uint8Array | null,
    cryptoType?: number,
    ss58Format?: number,
  ): BrowserWasmKeypair
  fromMnemonic(
    mnemonic: string,
    cryptoType?: number,
    password?: string | null,
  ): BrowserWasmKeypair
  fromSeed(seed: Uint8Array, cryptoType?: number): BrowserWasmKeypair
  fromUri(uri: string, cryptoType?: number): BrowserWasmKeypair
  fromPrivateKey(privateKey: string, cryptoType?: number): BrowserWasmKeypair
  generateMnemonic(nWords?: number): string
}

export interface BrowserWasmRuntime {
  supportsMldsaProfile(profile: number): boolean
  signerPayload(address: string, callData: Uint8Array, era: ScaleValue, nonce: BrowserIntegerLike, tip: BrowserIntegerLike, tipAssetId: BrowserIntegerLike | null, genesisHash: Uint8Array, eraBlockHash: Uint8Array, metadataHash?: Uint8Array): Record<string, unknown>
  readonly specVersion: number
  readonly transactionVersion: number
  readonly ss58Format: number
  readonly isV15: boolean
  readonly extrinsicVersion: number
  decode(typeString: string, data: Uint8Array, strict?: boolean): unknown
  batchDecode(typeStrings: string[], data: Uint8Array[]): unknown[]
  encode(typeString: string, value: ScaleValue): Uint8Array
  typeIdOf(name: string): number | undefined
  typeNameOf(id: number): string | undefined
  registryJson(): string
  composeCall(pallet: string, fn: string, params: ScaleValue): Uint8Array
  decodeCall(data: Uint8Array): unknown
  storageEntry(pallet: string, storageFunction: string): BrowserStorageEntry
  storagePrefix(pallet: string, storageFunction: string): Uint8Array
  storageKey(pallet: string, storageFunction: string, params: ScaleValue[]): Uint8Array
  storageKeyBatch(pallet: string, storageFunction: string, paramsList: ScaleValue[][]): Uint8Array[]
  decodeStorageKeyParams(
    pallet: string,
    storageFunction: string,
    key: Uint8Array,
    fixed?: number,
  ): unknown[]
  decodeMapPairs(
    pallet: string,
    storageFunction: string,
    rawKeys: Uint8Array[],
    rawValues: Uint8Array[],
    fixed?: number,
  ): Array<[unknown, unknown]>
  decodeMapChanges(
    pallet: string,
    storageFunction: string,
    changes: Array<[string, string | null]>,
    fixed?: number,
  ): Array<[unknown, unknown]>
  constant(pallet: string, name: string): unknown
  moduleError(moduleIndex: number, errorIndex: number): [string, string[]]
  signedExtensionIdentifiers(): string[]
  encodeEra(era: ScaleValue): Uint8Array
  signaturePayloadParts(
    era: ScaleValue,
    nonce: BrowserIntegerLike,
    tip: BrowserIntegerLike,
    tipAssetId: BrowserIntegerLike | null,
    genesisHash: Uint8Array,
    eraBlockHash: Uint8Array,
    metadataHash?: Uint8Array,
  ): [Uint8Array, Uint8Array]
  signaturePayload(
    callData: Uint8Array,
    era: ScaleValue,
    nonce: BrowserIntegerLike,
    tip: BrowserIntegerLike,
    tipAssetId: BrowserIntegerLike | null,
    genesisHash: Uint8Array,
    eraBlockHash: Uint8Array,
    metadataHash?: Uint8Array,
  ): Uint8Array
  encodeSignedExtrinsic(
    callData: Uint8Array,
    publicKey: Uint8Array,
    signature: Uint8Array,
    signatureVersion: number,
    era: ScaleValue,
    nonce: BrowserIntegerLike,
    tip: BrowserIntegerLike,
    tipAssetId: BrowserIntegerLike | null,
    metadataHashEnabled?: boolean,
  ): [Uint8Array, Uint8Array]
  encodePqCommitmentExtrinsic(
    callData: Uint8Array,
    publicKey: Uint8Array,
    signature: Uint8Array,
    signatureVersion: number,
    era: ScaleValue,
    nonce: BrowserIntegerLike,
    tip: BrowserIntegerLike,
    tipAssetId: BrowserIntegerLike | null,
    metadataHashEnabled?: boolean,
  ): [Uint8Array, Uint8Array]
  encodeSlhPqMigrationExtrinsic(
    callData: Uint8Array,
    publicKey: Uint8Array,
    signature: Uint8Array,
    signatureVersion: number,
    era: ScaleValue,
    nonce: BrowserIntegerLike,
    tip: BrowserIntegerLike,
    tipAssetId: BrowserIntegerLike | null,
    metadataHashEnabled?: boolean,
  ): [Uint8Array, Uint8Array]
  encodeMlDsa44PqMigrationExtrinsic(
    callData: Uint8Array,
    publicKey: Uint8Array,
    signature: Uint8Array,
    signatureVersion: number,
    era: ScaleValue,
    nonce: BrowserIntegerLike,
    tip: BrowserIntegerLike,
    tipAssetId: BrowserIntegerLike | null,
    metadataHashEnabled?: boolean,
  ): [Uint8Array, Uint8Array]
  pqSignaturePayload(
    callData: Uint8Array,
    account: Uint8Array,
    era: ScaleValue,
    nonce: BrowserIntegerLike,
    tip: BrowserIntegerLike,
    tipAssetId: BrowserIntegerLike | null,
    genesisHash: Uint8Array,
    eraBlockHash: Uint8Array,
    metadataHash?: Uint8Array,
  ): Uint8Array
  decodeExtrinsic(data: Uint8Array, strict?: boolean): unknown
  runtimeApiMap(): BrowserRuntimeApiMap
  metadataIr(): BrowserMetadataIr
}

export interface BrowserWasmRuntimeConstructor {
  new (
    metadataBytes: Uint8Array,
    specVersion: number,
    transactionVersion: number,
    ss58Format?: number,
  ): BrowserWasmRuntime
}

export type BrowserWasmLoader = () => Promise<BrowserWasmModule>

let configuredLoader: BrowserWasmLoader | undefined
let defaultBrowserWasmLoader: BrowserWasmLoader | undefined
let activeLoader: BrowserWasmLoader | undefined
let wasmPromise: Promise<BrowserWasmModule> | undefined
let loaderGeneration = 0

const metadataStore = new WeakMap<object, KeypairMetadata>()

function sanitizeMetadata(metadata: KeypairMetadata): KeypairMetadata {
  const sanitized = { ...metadata }
  delete sanitized.suri
  return sanitized
}

function defaultLoader(): Promise<BrowserWasmModule> {
  if (defaultBrowserWasmLoader == null) {
    throw new Error(
      'No browser WASM loader is configured; import the ESM entry or call configureBrowserWasm()',
    )
  }
  return defaultBrowserWasmLoader()
}

// M-4: never clobber an explicit `configureBrowserWasm()` loader or reset when the same
// default loader is re-registered (e.g. re-evaluating `dist/browser.mjs` with query tags).
export function setDefaultBrowserWasmLoader(loader: BrowserWasmLoader): void {
  if (defaultBrowserWasmLoader === loader) return
  defaultBrowserWasmLoader = loader
  if (configuredLoader != null) return
  loaderGeneration += 1
  wasmPromise = undefined
  activeLoader = undefined
  wasmSync = wasmReady
  configurePolicyWasm(undefined)
}

export function configureBrowserWasm(loader: BrowserWasmLoader): void {
  configuredLoader = loader
  loaderGeneration += 1
  wasmPromise = undefined
  activeLoader = undefined
  wasmSync = wasmReady
  configurePolicyWasm(undefined)
}

export async function initBrowser(
  loader?: BrowserWasmLoader,
): Promise<BrowserWasmModule> {
  const effectiveLoader = loader ?? configuredLoader ?? defaultLoader
  // M-4: when an explicit loader differs from the active loader, reset cached WASM state
  // so `initBrowser(customLoader)` honors the explicit loader instead of returning stale state.
  if (loader !== undefined && activeLoader !== undefined && loader !== activeLoader) {
    loaderGeneration += 1
    wasmPromise = undefined
    activeLoader = undefined
    wasmSync = wasmReady
    configurePolicyWasm(undefined)
  }
  if (wasmPromise == null) {
    const generation = loaderGeneration
    activeLoader = effectiveLoader
    wasmPromise = Promise.resolve()
      .then(() => effectiveLoader())
      .then(async (module) => {
        if (typeof module.default === 'function') {
          await module.default()
        }
        // M7: ignore obsolete completions if loader was reconfigured while awaiting.
        if (generation === loaderGeneration) {
          wasmSync = () => module
          // Only bind WASM policy when the loaded module actually provides policyEvaluate
          // (partial test/custom loaders without policyEvaluate fall back cleanly to native).
          configurePolicyWasm(
            typeof module.policyEvaluate === 'function'
              ? (operation, input) => module.policyEvaluate(operation, input)
              : undefined,
          )
        }
        return module
      })
      .catch((err) => {
        // M14: never permanently poison wasmPromise on a transient failure; allow retry.
        if (generation === loaderGeneration) {
          wasmPromise = undefined
          activeLoader = undefined
        }
        throw err
      })
  }
  return wasmPromise
}

function wasmReady(): BrowserWasmModule {
  throw new Error('Call await initBrowser() before using @bittensor/sdk/browser')
}

let wasmSync: () => BrowserWasmModule = wasmReady

export async function loadBrowser(
  loader?: BrowserWasmLoader,
): Promise<BrowserWasmModule> {
  return initBrowser(loader)
}

function toBytes(value: BrowserByteLike, name = 'value'): Uint8Array {
  if (value instanceof Uint8Array) return new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
  if (value instanceof ArrayBuffer) return new Uint8Array(value)
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
  }
  throw new TypeError(`${name} must be a Uint8Array, ArrayBuffer, or ArrayBufferView`)
}

function copyBytes(value: BrowserByteLike, name = 'value'): Uint8Array {
  return new Uint8Array(toBytes(value, name))
}

function toInteger(value: BrowserIntegerLike, name = 'value'): number {
  if (typeof value === 'bigint') {
    if (value < 0n || value > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new RangeError(`${name} must fit in a JavaScript safe integer`)
    }
    return Number(value)
  }
  if (!Number.isSafeInteger(value)) {
    throw new RangeError(`${name} must be a safe integer or bigint`)
  }
  return value
}

function keyTypeForCryptoType(cryptoType: number): SubstrateKeyType {
  return walletType(cryptoType)
}

function copyStorageEntry(entry: BrowserStorageEntry): BrowserStorageEntry {
  return {
    ...entry,
    paramTypes: entry.paramTypes.slice(),
    paramTypeIds: entry.paramTypeIds?.slice() ?? [],
    paramHashers: entry.paramHashers.slice(),
    defaultBytes: copyBytes(entry.defaultBytes, 'defaultBytes'),
  }
}

function copyByteList(values: Uint8Array[]): Uint8Array[] {
  return values.map((value) => copyBytes(value))
}

function toUint16Array(values: number[], name: string): Uint16Array {
  const output = new Uint16Array(values.length)
  for (let i = 0; i < values.length; i += 1) {
    const value = values[i]
    if (!Number.isInteger(value) || value < 0 || value > 0xffff) {
      throw new RangeError(`${name}[${i}] must be an unsigned 16-bit integer`)
    }
    output[i] = value
  }
  return output
}

function mapPairs<K, V>(pairs: Array<[unknown, unknown]>): Array<BrowserMapPair<K, V>> {
  return pairs.map(([key, value]) => ({ key: key as K, value: value as V }))
}

function metadataHashArg(value?: BrowserByteLike | null): Uint8Array | undefined {
  return value == null ? undefined : toBytes(value, 'metadataHash')
}

export class Runtime
  implements RustRuntimePublic<Uint8Array, BrowserByteLike, BrowserIntegerLike> {
  private readonly handle: BrowserWasmRuntime

  constructor(
    metadataBytes: BrowserByteLike,
    specVersion: number,
    transactionVersion: number,
    ss58Format = DEFAULT_SS58_FORMAT,
  ) {
    this.handle = new (wasmSync().Runtime)(
      toBytes(metadataBytes, 'metadataBytes'),
      specVersion,
      transactionVersion,
      ss58Format,
    )
  }

  supportsMldsaProfile(profile: number): boolean { return this.handle.supportsMldsaProfile(profile) }

  get specVersion(): number {
    return this.handle.specVersion
  }

  get transactionVersion(): number {
    return this.handle.transactionVersion
  }

  get ss58Format(): number {
    return this.handle.ss58Format
  }

  get isV15(): boolean {
    return this.handle.isV15
  }

  get extrinsicVersion(): number {
    return this.handle.extrinsicVersion
  }

  decode<T extends ScaleValue = ScaleValue>(
    typeString: string,
    data: BrowserByteLike,
    strict = true,
  ): T {
    return this.handle.decode(typeString, toBytes(data, 'data'), strict) as T
  }

  decodeBatch<T extends ScaleValue = ScaleValue>(
    typeStrings: string[],
    data: BrowserByteLike[],
  ): T[] {
    return this.handle.batchDecode(typeStrings, data.map((value) => toBytes(value, 'data'))) as T[]
  }

  encode(typeString: string, value: ScaleValue): Uint8Array {
    return copyBytes(this.handle.encode(typeString, value))
  }

  typeIdOf(name: string): number | null {
    return this.handle.typeIdOf(name) ?? null
  }

  typeNameOf(id: number): string | null {
    return this.handle.typeNameOf(id) ?? null
  }

  registryJson(): string {
    return this.handle.registryJson()
  }

  composeCall(pallet: string, fn: string, params: ScaleValue): Uint8Array {
    return copyBytes(this.handle.composeCall(pallet, fn, params))
  }

  decodeCall<T extends ScaleValue = ScaleValue>(data: BrowserByteLike): T {
    return this.handle.decodeCall(toBytes(data, 'data')) as T
  }

  storageEntry(pallet: string, storageFunction: string): BrowserStorageEntry {
    return copyStorageEntry(this.handle.storageEntry(pallet, storageFunction))
  }

  storagePrefix(pallet: string, storageFunction: string): Uint8Array {
    return copyBytes(this.handle.storagePrefix(pallet, storageFunction))
  }

  storageKey(
    pallet: string,
    storageFunction: string,
    params: ScaleValue[] = [],
  ): Uint8Array {
    return copyBytes(this.handle.storageKey(pallet, storageFunction, params))
  }

  storageKeyBatch(
    pallet: string,
    storageFunction: string,
    paramsList: ScaleValue[][],
  ): Uint8Array[] {
    return copyByteList(this.handle.storageKeyBatch(pallet, storageFunction, paramsList))
  }

  decodeStorageKeyParams<T extends ScaleValue = ScaleValue>(
    pallet: string,
    storageFunction: string,
    key: BrowserByteLike,
    fixed = 0,
  ): T[] {
    return this.handle.decodeStorageKeyParams(
      pallet,
      storageFunction,
      toBytes(key, 'key'),
      fixed,
    ) as T[]
  }

  decodeMapPairs<K extends ScaleValue = ScaleValue, V extends ScaleValue = ScaleValue>(
    pallet: string,
    storageFunction: string,
    rawKeys: BrowserByteLike[],
    rawValues: BrowserByteLike[],
    fixed = 0,
  ): Array<BrowserMapPair<K, V>> {
    return mapPairs<K, V>(
      this.handle.decodeMapPairs(
        pallet,
        storageFunction,
        rawKeys.map((value) => toBytes(value, 'rawKey')),
        rawValues.map((value) => toBytes(value, 'rawValue')),
        fixed,
      ),
    )
  }

  decodeMapChanges<K extends ScaleValue = ScaleValue, V extends ScaleValue = ScaleValue>(
    pallet: string,
    storageFunction: string,
    changes: BrowserStorageChange[],
    fixed = 0,
  ): Array<BrowserMapPair<K, V>> {
    return mapPairs<K, V>(
      this.handle.decodeMapChanges(
        pallet,
        storageFunction,
        changes.map((change) => [change.key, change.value ?? null]),
        fixed,
      ),
    )
  }

  constant<T extends ScaleValue = ScaleValue>(pallet: string, name: string): T | undefined {
    return this.handle.constant(pallet, name) as T | undefined
  }

  moduleError(moduleIndex: number, errorIndex: number): ModuleError {
    const [name, docs] = this.handle.moduleError(moduleIndex, errorIndex)
    return { name, docs: docs.slice() }
  }

  signedExtensionIdentifiers(): string[] {
    return this.handle.signedExtensionIdentifiers().slice()
  }

  encodeEra(era: ScaleValue): Uint8Array {
    return copyBytes(this.handle.encodeEra(era))
  }

  signaturePayloadParts(params: BrowserTransactionParams): BrowserPayloadParts {
    const [includedInExtrinsic, includedInSignedData] = this.handle.signaturePayloadParts(
      params.era,
      params.nonce,
      params.tip ?? 0,
      params.tipAssetId ?? null,
      toBytes(params.genesisHash, 'genesisHash'),
      toBytes(params.eraBlockHash, 'eraBlockHash'),
      metadataHashArg(params.metadataHash),
    )
    return {
      includedInExtrinsic: copyBytes(includedInExtrinsic),
      includedInSignedData: copyBytes(includedInSignedData),
    }
  }

  signaturePayload(callData: BrowserByteLike, params: BrowserTransactionParams): Uint8Array {
    return copyBytes(
      this.handle.signaturePayload(
        toBytes(callData, 'callData'),
        params.era,
        params.nonce,
        params.tip ?? 0,
        params.tipAssetId ?? null,
        toBytes(params.genesisHash, 'genesisHash'),
        toBytes(params.eraBlockHash, 'eraBlockHash'),
        metadataHashArg(params.metadataHash),
      ),
    )
  }

  signerPayload(address: string, callData: BrowserByteLike, params: BrowserTransactionParams): Record<string, unknown> {
    return this.handle.signerPayload(address, toBytes(callData), params.era, params.nonce, params.tip ?? 0, params.tipAssetId ?? null, toBytes(params.genesisHash), toBytes(params.eraBlockHash), metadataHashArg(params.metadataHash))
  }

  private encodeExtrinsicWith(
    method: 'encodeSignedExtrinsic' | 'encodePqCommitmentExtrinsic' | 'encodeSlhPqMigrationExtrinsic' | 'encodeMlDsa44PqMigrationExtrinsic',
    callData: BrowserByteLike,
    publicKey: BrowserByteLike,
    signature: BrowserByteLike,
    signatureVersion: number,
    params: BrowserSignedExtrinsicParams,
  ): BrowserSignedExtrinsic {
    const [bytes, hash] = this.handle[method](
      toBytes(callData, 'callData'),
      toBytes(publicKey, 'publicKey'),
      toBytes(signature, 'signature'),
      signatureVersion,
      params.era,
      params.nonce,
      params.tip ?? 0,
      params.tipAssetId ?? null,
      params.metadataHashEnabled ?? false,
    )
    return { bytes: copyBytes(bytes), hash: copyBytes(hash) }
  }

  encodeSignedExtrinsic(
    callData: BrowserByteLike,
    publicKey: BrowserByteLike,
    signature: BrowserByteLike,
    signatureVersion: number,
    params: BrowserSignedExtrinsicParams,
  ): BrowserSignedExtrinsic {
    return this.encodeExtrinsicWith('encodeSignedExtrinsic', callData, publicKey, signature, signatureVersion, params)
  }

  encodePqCommitmentExtrinsic(
    callData: BrowserByteLike,
    publicKey: BrowserByteLike,
    signature: BrowserByteLike,
    signatureVersion: number,
    params: BrowserSignedExtrinsicParams,
  ): BrowserSignedExtrinsic {
    return this.encodeExtrinsicWith('encodePqCommitmentExtrinsic', callData, publicKey, signature, signatureVersion, params)
  }

  encodeSlhPqMigrationExtrinsic(
    callData: BrowserByteLike,
    publicKey: BrowserByteLike,
    signature: BrowserByteLike,
    signatureVersion: number,
    params: BrowserSignedExtrinsicParams,
  ): BrowserSignedExtrinsic {
    return this.encodeExtrinsicWith('encodeSlhPqMigrationExtrinsic', callData, publicKey, signature, signatureVersion, params)
  }

  encodeMlDsa44PqMigrationExtrinsic(
    callData: BrowserByteLike,
    publicKey: BrowserByteLike,
    signature: BrowserByteLike,
    signatureVersion: number,
    params: BrowserSignedExtrinsicParams,
  ): BrowserSignedExtrinsic {
    return this.encodeExtrinsicWith('encodeMlDsa44PqMigrationExtrinsic', callData, publicKey, signature, signatureVersion, params)
  }

  pqSignaturePayload(
    callData: BrowserByteLike,
    account: BrowserByteLike,
    params: BrowserTransactionParams,
  ): Uint8Array {
    return copyBytes(
      this.handle.pqSignaturePayload(
        toBytes(callData, 'callData'),
        toBytes(account, 'account'),
        params.era,
        params.nonce,
        params.tip ?? 0,
        params.tipAssetId ?? null,
        toBytes(params.genesisHash, 'genesisHash'),
        toBytes(params.eraBlockHash, 'eraBlockHash'),
        metadataHashArg(params.metadataHash),
      ),
    )
  }

  decodeExtrinsic<T extends ScaleValue = ScaleValue>(
    data: BrowserByteLike | string,
    strict = true,
  ): T {
    const bytes = typeof data === 'string'
      ? (() => {
          if (!data.startsWith('0x') && !data.startsWith('0X')) {
            throw new TypeError('data must be a Uint8Array, ArrayBuffer, ArrayBufferView, or 0x-hex string')
          }
          const raw = data.slice(2)
          if (raw.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(raw)) {
            throw new TypeError('hex string contains invalid bytes')
          }
          return hexBytes(raw)
        })()
      : toBytes(data, 'data')
    return this.handle.decodeExtrinsic(bytes, strict) as T
  }

  runtimeApiMap(): BrowserRuntimeApiMap {
    return this.handle.runtimeApiMap()
  }

  runtimeApis(): BrowserRuntimeApiMap {
    return this.runtimeApiMap()
  }

  metadataIr(): BrowserMetadataIr {
    return this.handle.metadataIr()
  }
}

export class Keypair
  implements RustKeypairPublic<Uint8Array, BrowserByteLike, BrowserMessage> {
  private handle!: BrowserWasmKeypair
  dummyAuthorization(): Uint8Array { return this.handle.dummyAuthorization() }
  static fromDescriptor(descriptor: BrowserByteLike, ss58Format = DEFAULT_SS58_FORMAT): Keypair {
    return Keypair.wrap(wasmSync().Keypair.fromHashedDescriptor(toBytes(descriptor), ss58Format))
  }
  static fromHashedDescriptorForAccount(
    descriptor: BrowserByteLike,
    account: BrowserByteLike,
    ss58Format = DEFAULT_SS58_FORMAT,
  ): Keypair {
    return Keypair.wrap(
      wasmSync().Keypair.fromHashedDescriptorForAccount(
        toBytes(descriptor, 'descriptor'),
        toBytes(account, 'account'),
        ss58Format,
      ),
    )
  }
  static fromMigratedSeed(
    masterSeed: BrowserByteLike,
    account: BrowserByteLike,
    cryptoType?: number | null,
    ss58Format = DEFAULT_SS58_FORMAT,
  ): Keypair {
    return Keypair.wrap(
      wasmSync().Keypair.fromMigratedSeed(
        toBytes(masterSeed, 'masterSeed'),
        toBytes(account, 'account'),
        cryptoType,
        ss58Format,
      ),
    )
  }
  withMigratedAccount(account: BrowserByteLike): Keypair {
    return Keypair.wrap(this.handle.withMigratedAccount(toBytes(account, 'account')))
  }
  get migratedAccountId(): Uint8Array | null {
    const value = this.handle.migratedAccountId
    return value ? copyBytes(value) : null
  }
  get accountType(): 'standard' | 'hashed' { return this.handle.accountType as 'standard' | 'hashed' }
  get signingScheme(): string { return this.handle.signingScheme }
  publicOnly(): Keypair { return Keypair.wrap(this.handle.publicOnly()) }
  atGeneration(generation: bigint | number): Keypair { return Keypair.wrap(this.handle.atGeneration(u64(generation))) }
  authorizationGeneration(): bigint { return this.handle.authorizationGeneration() }
  authorizationDescriptor(): Uint8Array { return this.handle.authorizationDescriptor() }
  authorizationPublicKey(): Uint8Array { return this.handle.authorizationPublicKey() }
  authorizationCommitment(generation: bigint | number): Uint8Array { return this.handle.authorizationCommitment(u64(generation)) }
  authorizationCurrentCommitment(): Uint8Array { return this.handle.authorizationCurrentCommitment() }
  authorizationNextCommitment(): Uint8Array { return this.handle.authorizationNextCommitment() }
  receivingAddress(): string { return isProtectedCrypto(this.cryptoType) ? this.handle.receivingAddress() : this.ss58Address }
  signAuthorization(payload: BrowserByteLike): Uint8Array { return this.handle.signAuthorization(toBytes(payload)) }
  pqProfile(): number { return this.handle.pqProfile() }

  constructor(
    ss58Address?: string | null,
    publicKey?: BrowserByteLike | null,
    cryptoType = CRYPTO_SR25519,
    ss58Format = DEFAULT_SS58_FORMAT,
  ) {
    keyTypeForCryptoType(cryptoType)
    this.handle = new (wasmSync().Keypair)(
      ss58Address ?? undefined,
      publicKey == null ? undefined : toBytes(publicKey, 'publicKey'),
      cryptoType,
      ss58Format,
    )
    metadataStore.set(this, {})
  }

  private static wrap(handle: BrowserWasmKeypair, metadata: KeypairMetadata = {}): Keypair {
    const keypair = Object.create(Keypair.prototype) as Keypair
    keypair.handle = handle
    metadataStore.set(keypair, sanitizeMetadata(metadata))
    return keypair
  }

  static fromMnemonic(
    mnemonic: string,
    cryptoType = CRYPTO_SR25519,
    password?: string | null,
  ): Keypair {
    const type = keyTypeForCryptoType(cryptoType)
    return Keypair.wrap(
      wasmSync().Keypair.fromMnemonic(mnemonic, cryptoType, password ?? undefined),
      { type },
    )
  }

  static createFromMnemonic(
    mnemonic: string,
    cryptoType = CRYPTO_SR25519,
    password?: string | null,
  ): Keypair {
    return Keypair.fromMnemonic(mnemonic, cryptoType, password)
  }

  static fromSeed(seed: BrowserByteLike, cryptoType = CRYPTO_SR25519): Keypair {
    const type = keyTypeForCryptoType(cryptoType)
    return Keypair.wrap(
      wasmSync().Keypair.fromSeed(toBytes(seed, 'seed'), cryptoType),
      { type },
    )
  }

  static createFromSeed(seed: BrowserByteLike, cryptoType = CRYPTO_SR25519): Keypair {
    return Keypair.fromSeed(seed, cryptoType)
  }

  static fromUri(uri: string, cryptoType = CRYPTO_SR25519): Keypair {
    const type = keyTypeForCryptoType(cryptoType)
    return Keypair.wrap(
      wasmSync().Keypair.fromUri(uri, cryptoType),
      { type },
    )
  }

  static createFromUri(uri: string, cryptoType = CRYPTO_SR25519): Keypair {
    return Keypair.fromUri(uri, cryptoType)
  }

  static fromPrivateKey(privateKey: string, cryptoType = CRYPTO_SR25519): Keypair {
    const type = keyTypeForCryptoType(cryptoType)
    return Keypair.wrap(
      wasmSync().Keypair.fromPrivateKey(privateKey, cryptoType),
      { type },
    )
  }

  static createFromPrivateKey(privateKey: string, cryptoType = CRYPTO_SR25519): Keypair {
    return Keypair.fromPrivateKey(privateKey, cryptoType)
  }

  static generateWithMnemonic(cryptoType = CRYPTO_SR25519, nWords?: number): { keypair: Keypair; mnemonic: string } {
    keyTypeForCryptoType(cryptoType)
    const mnemonic = Keypair.generateMnemonic(nWords ?? (isPqCrypto(cryptoType) ? 24 : 12))
    return { keypair: Keypair.fromMnemonic(mnemonic, cryptoType), mnemonic }
  }

  static generate(cryptoType = CRYPTO_SR25519, nWords?: number): Keypair {
    return Keypair.generateWithMnemonic(cryptoType, nWords).keypair
  }

  static generateMnemonic(nWords = 12): string {
    return wasmSync().Keypair.generateMnemonic(nWords)
  }

  get cryptoType(): number {
    return this.handle.cryptoType
  }

  get kind(): KeypairKind {
    return this.handle.kind
  }

  get publicKey(): Uint8Array {
    return copyBytes(this.handle.publicKey)
  }

  get addressRaw(): Uint8Array {
    return this.publicKey
  }

  get ss58Address(): string {
    return this.handle.ss58Address
  }

  get address(): string {
    return this.ss58Address
  }

  get type(): SubstrateKeyType {
    return keyTypeForCryptoType(this.cryptoType)
  }

  get scheme(): SigningScheme {
    return walletScheme(this.cryptoType)
  }

  get ss58Format(): number {
    return this.handle.ss58Format
  }

  get meta(): KeypairMetadata {
    return { ...(metadataStore.get(this) ?? {}) }
  }

  get isLocked(): boolean {
    return false
  }

  sign(message: BrowserMessage, options: KeypairSignOptions = {}): Uint8Array {
    const signature = this.handle.sign(typeof message === 'string' ? message : toBytes(message, 'message'))
    if (!options.withType) return copyBytes(signature)
    const typed = new Uint8Array(signature.length + 1)
    typed[0] = this.cryptoType
    typed.set(signature, 1)
    return typed
  }

  verify(
    message: BrowserMessage,
    signature: BrowserByteLike,
    signerPublic?: string | BrowserByteLike,
  ): boolean {
    const suppliedSignature = toBytes(signature, 'signature')
    const hasType = suppliedSignature.length === 65 && suppliedSignature[0] <= CRYPTO_SR25519
    const cryptoType = hasType ? suppliedSignature[0] : this.cryptoType
    const rawSignature = hasType ? suppliedSignature.subarray(1) : suppliedSignature

    if (signerPublic == null) {
      if (hasType && cryptoType !== this.cryptoType) return false
      return this.handle.verify(typeof message === 'string' ? message : toBytes(message, 'message'), rawSignature)
    }
    if (typeof signerPublic === 'string' && !signerPublic.startsWith('0x')) {
      return verifySignature(message, rawSignature, signerPublic, cryptoType)
    }
    const publicKey =
      typeof signerPublic === 'string'
        ? hexBytes(signerPublic)
        : toBytes(signerPublic, 'signerPublic')
    return new Keypair(undefined, publicKey, cryptoType, this.ss58Format).verify(
      message,
      rawSignature,
    )
  }

  derive(suri: string, meta: KeypairMetadata = {}): Keypair {
    const derived = Keypair.wrap(
      this.handle.derive(suri),
      { type: keyTypeForCryptoType(this.cryptoType) },
    )
    derived.setMeta(meta)
    return derived
  }

  setMeta(meta: KeypairMetadata): void {
    metadataStore.set(
      this,
      sanitizeMetadata({ ...(metadataStore.get(this) ?? {}), ...meta }),
    )
  }
}

export async function ready(): Promise<BrowserWasmModule> {
  return loadBrowser()
}

export function coreVersion(): string {
  return wasmSync().coreVersion()
}

export function storagePrefixFor(pallet: string, item: string): Uint8Array { return copyBytes(wasmSync().storagePrefixFor(pallet, item)) }
export function blake2_256(data: BrowserByteLike): Uint8Array { return copyBytes(wasmSync().blake2_256(toBytes(data))) }
export function decodeOptionalOpaqueMetadata(data: BrowserByteLike): Uint8Array | null {
  const metadata = wasmSync().decodeOptionalOpaqueMetadata(toBytes(data))
  return metadata == null ? null : copyBytes(metadata)
}

export * from './browser-client'
export * from './balance'
export * from './reads'
export * from './read-namespaces'
export * from './descriptors'
export * from './intents'
export * from './metagraph'
export * from './emission-weights'
export * from './external-signers'
export * from './evm'
export * from './http-auth'
export * from './services'
export * from './pow-registration'
export * from './intent-weights'
export * from './fee-filters'
export * from './preferences'
export * from './history'
export * from './pruning'
export * from './multisig-workflow'
export * from './upgrade'
export { Timelocked, TimelockError, TimelockNotReady, createTimelock, parseDuration, formatDuration, currentRound, roundAt } from './timelock-workflow'
export type { TimelockBackend, TimelockEncryptOptions, TimelockDecryptOptions } from './timelock-workflow'
const portableCrypto = { blake2_256, publicKeyFromSs58, ss58FromPublic, verify: verifySignature }
export const httpAuth = createHttpAuth(portableCrypto)
export const services = createServices(portableCrypto)
export const evmAddresses = createEvmAddressUtilities(portableCrypto)
export const timelock = createTimelock({
  encryptAtRound: (data, round) => { const [ciphertext, revealRound] = encryptAtRound(data, round); return { ciphertext, revealRound: BigInt(revealRound) } },
  decrypt: async data => {
    const round = revealRound(data)
    let last: unknown
    for (const endpoint of ['https://api.drand.sh', 'https://api2.drand.sh', 'https://api3.drand.sh']) {
      try {
        const response = await fetch(`${endpoint}/52db9ba70e0cc0f6eaf7803dd07447a1f5477735fd3f661792ba94600c84e971/public/${round}`, { signal: AbortSignal.timeout(10_000) })
        if (response.status === 404) return null
        if (!response.ok) throw new Error(`drand HTTP ${response.status}`)
        const beacon = await response.json() as { round: number; signature: string }
        if (beacon.round !== round) throw new Error('drand returned a different round')
        return decryptWithSignature(data, beacon.signature)
      } catch (error) { last = error }
    }
    throw last
  },
})
export const encryptTimelocked = timelock.encrypt
export const decryptTimelocked = timelock.decrypt
export const parseTimelocked = timelock.parse
export { JsonRpcTransport, JsonRpcError, ChainError, RequestTimeoutError, RequestAbortedError, EndpointValidationError } from './transport'

export function eraBirth(period: BrowserIntegerLike, current: BrowserIntegerLike): number {
  return wasmSync().eraBirth(period, current)
}

export function multisigAccountId(
  signatories: BrowserByteLike[],
  threshold: number,
  safe = false,
): BrowserMultisigAccount {
  const [accountId, sortedSignatories] = wasmSync().multisigAccountId(
    signatories.map((value) => toBytes(value, 'signatory')),
    threshold,
    safe,
  )
  return {
    accountId: copyBytes(accountId),
    sortedSignatories: copyByteList(sortedSignatories),
  }
}

export function verifySignature(
  message: BrowserMessage,
  signature: BrowserByteLike,
  ss58Address: string,
  cryptoType = CRYPTO_SR25519,
): boolean {
  if (![CRYPTO_ED25519, CRYPTO_SR25519, CRYPTO_ECDSA].includes(cryptoType)) throw new RangeError(`unsupported signer crypto type ${cryptoType}`)
  return wasmSync().verifySignature(
    typeof message === 'string' ? message : toBytes(message, 'message'),
    toBytes(signature, 'signature'),
    ss58Address,
    cryptoType,
  )
}

export function publicKeyFromSs58(ss58Address: string): Uint8Array {
  return copyBytes(wasmSync().ss58Decode(ss58Address))
}

/** Verify exactly these message bytes, without the legacy `<Bytes>` wrapper retry. */
export function verifyStrict(message: BrowserMessage, signature: BrowserByteLike, ss58Address: string, cryptoType = CRYPTO_SR25519): boolean {
  if (!Number.isInteger(cryptoType) || cryptoType < 0 || cryptoType > 255) throw new RangeError('cryptoType must be a u8')
  return wasmSync().verifyStrict(typeof message === 'string' ? message : toBytes(message, 'message'), toBytes(signature, 'signature'), ss58Address, cryptoType)
}
export const verify_strict = verifyStrict

/** Encode a wallet-compatible value without reading or changing process state. */
export function encodePasswordForEnvironment(name: string, password: string): string {
  return wasmSync().encodePasswordForEnvironment(name, password)
}
export const encode_password_for_environment = encodePasswordForEnvironment

/** Decode a caller-supplied wallet password value without consulting process state. */
export function decodePasswordFromEnvironment(name: string, value: string): string {
  return wasmSync().decodePasswordFromEnvironment(name, value)
}
export const decode_password_from_environment = decodePasswordFromEnvironment

export function ss58FromPublic(
  publicKey: BrowserByteLike,
  ss58Format = DEFAULT_SS58_FORMAT,
): string {
  return wasmSync().ss58Encode(toBytes(publicKey, 'publicKey'), ss58Format)
}

/** AccountId32 used by the chain for a compressed secp256k1 public key. */
export function accountIdFromEcdsaPublic(publicKey: BrowserByteLike): Uint8Array {
  return copyBytes(wasmSync().accountIdFromEcdsaPublic(toBytes(publicKey, 'publicKey')))
}

/** SS58 rendering of the account id derived from a compressed secp256k1 public key. */
export function ss58FromEcdsaPublic(
  publicKey: BrowserByteLike,
  ss58Format = DEFAULT_SS58_FORMAT,
): string {
  return wasmSync().ss58FromEcdsaPublic(toBytes(publicKey, 'publicKey'), ss58Format)
}

export function metadataDigest(
  metadataBytes: BrowserByteLike,
  specVersion: number,
  specName: string,
  base58Prefix?: number,
  decimals?: number,
  tokenSymbol?: string,
): Uint8Array {
  return copyBytes(
    wasmSync().metadataDigest(
      toBytes(metadataBytes, 'metadataBytes'),
      specVersion,
      specName,
      base58Prefix,
      decimals,
      tokenSymbol,
    ),
  )
}

export function generateExtrinsicProof(
  callData: BrowserByteLike,
  includedInExtrinsic: BrowserByteLike,
  includedInSignedData: BrowserByteLike,
  metadataBytes: BrowserByteLike,
  specVersion: number,
  specName: string,
  base58Prefix?: number,
  decimals?: number,
  tokenSymbol?: string,
): Uint8Array {
  return copyBytes(
    wasmSync().generateExtrinsicProof(
      toBytes(callData, 'callData'),
      toBytes(includedInExtrinsic, 'includedInExtrinsic'),
      toBytes(includedInSignedData, 'includedInSignedData'),
      toBytes(metadataBytes, 'metadataBytes'),
      specVersion,
      specName,
      base58Prefix,
      decimals,
      tokenSymbol,
    ),
  )
}

export function getEncryptedCommitment(
  data: string,
  blocksUntilReveal: BrowserIntegerLike,
  blockTime?: number,
): [Uint8Array, number] {
  const [ciphertext, round] = wasmSync().getEncryptedCommitment(
    data,
    toInteger(blocksUntilReveal, 'blocksUntilReveal'),
    blockTime,
  )
  return [copyBytes(ciphertext), round]
}

export function generateCommitV2(
  uids: number[],
  values: number[],
  versionKey: BrowserIntegerLike,
  state: BrowserEpochScheduleState,
  subnetRevealPeriodEpochs: BrowserIntegerLike,
  blockTime: number,
  hotkey: BrowserByteLike,
): [Uint8Array, number] {
  const [ciphertext, round] = wasmSync().getEncryptedCommitV2(
    toUint16Array(uids, 'uids'),
    toUint16Array(values, 'values'),
    versionKey,
    state.lastEpochBlock,
    state.pendingEpochAt,
    state.subnetEpochIndex,
    state.tempo,
    state.blocksSinceLastStep,
    state.currentBlock,
    subnetRevealPeriodEpochs,
    blockTime,
    toBytes(hotkey, 'hotkey'),
  )
  return [copyBytes(ciphertext), round]
}

export function encrypt(
  data: BrowserByteLike,
  nBlocks: BrowserIntegerLike,
  blockTime?: number,
): [Uint8Array, number] {
  const [ciphertext, round] = wasmSync().encrypt(toBytes(data, 'data'), toInteger(nBlocks, 'nBlocks'), blockTime)
  return [copyBytes(ciphertext), round]
}

export function encryptAtRound(
  data: BrowserByteLike,
  revealRound: BrowserIntegerLike,
): [Uint8Array, number] {
  const [ciphertext, round] = wasmSync().encryptAtRound(
    toBytes(data, 'data'),
    toInteger(revealRound, 'revealRound'),
  )
  return [copyBytes(ciphertext), round]
}

export function decryptWithSignature(
  encryptedData: BrowserByteLike,
  signatureHex: string,
): Uint8Array {
  return copyBytes(
    wasmSync().decryptWithSignature(toBytes(encryptedData, 'encryptedData'), signatureHex),
  )
}

export function revealRound(encryptedData: BrowserByteLike): number {
  return wasmSync().revealRound(toBytes(encryptedData, 'encryptedData'))
}

export function sealMevShieldTransaction(
  publicKey: BrowserByteLike,
  plaintext: BrowserByteLike,
): Uint8Array {
  return encryptMlkem768(publicKey, plaintext, true)
}

export function encryptMlkem768(
  publicKey: BrowserByteLike,
  plaintext: BrowserByteLike,
  includeKeyHash = false,
): Uint8Array {
  return copyBytes(
    wasmSync().encryptMlkem768(
      toBytes(publicKey, 'publicKey'),
      toBytes(plaintext, 'plaintext'),
      includeKeyHash,
    ),
  )
}

export const encrypt_mlkem768 = encryptMlkem768

export function mlkemKdfId(): Uint8Array {
  return copyBytes(wasmSync().mlkemKdfId())
}

export * from './chain-errors'
export * from './endpoint-health'
export * from './basket-index'
export * from './shielded-receipt'

export * from './root-claim'
export * from './fee-payer'
export * from './unsigned-transaction'
import { walletType, walletCryptoType, walletScheme, isProtectedCrypto, isPqCrypto, u64, type SigningScheme } from './wallet-types'
export * from './wallet-types'
export * from './protected-accounts'
export * from './protected-transactions'
export * from './protected-proxy-types'
export * from './protected-proxy-adapter'
export * from './protected-proxy-session'
export * from './protected-account-config'
export * from './protected-account-lifecycle'
export * from './protected-funding'
export * from './announcement-store'
export * from './protected-announcements'
export * from './limit-orders'
export * from './receiving'
export * from './composite-accounts'
export * from './registration-sponsorship'
export * from './evm-alias'
export function decodeReceivingAddress(address: string): Uint8Array { return wasmSync().decodeReceivingAddress(address) }
export function encodeReceivingAddress(descriptor: BrowserByteLike): string { return wasmSync().encodeReceivingAddress(toBytes(descriptor)) }
export function verifyAuthorization(proof: BrowserByteLike, payload: BrowserByteLike, descriptor: BrowserByteLike, generation: bigint | number, commitment: BrowserByteLike, account?: BrowserByteLike | null): boolean {
  return wasmSync().verifyAuthorization(toBytes(proof), toBytes(payload), toBytes(descriptor), u64(generation), toBytes(commitment), account == null ? undefined : toBytes(account, 'account'))
}
export function rejectsLegacyPublicKeys(account: BrowserByteLike): boolean {
  return wasmSync().rejectsLegacyPublicKeys(toBytes(account, 'account'))
}
export function hashedV1AlgByte(cryptoType: number): number {
  return wasmSync().hashedV1AlgByte(cryptoType)
}
export function deriveHashedV1MigrationSeed(miniSecret: BrowserByteLike): Uint8Array {
  return copyBytes(wasmSync().deriveHashedV1MigrationSeed(toBytes(miniSecret, 'miniSecret')))
}
export function scopeHashedV1MigrationSeed(seed: BrowserByteLike, account: BrowserByteLike, genesis: BrowserByteLike, algorithm: number): Uint8Array {
  return copyBytes(wasmSync().scopeHashedV1MigrationSeed(toBytes(seed, 'seed'), toBytes(account, 'account'), toBytes(genesis, 'genesis'), algorithm))
}
export function deriveSubstrateSuriHashedV1Seed(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Uint8Array {
  return copyBytes(wasmSync().deriveSubstrateSuriHashedV1Seed(mnemonic, password, suriPath, classicalScheme))
}

const pqHandles = new WeakMap<object, unknown>()
function pqUnwrap<T>(wrapper: object): T {
  const handle = pqHandles.get(wrapper)
  if (!handle) throw new TypeError('invalid PQ migration wrapper instance')
  return handle as T
}
function pqWrap<T extends object, H>(Ctor: { prototype: T }, handle: H): T {
  const instance = Object.create(Ctor.prototype) as T
  pqHandles.set(instance, handle)
  return instance
}

export class P384RollingKeypair {
  private constructor() {}
  static fromPqSeed(pqSeed: BrowserByteLike, index: number): P384RollingKeypair {
    return pqWrap(P384RollingKeypair, wasmSync().P384RollingKeypair.fromPqSeed(toBytes(pqSeed, 'pqSeed'), index))
  }
  static fromMiniSecret(miniSecret: BrowserByteLike, index: number): P384RollingKeypair {
    return pqWrap(P384RollingKeypair, wasmSync().P384RollingKeypair.fromMiniSecret(toBytes(miniSecret, 'miniSecret'), index))
  }
  static fromSeed(seed: BrowserByteLike, index: number): P384RollingKeypair {
    return pqWrap(P384RollingKeypair, wasmSync().P384RollingKeypair.fromSeed(toBytes(seed, 'seed'), index))
  }
  static recover(seed: BrowserByteLike, commitment: BrowserByteLike, scanLimit: number): P384RollingKeypair {
    return pqWrap(P384RollingKeypair, wasmSync().P384RollingKeypair.recover(toBytes(seed, 'seed'), toBytes(commitment, 'commitment'), scanLimit))
  }
  static recoverFrom(seed: BrowserByteLike, expectedCommitment: BrowserByteLike, startIndex: number, maxSteps: number): P384RollingKeypair | null {
    const found = wasmSync().P384RollingKeypair.recoverFrom(toBytes(seed, 'seed'), toBytes(expectedCommitment, 'expectedCommitment'), startIndex, maxSteps)
    return found ? pqWrap(P384RollingKeypair, found) : null
  }
  get publicKey(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmP384RollingKeypair>(this).publicKey) }
  get commitment(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmP384RollingKeypair>(this).commitment) }
  get index(): number { return pqUnwrap<BrowserWasmP384RollingKeypair>(this).index }
  sign(payload: BrowserByteLike): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmP384RollingKeypair>(this).sign(toBytes(payload, 'payload'))) }
  signTransition(payload: BrowserByteLike, nextAlg: number, nextHash: BrowserByteLike): Uint8Array {
    return copyBytes(pqUnwrap<BrowserWasmP384RollingKeypair>(this).signTransition(toBytes(payload, 'payload'), nextAlg, toBytes(nextHash, 'nextHash')))
  }
  nextKeypair(): P384RollingKeypair { return pqWrap(P384RollingKeypair, pqUnwrap<BrowserWasmP384RollingKeypair>(this).nextKeypair()) }
}

export class PqMigrationKeypair {
  private constructor() {}
  static generate(): PqMigrationKeypair { return pqWrap(PqMigrationKeypair, wasmSync().PqMigrationKeypair.generate()) }
  static fromMiniSecret(miniSecret: BrowserByteLike): PqMigrationKeypair {
    return pqWrap(PqMigrationKeypair, wasmSync().PqMigrationKeypair.fromMiniSecret(toBytes(miniSecret, 'miniSecret')))
  }
  static fromMnemonic(mnemonic: string, password?: string | null): PqMigrationKeypair {
    return pqWrap(PqMigrationKeypair, wasmSync().PqMigrationKeypair.fromMnemonic(mnemonic, password))
  }
  static fromPqSeed(seed: BrowserByteLike): PqMigrationKeypair {
    return pqWrap(PqMigrationKeypair, wasmSync().PqMigrationKeypair.fromPqSeed(toBytes(seed, 'seed')))
  }
  get publicKey(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmPqMigrationKeypair>(this).publicKey) }
  get pqSeedBytes(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmPqMigrationKeypair>(this).pqSeedBytes) }
  p384RollingKeypair(index: number): P384RollingKeypair {
    return pqWrap(P384RollingKeypair, pqUnwrap<BrowserWasmPqMigrationKeypair>(this).p384RollingKeypair(index))
  }
  recoverP384Rolling(expectedCommitment: BrowserByteLike, startIndex?: number | null, maxSteps?: number | null): P384RollingKeypair | null {
    const found = pqUnwrap<BrowserWasmPqMigrationKeypair>(this).recoverP384Rolling(toBytes(expectedCommitment, 'expectedCommitment'), startIndex, maxSteps)
    return found ? pqWrap(P384RollingKeypair, found) : null
  }
  signEcBinding(genesisHash: BrowserByteLike, account: BrowserByteLike): Uint8Array {
    return copyBytes(pqUnwrap<BrowserWasmPqMigrationKeypair>(this).signEcBinding(toBytes(genesisHash, 'genesisHash'), toBytes(account, 'account')))
  }
  signer(boundAddress: BrowserByteLike): PqMigrationSigner {
    return pqWrap(PqMigrationSigner, pqUnwrap<BrowserWasmPqMigrationKeypair>(this).signer(toBytes(boundAddress, 'boundAddress')))
  }
}

export class PqMigrationSigner {
  private constructor() {}
  get address(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmPqMigrationSigner>(this).address) }
  get boundAddress(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmPqMigrationSigner>(this).boundAddress) }
  get publicKey(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmPqMigrationSigner>(this).publicKey) }
  get pqSeed(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmPqMigrationSigner>(this).pqSeed) }
  get signatureVersion(): number { return pqUnwrap<BrowserWasmPqMigrationSigner>(this).signatureVersion }
  p384RollingKeypair(index: number): P384RollingKeypair {
    return pqWrap(P384RollingKeypair, pqUnwrap<BrowserWasmPqMigrationSigner>(this).p384RollingKeypair(index))
  }
  recoverP384Rolling(expectedCommitment: BrowserByteLike, startIndex?: number | null, maxSteps?: number | null): P384RollingKeypair | null {
    const found = pqUnwrap<BrowserWasmPqMigrationSigner>(this).recoverP384Rolling(toBytes(expectedCommitment, 'expectedCommitment'), startIndex, maxSteps)
    return found ? pqWrap(P384RollingKeypair, found) : null
  }
  signP384Rolling(index: number, payload: BrowserByteLike): Uint8Array {
    return copyBytes(pqUnwrap<BrowserWasmPqMigrationSigner>(this).signP384Rolling(index, toBytes(payload, 'payload')))
  }
  signP384Transition(index: number, payload: BrowserByteLike, nextAlg: number, nextHash: BrowserByteLike): Uint8Array {
    return copyBytes(pqUnwrap<BrowserWasmPqMigrationSigner>(this).signP384Transition(index, toBytes(payload, 'payload'), nextAlg, toBytes(nextHash, 'nextHash')))
  }
  signReveal(payload: BrowserByteLike): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmPqMigrationSigner>(this).signReveal(toBytes(payload, 'payload'))) }
  sign(payload: BrowserByteLike): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmPqMigrationSigner>(this).sign(toBytes(payload, 'payload'))) }
  signH160Binding(genesisHash: BrowserByteLike, h160: BrowserByteLike): Uint8Array {
    return copyBytes(pqUnwrap<BrowserWasmPqMigrationSigner>(this).signH160Binding(toBytes(genesisHash, 'genesisHash'), toBytes(h160, 'h160')))
  }
}

export interface BrowserFixedPqMigrationSigner {
  readonly address: Uint8Array
  readonly boundAddress: Uint8Array
  readonly publicKey: Uint8Array
  readonly signatureVersion: number
  sign(payload: BrowserByteLike): Uint8Array
}
export interface BrowserFixedPqMigrationKeypair {
  readonly publicKey: Uint8Array
  readonly pqSeedBytes: Uint8Array
  signEcBinding(genesisHash: BrowserByteLike, account: BrowserByteLike): Uint8Array
  signer(boundAddress: BrowserByteLike): BrowserFixedPqMigrationSigner
}

function makeFixedBrowserMigrationPair(select: (wasm: BrowserWasmModule) => BrowserWasmFixedPqMigrationKeypairConstructor) {
  class Signer implements BrowserFixedPqMigrationSigner {
    private constructor() {}
    get address(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmFixedPqMigrationSigner>(this).address) }
    get boundAddress(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmFixedPqMigrationSigner>(this).boundAddress) }
    get publicKey(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmFixedPqMigrationSigner>(this).publicKey) }
    get signatureVersion(): number { return pqUnwrap<BrowserWasmFixedPqMigrationSigner>(this).signatureVersion }
    sign(payload: BrowserByteLike): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmFixedPqMigrationSigner>(this).sign(toBytes(payload, 'payload'))) }
  }
  class Keypair implements BrowserFixedPqMigrationKeypair {
    private constructor() {}
    static generate(): BrowserFixedPqMigrationKeypair { return pqWrap(Keypair, select(wasmSync()).generate()) }
    static fromMiniSecret(miniSecret: BrowserByteLike): BrowserFixedPqMigrationKeypair { return pqWrap(Keypair, select(wasmSync()).fromMiniSecret(toBytes(miniSecret, 'miniSecret'))) }
    static fromMnemonic(mnemonic: string, password?: string | null): BrowserFixedPqMigrationKeypair { return pqWrap(Keypair, select(wasmSync()).fromMnemonic(mnemonic, password)) }
    static fromPqSeed(seed: BrowserByteLike): BrowserFixedPqMigrationKeypair { return pqWrap(Keypair, select(wasmSync()).fromPqSeed(toBytes(seed, 'seed'))) }
    get publicKey(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmFixedPqMigrationKeypair>(this).publicKey) }
    get pqSeedBytes(): Uint8Array { return copyBytes(pqUnwrap<BrowserWasmFixedPqMigrationKeypair>(this).pqSeedBytes) }
    signEcBinding(genesisHash: BrowserByteLike, account: BrowserByteLike): Uint8Array {
      return copyBytes(pqUnwrap<BrowserWasmFixedPqMigrationKeypair>(this).signEcBinding(toBytes(genesisHash, 'genesisHash'), toBytes(account, 'account')))
    }
    signer(boundAddress: BrowserByteLike): BrowserFixedPqMigrationSigner {
      return pqWrap(Signer, pqUnwrap<BrowserWasmFixedPqMigrationKeypair>(this).signer(toBytes(boundAddress, 'boundAddress')))
    }
  }
  return { Keypair, Signer }
}

const slhBrowserMigration = makeFixedBrowserMigrationPair((wasm) => wasm.SlhPqMigrationKeypair)
export const SlhPqMigrationKeypair = slhBrowserMigration.Keypair
export const SlhPqMigrationSigner = slhBrowserMigration.Signer
export type SlhPqMigrationKeypair = BrowserFixedPqMigrationKeypair
export type SlhPqMigrationSigner = BrowserFixedPqMigrationSigner

const mldsa44BrowserMigration = makeFixedBrowserMigrationPair((wasm) => wasm.MlDsa44PqMigrationKeypair)
export const MlDsa44PqMigrationKeypair = mldsa44BrowserMigration.Keypair
export const MlDsa44PqMigrationSigner = mldsa44BrowserMigration.Signer
export type MlDsa44PqMigrationKeypair = BrowserFixedPqMigrationKeypair
export type MlDsa44PqMigrationSigner = BrowserFixedPqMigrationSigner

export function pqMigrationSignatureVersion(): number { return wasmSync().pqMigrationSignatureVersion() }
export function pqSlhMigrationSignatureVersion(): number { return wasmSync().pqSlhMigrationSignatureVersion() }
export function pqMlDsa44SignatureVersion(): number { return wasmSync().pqMlDsa44SignatureVersion() }
export function verifyPqTransaction(publicKey: BrowserByteLike, payload: BrowserByteLike, signature: BrowserByteLike): boolean {
  return wasmSync().verifyPqTransaction(toBytes(publicKey, 'publicKey'), toBytes(payload, 'payload'), toBytes(signature, 'signature'))
}
export function verifySlhPqTransaction(publicKey: BrowserByteLike, payload: BrowserByteLike, signature: BrowserByteLike): boolean {
  return wasmSync().verifySlhPqTransaction(toBytes(publicKey, 'publicKey'), toBytes(payload, 'payload'), toBytes(signature, 'signature'))
}
export function verifyMlDsa44PqTransaction(publicKey: BrowserByteLike, payload: BrowserByteLike, signature: BrowserByteLike): boolean {
  return wasmSync().verifyMlDsa44PqTransaction(toBytes(publicKey, 'publicKey'), toBytes(payload, 'payload'), toBytes(signature, 'signature'))
}
export function verifyP384RollingSignature(publicKey: BrowserByteLike, signature: BrowserByteLike, payload: BrowserByteLike, next: BrowserByteLike): boolean {
  return wasmSync().verifyP384RollingSignature(toBytes(publicKey, 'publicKey'), toBytes(signature, 'signature'), toBytes(payload, 'payload'), toBytes(next, 'next'))
}
export function verifyP384TransitionSignature(publicKey: BrowserByteLike, signature: BrowserByteLike, payload: BrowserByteLike, nextAlg: number, nextHash: BrowserByteLike): boolean {
  return wasmSync().verifyP384TransitionSignature(toBytes(publicKey, 'publicKey'), toBytes(signature, 'signature'), toBytes(payload, 'payload'), nextAlg, toBytes(nextHash, 'nextHash'))
}
export function miniSecretFromMnemonic(mnemonic: string, password?: string | null): Uint8Array {
  return copyBytes(wasmSync().miniSecretFromMnemonic(mnemonic, password))
}
export function derivePqSeed(miniSecret: BrowserByteLike): Uint8Array { return copyBytes(wasmSync().derivePqSeed(toBytes(miniSecret, 'miniSecret'))) }
export function deriveSlhPqSeed(miniSecret: BrowserByteLike): Uint8Array { return copyBytes(wasmSync().deriveSlhPqSeed(toBytes(miniSecret, 'miniSecret'))) }
export function deriveMlDsa44Seed(miniSecret: BrowserByteLike): Uint8Array { return copyBytes(wasmSync().deriveMlDsa44Seed(toBytes(miniSecret, 'miniSecret'))) }
export function deriveSubstrateSuriAddress(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Uint8Array {
  return copyBytes(wasmSync().deriveSubstrateSuriAddress(mnemonic, password, suriPath, classicalScheme))
}
export function deriveSubstrateSuriPqSeed(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Uint8Array {
  return copyBytes(wasmSync().deriveSubstrateSuriPqSeed(mnemonic, password, suriPath, classicalScheme))
}
export function bip39SeedFromMnemonic(phrase: string, passphrase?: string | null): Uint8Array {
  return copyBytes(wasmSync().bip39SeedFromMnemonic(phrase, passphrase))
}
export function parseBip32Path(path: string): number[] { return Array.from(wasmSync().parseBip32Path(path)) }
export function ledgerPath(account?: number | null, index?: number | null): number[] { return Array.from(wasmSync().ledgerPath(account, index)) }
export function defaultEvmPath(index?: number | null): number[] { return Array.from(wasmSync().defaultEvmPath(index)) }
export function deriveLedgerAddress(seed: BrowserByteLike, path: Iterable<number>): Uint8Array {
  return copyBytes(wasmSync().deriveLedgerAddress(toBytes(seed, 'seed'), Uint32Array.from(path)))
}
export function deriveEvmAddress(seed: BrowserByteLike, path: Iterable<number>): Uint8Array {
  return copyBytes(wasmSync().deriveEvmAddress(toBytes(seed, 'seed'), Uint32Array.from(path)))
}
export function deriveLedgerPqSeed(seed: BrowserByteLike, path: Iterable<number>): Uint8Array {
  return copyBytes(wasmSync().deriveLedgerPqSeed(toBytes(seed, 'seed'), Uint32Array.from(path)))
}
export function deriveEvmPqSeed(seed: BrowserByteLike, path: Iterable<number>): Uint8Array {
  return copyBytes(wasmSync().deriveEvmPqSeed(toBytes(seed, 'seed'), Uint32Array.from(path)))
}
export function deriveLedgerHashedV1Seed(seed: BrowserByteLike, path: Iterable<number>): Uint8Array {
  return copyBytes(wasmSync().deriveLedgerHashedV1Seed(toBytes(seed, 'seed'), Uint32Array.from(path)))
}
export function deriveEvmHashedV1Seed(seed: BrowserByteLike, path: Iterable<number>): Uint8Array {
  return copyBytes(wasmSync().deriveEvmHashedV1Seed(toBytes(seed, 'seed'), Uint32Array.from(path)))
}
export function evmPath(index: number): string { return wasmSync().evmPath(index) }
export function evmBindMessage(genesisHash: BrowserByteLike, address: BrowserByteLike, pqPublic: BrowserByteLike): string {
  return wasmSync().evmBindMessage(toBytes(genesisHash, 'genesisHash'), toBytes(address, 'address'), toBytes(pqPublic, 'pqPublic'))
}
export function evmCommitmentBindMessage(genesisHash: BrowserByteLike, address: BrowserByteLike, alg: number, commitment: BrowserByteLike): Uint8Array {
  return copyBytes(wasmSync().evmCommitmentBindMessage(toBytes(genesisHash, 'genesisHash'), toBytes(address, 'address'), alg, toBytes(commitment, 'commitment')))
}
export function evmH160FromPublicKey(publicKey: BrowserByteLike): Uint8Array {
  return copyBytes(wasmSync().evmH160FromPublicKey(toBytes(publicKey, 'publicKey')))
}
export function evmH160FromPrivateKey(privateKey: BrowserByteLike): Uint8Array {
  return copyBytes(wasmSync().evmH160FromPrivateKey(toBytes(privateKey, 'privateKey')))
}
export function evmMappedAccount(address: BrowserByteLike): Uint8Array {
  return copyBytes(wasmSync().evmMappedAccount(toBytes(address, 'address')))
}
export function evmPqKeyFromMnemonic(mnemonic: string, path?: string | null, passphrase?: string | null): PqMigrationKeypair {
  return pqWrap(PqMigrationKeypair, wasmSync().evmPqKeyFromMnemonic(mnemonic, path, passphrase))
}
export function evmCommitmentSignatureFromPrivateKey(privateKey: BrowserByteLike, genesisHash: BrowserByteLike, address: BrowserByteLike, publicKey: BrowserByteLike, keyAlg?: number | null): Uint8Array {
  return copyBytes(wasmSync().evmCommitmentSignatureFromPrivateKey(toBytes(privateKey, 'privateKey'), toBytes(genesisHash, 'genesisHash'), toBytes(address, 'address'), toBytes(publicKey, 'publicKey'), keyAlg))
}
function normalizeEvmPqDerivation(raw: BrowserEvmPqDerivation): BrowserEvmPqDerivation {
  return {
    h160: copyBytes(raw.h160),
    mappedAccount: copyBytes(raw.mappedAccount),
    pqPublic: copyBytes(raw.pqPublic),
    ethSignature: copyBytes(raw.ethSignature),
    pqSignature: copyBytes(raw.pqSignature),
  }
}
export function evmBindFromMnemonic(mnemonic: string, genesisHash: BrowserByteLike, path?: string | null, passphrase?: string | null): BrowserEvmPqDerivation {
  return normalizeEvmPqDerivation(wasmSync().evmBindFromMnemonic(mnemonic, toBytes(genesisHash, 'genesisHash'), path, passphrase))
}
export function evmBindFromPrivateKey(privateKey: BrowserByteLike, pqKey: PqMigrationKeypair, genesisHash: BrowserByteLike): BrowserEvmPqDerivation {
  return normalizeEvmPqDerivation(wasmSync().evmBindFromPrivateKey(toBytes(privateKey, 'privateKey'), pqUnwrap<BrowserWasmPqMigrationKeypair>(pqKey), toBytes(genesisHash, 'genesisHash')))
}

export function shouldRunEpoch(state: BrowserEpochScheduleState, block: BrowserIntegerLike): boolean {
  return wasmSync().epochShouldRun(state, u64(block))
}
export function currentEpochPreRunCoinbase(state: BrowserEpochScheduleState, block: BrowserIntegerLike): bigint {
  return BigInt(wasmSync().epochCurrentPreRunCoinbase(state, u64(block)))
}
export function currentEpochWithLookahead(state: BrowserEpochScheduleState, block: BrowserIntegerLike): bigint {
  return BigInt(wasmSync().epochCurrentWithLookahead(state, u64(block)))
}
export function simulateRunCoinbase(state: BrowserEpochScheduleState, block: BrowserIntegerLike): BrowserEpochScheduleState {
  return wasmSync().epochSimulateRunCoinbase(state, u64(block))
}
export function advanceBlocks(state: BrowserEpochScheduleState, start: BrowserIntegerLike, end: BrowserIntegerLike): BrowserEpochScheduleState {
  return wasmSync().epochAdvanceBlocks(state, u64(start), u64(end))
}
export function predictFirstRevealBlock(state: BrowserEpochScheduleState, revealPeriodEpochs: BrowserIntegerLike): bigint {
  return BigInt(wasmSync().epochPredictFirstRevealBlock(state, u64(revealPeriodEpochs)))
}
export function predictFirstRevealBlockResult(state: BrowserEpochScheduleState, revealPeriodEpochs: BrowserIntegerLike): BrowserEpochScheduleResult {
  return wasmSync().epochPredictFirstRevealBlockResult(state, u64(revealPeriodEpochs))
}

export * from './gamma'
export * from './lending'
export * from './shield-carrier'
export type { GammaBalanceRecord, GammaDepositRecord, GammaMintQuote, TaoUsdPrice } from './reads/gamma'
export * from './wallet-registration'

export type { SubnetService } from './reads/subnets'
