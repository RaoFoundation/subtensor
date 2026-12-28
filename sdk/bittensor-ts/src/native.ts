/* eslint-disable @typescript-eslint/no-explicit-any */

import type {
  RustEpochScheduleState,
  RustKeypairKind,
  RustMapPair,
  RustPayloadParts,
  RustSignedExtrinsic,
  RustSignedExtrinsicParams,
  RustStorageChange,
  RustStorageEntry,
  RustTransactionParams,
} from './rust-bindings'

export interface NativeKeypairHandle {
  dummyAuthorization(): Buffer
  readonly accountType: string
  readonly signingScheme: string
  publicOnly(): NativeKeypairHandle
  atGeneration(generation: bigint): NativeKeypairHandle
  authorizationGeneration(): bigint
  authorizationDescriptor(): Buffer
  authorizationPublicKey(): Buffer
  authorizationCommitment(generation: bigint): Buffer
  authorizationCurrentCommitment(): Buffer
  authorizationNextCommitment(): Buffer
  receivingAddress(): string
  signAuthorization(payload: Buffer): Buffer
  pqProfile(): number
  withMigratedAccount(account: Buffer): NativeKeypairHandle
  readonly migratedAccountId?: Buffer | null
  readonly cryptoType: number
  readonly kind: RustKeypairKind
  readonly publicKey: Buffer
  readonly ss58Address: string
  readonly ss58Format: number
  derive(path: string): NativeKeypairHandle
  sign(message: Buffer): Buffer
  verify(message: Buffer, signature: Buffer): boolean
  encrypt(message: Buffer): Buffer
  decrypt(ciphertext: Buffer): Buffer
}

export interface NativeStorageEntry extends RustStorageEntry<Buffer> {}

export interface NativeStorageChange extends RustStorageChange {}

export interface NativeMapPair<K = unknown, V = unknown> extends RustMapPair<K, V> {}

export interface NativeBlockHeader {
  hash: string
  parentHash: string
  number: bigint
}

export interface NativeSubnetInfo {
  netuid: number
  tempo: number
  burnRao: string
  neuronCount: number
}

export interface NativeSubnetHyperparameter {
  name: string
  valueType: string
  value: unknown
}

export interface NativeSwapQuote {
  taoAmount: string
  alphaAmount: string
  taoFee: string
  alphaFee: string
  taoSlippage: string
  alphaSlippage: string
}

export interface NativeSignedExtrinsic {
  bytes: Buffer
  hash: string
}

export interface NativeTxParams extends RustTransactionParams<Buffer, bigint> {
  tip: bigint
}

export interface NativeSignerPayload {
  address: string
  blockHash: string
  blockNumber: string
  era: string
  genesisHash: string
  method: string
  nonce: string
  signedExtensions: string[]
  specVersion: string
  tip: string
  transactionVersion: string
  version: number
  assetId?: string | null
  metadataHash?: string | null
  mode?: number | null
}

export interface NativeExtrinsicParams extends RustSignedExtrinsicParams<bigint> {
  tip: bigint
  metadataHashEnabled: boolean
}

export interface NativePartialDecode {
  value: unknown
  offset: number
  remaining: number
}

export interface NativeCursorHandle {
  readonly data: Buffer
  readonly offset: number
  readonly remaining: number
  readonly strict: boolean
  setStrict(strict: boolean): void
  seek(offset: number): void
  reset(data: Buffer, strict: boolean, offset: number): void
  take(length: number): Buffer
  byte(): number
  decodeCompactU128(): bigint
  decodeCompactLength(): bigint
}

export interface NativeCursorConstructor {
  fromBytes(data: Buffer, strict: boolean, offset: number): NativeCursorHandle
}

export interface NativeRuntimeHandle {
  supportsMldsaProfile(profile: number): boolean
  readonly specVersion: number
  readonly transactionVersion: number
  readonly ss58Format: number
  readonly isV15: boolean
  readonly extrinsicVersion: number
  readonly outerEventType?: number | null
  readonly metadataBytes: Buffer
  decode(typeString: string, data: Buffer, strict: boolean): unknown
  decodePartial(
    typeString: string,
    data: Buffer,
    offset: number,
    strict: boolean,
  ): NativePartialDecode
  decodeTypeId(typeId: number, data: Buffer, strict: boolean): unknown
  decodeTypeIdPartial(
    typeId: number,
    data: Buffer,
    offset: number,
    strict: boolean,
  ): NativePartialDecode
  decodeBatch(typeStrings: string[], data: Buffer[]): unknown[]
  encode(typeString: string, value: unknown): Buffer
  encodeTypeId(typeId: number, value: unknown): Buffer
  typeIdOf(name: string): number | null | undefined
  typeNameOf(id: number): string | null | undefined
  typeSpec(typeString: string): unknown
  decodeSpec(spec: unknown, data: Buffer, strict: boolean): unknown
  decodeSpecDescriptor(spec: unknown, data: Buffer, strict: boolean): unknown
  decodeValue(
    spec: unknown,
    data: Buffer,
    offset: number,
    strict: boolean,
  ): NativePartialDecode
  decodeValueDescriptor(
    spec: unknown,
    data: Buffer,
    offset: number,
    strict: boolean,
  ): NativePartialDecode
  decodeTypeIdDescriptor(typeId: number, data: Buffer, strict: boolean): unknown
  decodeTypeIdDescriptorPartial(
    typeId: number,
    data: Buffer,
    offset: number,
    strict: boolean,
  ): NativePartialDecode
  encodeSpec(spec: unknown, value: unknown): Buffer
  encodeSpecDescriptor(spec: unknown, value: unknown): Buffer
  encodeValue(spec: unknown, value: unknown, prefix?: Buffer | null): Buffer
  encodeValueDescriptor(spec: unknown, value: unknown, prefix?: Buffer | null): Buffer
  encodeId(typeId: number, value: unknown, prefix?: Buffer | null): Buffer
  encodeIdDescriptor(typeId: number, value: unknown, prefix?: Buffer | null): Buffer
  coerceAccountId(value: unknown): Buffer
  coerceAccountIdDescriptor(value: unknown): Buffer
  resolveType(id: number): unknown
  registryJson(): string
  registry(): unknown
  pallet(name: string): unknown | null | undefined
  palletAt(index: number): unknown | null | undefined
  pallets(): unknown[]
  extrinsicInfo(): unknown
  runtimeApis(): unknown
  encodeRuntimeApiInput(api: string, method: string, params: unknown): Buffer
  runtimeApiInfos(): unknown
  runtimeSnapshot(): unknown
  composeCall(pallet: string, fn: string, params: unknown): Buffer
  decodeCall(data: Buffer): unknown
  decodeCallValue(
    data: Buffer,
    offset: number,
    strict: boolean,
  ): NativePartialDecode
  decodeCallValueDescriptor(
    data: Buffer,
    offset: number,
    strict: boolean,
  ): NativePartialDecode
  storageEntry(pallet: string, storageFunction: string): NativeStorageEntry
  storagePrefix(pallet: string, storageFunction: string): Buffer
  storageKey(pallet: string, storageFunction: string, params: unknown): Buffer
  storageKeyBatch(
    pallet: string,
    storageFunction: string,
    paramsList: unknown,
  ): Buffer[]
  decodeStorageKeyParams(
    pallet: string,
    storageFunction: string,
    key: Buffer,
    fixed: number,
  ): unknown
  decodeMapPairs(
    pallet: string,
    storageFunction: string,
    rawKeys: Buffer[],
    rawValues: Buffer[],
    fixed: number,
  ): NativeMapPair[]
  decodeMapChanges(
    pallet: string,
    storageFunction: string,
    changes: NativeStorageChange[],
    fixed: number,
  ): NativeMapPair[]
  constant(pallet: string, name: string): { found: boolean; value: unknown }
  constantInfo(pallet: string, name: string): unknown | null | undefined
  moduleError(moduleIndex: number, errorIndex: number): { name: string; docs: string[] }
  signedExtensionIdentifiers(): string[]
  encodeEra(era: unknown): Buffer
  signaturePayloadParts(params: NativeTxParams): RustPayloadParts<Buffer>
  signaturePayload(callData: Buffer, params: NativeTxParams): Buffer
  signerPayload(
    address: string,
    callData: Buffer,
    params: NativeTxParams,
  ): NativeSignerPayload
  encodeSignedExtrinsic(
    callData: Buffer,
    publicKey: Buffer,
    signature: Buffer,
    signatureVersion: number,
    params: NativeExtrinsicParams,
  ): RustSignedExtrinsic<Buffer>
  encodePqCommitmentExtrinsic(
    callData: Buffer,
    publicKey: Buffer,
    signature: Buffer,
    signatureVersion: number,
    params: NativeExtrinsicParams,
  ): RustSignedExtrinsic<Buffer>
  encodeSlhPqMigrationExtrinsic(
    callData: Buffer,
    publicKey: Buffer,
    signature: Buffer,
    signatureVersion: number,
    params: NativeExtrinsicParams,
  ): RustSignedExtrinsic<Buffer>
  encodeMlDsa44PqMigrationExtrinsic(
    callData: Buffer,
    publicKey: Buffer,
    signature: Buffer,
    signatureVersion: number,
    params: NativeExtrinsicParams,
  ): RustSignedExtrinsic<Buffer>
  pqSignaturePayload(
    callData: Buffer,
    account: Buffer,
    params: NativeTxParams,
  ): Buffer
  decodeExtrinsic(data: Buffer, strict: boolean): unknown
  runtimeApiMap(): unknown
  metadataIr(): unknown
}

export interface NativeRuntimeConstructor {
  fromMetadata(
    metadataBytes: Buffer,
    specVersion: number,
    transactionVersion: number,
    ss58Format: number,
  ): NativeRuntimeHandle
}

export interface NativeEpochScheduleState extends RustEpochScheduleState<bigint> {}

export interface NativeLedgerHandle {
  appVersion(): Promise<{ major: number; minor: number; patch: number }>
  address(
    account: number,
    index: number,
    ss58Prefix: number,
    confirm: boolean,
  ): Promise<{ publicKey: Buffer; ss58Address: string }>
  sign(account: number, index: number, payload: Buffer, proof: Buffer): Promise<Buffer>
}

export interface NativeLedgerConstructor {
  open(): Promise<NativeLedgerHandle>
}

export interface NativePolicyOptions {
  maxFeeRao?: bigint | null
  maxSpendRao?: bigint | null
  allowedNetuids?: number[] | null
  allowRawCalls?: boolean | null
  allowGlobal?: boolean | null
}

export interface NativePlan {
  op: string
  summary: string
  signerRole: string
  signerAddress: string
  feeRao?: string | null
  warnings: string[]
  violations: string[]
  ok: boolean
  callData: Buffer
}

export interface NativeExternalSigningOptions {
  nonce?: bigint | null
  period?: bigint | null
  immortal?: boolean | null
  tip?: bigint | null
  tipAssetId?: bigint | null
  metadataHashMode?: 'auto' | 'disabled' | 'explicit' | string | null
  metadataHash?: Buffer | null
}

export interface NativeSubmitOptions {
  waitForInclusion?: boolean | null
  waitForFinalization?: boolean | null
  timeoutMs?: bigint | null
}

export interface NativeCancellationTokenHandle {
  readonly cancelled: boolean
  cancel(): void
}

export interface NativeCancellationTokenConstructor {
  new(): NativeCancellationTokenHandle
}

export interface NativeExternalSigner {
  signerAddress: string
  publicKey: Buffer
  cryptoType: number
  requiresMetadataProof: boolean
}

export interface NativeChainInfo {
  specVersion: number
  specName: string
  base58Prefix: number
  decimals: number
  tokenSymbol: string
}

export interface NativeExternalSigningPlanHandle {
  readonly callData: Buffer
  readonly signerAddress: string
  readonly publicKey: Buffer
  readonly cryptoType: number
  readonly nonce: bigint
  readonly payload: Buffer
  readonly includedInExtrinsic: Buffer
  readonly includedInSignedData: Buffer
  readonly metadataHash?: Buffer | null
  readonly metadataProof?: Buffer | null
  readonly runtime: NativeRuntimeHandle
  readonly txParams: NativeTxParams
  readonly signerPayload: NativeSignerPayload
  readonly chainInfo?: NativeChainInfo | null
  readonly feeRao?: string | null
  readonly runtimeSpecVersion: number
  readonly runtimeTransactionVersion: number
  readonly warnings: string[]
}

export interface NativeDispatchError {
  pallet?: string | null
  name: string
  docs: string[]
  semanticCode: string
}

export interface NativeTxOutcome {
  success: boolean
  extrinsicHash: string
  blockHash?: string | null
  blockNumber?: bigint | null
  extrinsicIndex?: number | null
  feeRao?: string | null
  events: unknown[]
  error?: NativeDispatchError | null
  message: string
  data: unknown
}

export interface NativePolicyHandle {
  readonly allowRawCalls: boolean
  readonly allowGlobal: boolean
  check(intent: NativeIntentCallHandle, feeRao?: bigint | null): string[]
}

export interface NativePolicyConstructor {
  fromOptions(options?: NativePolicyOptions | null): NativePolicyHandle
}

export interface NativeIntentCallHandle {
  readonly op: string
  readonly summary: string
  readonly signerRole: string
  readonly pallet: string
  readonly callFunction: string
  readonly params: unknown
  withSummary(summary: string): NativeIntentCallHandle
  forceRaw(): NativeIntentCallHandle
  spend(kind: number, amountRao?: bigint | null): NativeIntentCallHandle
  touches(netuids: number[]): NativeIntentCallHandle
  affectsAllSubnets(): NativeIntentCallHandle
  asCallTuple(): unknown[]
}

export interface NativeIntentCallConstructor {
  moveStakeLimit(originHotkey: string, originNetuid: number, destinationHotkey: string, destinationNetuid: number, amountAlphaRao: bigint, limitPrice: bigint, allowPartial: boolean): NativeIntentCallHandle
  transferStakeAndHotkey(destinationColdkey: string, originHotkey: string, destinationHotkey: string, originNetuid: number, destinationNetuid: number, amountAlphaRao: bigint): NativeIntentCallHandle
  setTake(client: NativeClientHandle, hotkey: string, take: number): Promise<NativeIntentCallHandle>
  batch(client: NativeClientHandle, children: NativeIntentCallHandle[]): Promise<NativeIntentCallHandle>
  rawCall(
    op: string,
    signerRole: number,
    pallet: string,
    callFunction: string,
    params: unknown,
  ): NativeIntentCallHandle
  transfer(dest: string, amountRao: bigint): NativeIntentCallHandle
  fundEvmKey(mirror: string, amountRao: bigint): NativeIntentCallHandle
  transferAllowDeath(dest: string, amountRao: bigint): NativeIntentCallHandle
  transferAll(dest: string, keepAlive: boolean): NativeIntentCallHandle
  addStake(hotkey: string, netuid: number, amountRao: bigint): NativeIntentCallHandle
  addStakeLimit(
    hotkey: string,
    netuid: number,
    amountRao: bigint,
    limitPriceRao: bigint,
    allowPartial: boolean,
  ): NativeIntentCallHandle
  removeStake(hotkey: string, netuid: number, amountAlphaRao: bigint): NativeIntentCallHandle
  removeStakeLimit(
    hotkey: string,
    netuid: number,
    amountAlphaRao: bigint,
    limitPriceRao: bigint,
    allowPartial: boolean,
  ): NativeIntentCallHandle
  registerSubnet(hotkey: string): NativeIntentCallHandle
  startCall(netuid: number): NativeIntentCallHandle
  setWeights(
    netuid: number,
    dests: number[],
    weights: number[],
    versionKey: bigint,
  ): NativeIntentCallHandle
  serveAxon(
    netuid: number,
    version: number,
    ip: bigint,
    port: number,
    ipType: number,
    protocol: number,
  ): NativeIntentCallHandle
  burnedRegister(netuid: number, hotkey: string): NativeIntentCallHandle
  rootRegister(hotkey: string): NativeIntentCallHandle
  moveStake(
    originHotkey: string,
    originNetuid: number,
    destinationHotkey: string,
    destinationNetuid: number,
    amountAlphaRao: bigint,
  ): NativeIntentCallHandle
  swapStake(
    hotkey: string,
    originNetuid: number,
    destinationNetuid: number,
    amountAlphaRao: bigint,
  ): NativeIntentCallHandle
  transferStake(
    destinationColdkey: string,
    hotkey: string,
    originNetuid: number,
    destinationNetuid: number,
    amountAlphaRao: bigint,
  ): NativeIntentCallHandle
  unstakeAll(hotkey: string): NativeIntentCallHandle
  unstakeAllAlpha(hotkey: string): NativeIntentCallHandle
  setHyperparameter(netuid: number, name: string, value: unknown): NativeIntentCallHandle
  setRootClaimType(claimType: string, subnets?: number[] | null): NativeIntentCallHandle
}

export interface NativeNonceObservationHandle {
  included(): Promise<void>
}

export interface NativeClientHandle {
  currentRuntime(): Promise<NativeRuntimeHandle>
  blockTime(): Promise<bigint>
  decodeCall(data: Buffer): unknown
  estimateWeight(callData: Buffer, signer: NativeKeypairHandle): Promise<unknown>
  submitShielded(callData: Buffer, signer: NativeKeypairHandle, waitForFinalization?: boolean | null): Promise<NativeTxOutcome>
  readonly endpoint: string
  readonly ss58Format: number
  readonly genesisHash: Buffer
  blockHash(block?: bigint | null): Promise<string>
  finalizedHead(): Promise<string>
  blockNumber(blockHash?: string | null): Promise<bigint>
  header(blockHash?: string | null): Promise<NativeBlockHeader>
  readCatalog(): string[]
  refreshRuntime(): Promise<boolean>
  runtime(): NativeRuntimeHandle
  rpcValue(method: string, params: unknown, timeoutMs?: bigint | null, cancellation?: NativeCancellationTokenHandle | null): Promise<unknown>
  chainInfo(): Promise<NativeChainInfo>
  composeCall(pallet: string, callFunction: string, params: unknown): Promise<Buffer>
  decodeScale(typeName: string, data: Buffer): unknown
  constant(pallet: string, name: string): unknown
  query(pallet: string, storage: string, params: unknown, blockHash?: string | null): Promise<unknown>
  queryBatch(pallet: string, storage: string, paramSets: unknown, blockHash?: string | null): Promise<unknown[]>
  queryMap(pallet: string, storage: string, fixedParams: unknown, blockHash?: string | null): Promise<NativeMapPair[]>
  runtimeCall(api: string, method: string, params: unknown, blockHash?: string | null): Promise<unknown>
  accountNextIndex(address: string): Promise<bigint>
  reserveNonces(address: string, count: bigint): Promise<bigint>
  observeNonce(address: string, nonce: bigint): Promise<NativeNonceObservationHandle | null | undefined>
  releaseNonces(address: string, nonce: bigint, count: bigint): Promise<void>
  invalidateNonce(address: string): Promise<void>
  signExtrinsic(
    callData: Buffer,
    signer: NativeKeypairHandle,
    nonce: bigint,
    period?: bigint | null,
  ): Promise<NativeSignedExtrinsic>
  estimateFee(callData: Buffer, signer: NativeKeypairHandle): Promise<string>
  submit(
    callData: Buffer,
    signer: NativeKeypairHandle,
    nonce?: bigint | null,
    period?: bigint | null,
    options?: NativeSubmitOptions | null,
    cancellation?: NativeCancellationTokenHandle | null,
  ): Promise<NativeTxOutcome>
  submitEncoded(
    extrinsic: Buffer,
    expectedHash: string,
    options?: NativeSubmitOptions | null,
    cancellation?: NativeCancellationTokenHandle | null,
  ): Promise<NativeTxOutcome>
  externalSigningPlan(
    callData: Buffer,
    signer: NativeExternalSigner,
    options?: NativeExternalSigningOptions | null,
  ): Promise<NativeExternalSigningPlanHandle>
  externalSigningPlanForIntent(
    intent: NativeIntentCallHandle,
    signer: NativeExternalSigner,
    policy: NativePolicyHandle,
    options?: NativeExternalSigningOptions | null,
  ): Promise<NativeExternalSigningPlanHandle>
  estimateFeeExternal(plan: NativeExternalSigningPlanHandle): Promise<string>
  cancelExternalSigningPlan(plan: NativeExternalSigningPlanHandle): Promise<void>
  assembleExternal(
    plan: NativeExternalSigningPlanHandle,
    signature: Buffer,
    cryptoType?: number | null,
  ): Promise<NativeSignedExtrinsic>
  submitExternal(
    plan: NativeExternalSigningPlanHandle,
    signature: Buffer,
    options?: NativeSubmitOptions | null,
    cryptoType?: number | null,
    cancellation?: NativeCancellationTokenHandle | null,
  ): Promise<NativeTxOutcome>
  balanceRao(address: string): Promise<string>
  existentialDepositRao(): Promise<string>
  subnets(blockHash?: string | null): Promise<NativeSubnetInfo[]>
  metagraph(netuid: number, blockHash?: string | null): Promise<unknown>
  neurons(netuid: number, blockHash?: string | null): Promise<unknown[]>
  subnetHyperparameters(netuid: number, blockHash?: string | null): Promise<NativeSubnetHyperparameter[] | null>
  stakeRao(coldkey: string, hotkey: string, netuid: number, blockHash?: string | null): Promise<string>
  quoteStake(netuid: number, amountRao: bigint, blockHash?: string | null): Promise<NativeSwapQuote>
  composeIntent(intent: NativeIntentCallHandle): Promise<Buffer>
  generatePqConsensusKeys(scheme: string, account: string, suri?: string | null): Promise<NativePqConsensusKeys>
}

export interface NativeClientConstructor {
  connect(endpoint: string): Promise<NativeClientHandle>
  connectEndpoints(endpoints: string[]): Promise<NativeClientHandle>
}

export interface NativeWalletHandle {}

export interface NativeWalletConstructor {
  fromKeypairs(coldkey: NativeKeypairHandle, hotkey: NativeKeypairHandle): NativeWalletHandle
  fromUris(coldkeyUri: string, hotkeyUri: string): NativeWalletHandle
}

export interface NativeExecutorHandle {
  planWithProxy(intent: NativeIntentCallHandle, wallet: NativeWalletHandle, policy?: NativePolicyHandle | null, proxyFor?: string | null, proxyType?: string | null): Promise<NativePlan>
  executeWith(intent: NativeIntentCallHandle, wallet: NativeWalletHandle, policy?: NativePolicyHandle | null, proxyFor?: string | null, proxyType?: string | null, waitForFinalization?: boolean | null): Promise<NativeTxOutcome>
  plan(intent: NativeIntentCallHandle, wallet: NativeWalletHandle): Promise<NativePlan>
  planWithPolicy(
    intent: NativeIntentCallHandle,
    wallet: NativeWalletHandle,
    policy: NativePolicyHandle,
  ): Promise<NativePlan>
  execute(
    intent: NativeIntentCallHandle,
    wallet: NativeWalletHandle,
    waitForFinalization?: boolean | null,
  ): Promise<NativeTxOutcome>
  submitShielded(intent: NativeIntentCallHandle, wallet: NativeWalletHandle): Promise<NativeTxOutcome>
}

export interface NativeExecutorConstructor {
  fromClient(client: NativeClientHandle): NativeExecutorHandle
  withPolicy(client: NativeClientHandle, policy: NativePolicyHandle): NativeExecutorHandle
}

export interface NativePowSolution {
  nonce: bigint
  work: Buffer
}

export interface NativePowGpuDevice {
  id: number
  name: string
  vendor: string
}

export interface NativePowGpuMinerHandle {
  devices(): NativePowGpuDevice[]
  mine(prefix: Buffer, difficulty: bigint, start: bigint, attemptsPerDevice: number): Promise<NativePowSolution | null>
}

export interface NativePowGpuMinerConstructor {
  create(deviceIds?: number[] | null): Promise<NativePowGpuMinerHandle>
}

export interface NativeEvmPqDerivation {
  h160: Buffer
  mappedAccount: Buffer
  pqPublic: Buffer
  ethSignature: Buffer
  pqSignature: Buffer
}

export interface NativePqConsensusKeys {
  aura: Buffer
  grandpa: Buffer
  auraProofOfPossession: Buffer
  grandpaProofOfPossession: Buffer
}

export interface NativeP384RollingKeypairHandle {
  readonly publicKey: Buffer
  readonly commitment: Buffer
  readonly index: number
  sign(payload: Buffer): Buffer
  signTransition(payload: Buffer, nextAlg: number, nextHash: Buffer): Buffer
  nextKeypair(): NativeP384RollingKeypairHandle
}

export interface NativeP384RollingKeypairConstructor {
  fromPqSeed(pqSeed: Buffer, index: number): NativeP384RollingKeypairHandle
  fromMiniSecret(miniSecret: Buffer, index: number): NativeP384RollingKeypairHandle
  fromSeed(seed: Buffer, index: number): NativeP384RollingKeypairHandle
  recover(seed: Buffer, commitment: Buffer, scanLimit: number): NativeP384RollingKeypairHandle
  recoverFrom(seed: Buffer, expectedCommitment: Buffer, startIndex: number, maxSteps: number): NativeP384RollingKeypairHandle | null | undefined
}

export interface NativeLoadedPqKeypairHandle {
  readonly keypair: NativePqMigrationKeypairHandle
  readonly boundAddress: Buffer
}

export interface NativePqMigrationKeypairHandle {
  readonly publicKey: Buffer
  readonly pqSeedBytes: Buffer
  p384RollingKeypair(index: number): NativeP384RollingKeypairHandle
  recoverP384Rolling(expectedCommitment: Buffer, startIndex?: number | null, maxSteps?: number | null): NativeP384RollingKeypairHandle | null | undefined
  signEcBinding(genesisHash: Buffer, account: Buffer): Buffer
  signer(boundAddress: Buffer): NativePqMigrationSignerHandle
  save(path: string, password: string, boundAddress: Buffer, overwrite?: boolean | null): void
}

export interface NativePqMigrationKeypairConstructor {
  generate(): NativePqMigrationKeypairHandle
  fromMiniSecret(miniSecret: Buffer): NativePqMigrationKeypairHandle
  fromMnemonic(mnemonic: string, password?: string | null): NativePqMigrationKeypairHandle
  fromPqSeed(seed: Buffer): NativePqMigrationKeypairHandle
  load(path: string, password: string, boundAddress?: Buffer | null): NativeLoadedPqKeypairHandle
}

export interface NativePqMigrationSignerHandle {
  readonly address: Buffer
  readonly boundAddress: Buffer
  readonly publicKey: Buffer
  readonly pqSeed: Buffer
  readonly signatureVersion: number
  p384RollingKeypair(index: number): NativeP384RollingKeypairHandle
  recoverP384Rolling(expectedCommitment: Buffer, startIndex?: number | null, maxSteps?: number | null): NativeP384RollingKeypairHandle | null | undefined
  signP384Rolling(index: number, payload: Buffer): Buffer
  signP384Transition(index: number, payload: Buffer, nextAlg: number, nextHash: Buffer): Buffer
  signReveal(payload: Buffer): Buffer
  sign(payload: Buffer): Buffer
  signH160Binding(genesisHash: Buffer, h160: Buffer): Buffer
}

export interface NativePqMigrationSignerConstructor {
  fromKeyfile(path: string, password: string, boundAddress: Buffer): NativePqMigrationSignerHandle
}

export interface NativeLoadedSlhPqKeypairHandle {
  readonly keypair: NativeSlhPqMigrationKeypairHandle
  readonly boundAddress: Buffer
}

export interface NativeSlhPqMigrationKeypairHandle {
  readonly publicKey: Buffer
  readonly pqSeedBytes: Buffer
  signEcBinding(genesisHash: Buffer, account: Buffer): Buffer
  signer(boundAddress: Buffer): NativeSlhPqMigrationSignerHandle
  save(path: string, password: string, boundAddress: Buffer, overwrite?: boolean | null): void
}

export interface NativeSlhPqMigrationKeypairConstructor {
  generate(): NativeSlhPqMigrationKeypairHandle
  fromMiniSecret(miniSecret: Buffer): NativeSlhPqMigrationKeypairHandle
  fromMnemonic(mnemonic: string, password?: string | null): NativeSlhPqMigrationKeypairHandle
  fromPqSeed(seed: Buffer): NativeSlhPqMigrationKeypairHandle
  load(path: string, password: string, boundAddress?: Buffer | null): NativeLoadedSlhPqKeypairHandle
}

export interface NativeSlhPqMigrationSignerHandle {
  readonly address: Buffer
  readonly boundAddress: Buffer
  readonly publicKey: Buffer
  readonly signatureVersion: number
  sign(payload: Buffer): Buffer
}

export interface NativeSlhPqMigrationSignerConstructor {
  fromKeyfile(path: string, password: string, boundAddress: Buffer): NativeSlhPqMigrationSignerHandle
}

export interface NativeLoadedMlDsa44PqKeypairHandle {
  readonly keypair: NativeMlDsa44PqMigrationKeypairHandle
  readonly boundAddress: Buffer
}

export interface NativeMlDsa44PqMigrationKeypairHandle {
  readonly publicKey: Buffer
  readonly pqSeedBytes: Buffer
  signEcBinding(genesisHash: Buffer, account: Buffer): Buffer
  signer(boundAddress: Buffer): NativeMlDsa44PqMigrationSignerHandle
  save(path: string, password: string, boundAddress: Buffer, overwrite?: boolean | null): void
}

export interface NativeMlDsa44PqMigrationKeypairConstructor {
  generate(): NativeMlDsa44PqMigrationKeypairHandle
  fromMiniSecret(miniSecret: Buffer): NativeMlDsa44PqMigrationKeypairHandle
  fromMnemonic(mnemonic: string, password?: string | null): NativeMlDsa44PqMigrationKeypairHandle
  fromPqSeed(seed: Buffer): NativeMlDsa44PqMigrationKeypairHandle
  load(path: string, password: string, boundAddress?: Buffer | null): NativeLoadedMlDsa44PqKeypairHandle
}

export interface NativeMlDsa44PqMigrationSignerHandle {
  readonly address: Buffer
  readonly boundAddress: Buffer
  readonly publicKey: Buffer
  readonly signatureVersion: number
  sign(payload: Buffer): Buffer
}

export interface NativeMlDsa44PqMigrationSignerConstructor {
  fromKeyfile(path: string, password: string, boundAddress: Buffer): NativeMlDsa44PqMigrationSignerHandle
}

export interface NativeBinding {
  policyEvaluate(operation: string, input: string): string
  messagingCall(operation: string, input: string, signer?: NativeKeypairHandle | null): string
  intentOperation(op: string, params: unknown): NativeIntentCallHandle
  intentDescriptor(client: NativeClientHandle, descriptor: unknown): NativeIntentCallHandle
  NativePowGpuMiner: NativePowGpuMinerConstructor
  powSeal(prefix: Buffer, nonce: bigint): Buffer
  powPrefixLength(): number
  powMaxBatch(): number
  powMineCpu(prefix: Buffer, difficulty: bigint, start: bigint, attempts: number): Promise<NativePowSolution | null>
  powGpuDevices(): Promise<NativePowGpuDevice[]>
  NativeKeypair: { readonly prototype: NativeKeypairHandle }
  NativeRuntime: NativeRuntimeConstructor
  NativeCursor: NativeCursorConstructor
  NativeLedgerDevice: NativeLedgerConstructor
  NativeSignerRole: { readonly Coldkey: number; readonly Hotkey: number }
  NativeSpendKind: { readonly None: number; readonly Bounded: number; readonly Unbounded: number }
  NativePolicy: NativePolicyConstructor
  NativeIntentCall: NativeIntentCallConstructor
  NativeExternalSigningPlan: { readonly prototype: NativeExternalSigningPlanHandle }
  NativeNonceObservation: { readonly prototype: NativeNonceObservationHandle }
  NativeCancellationToken: NativeCancellationTokenConstructor
  NativeClient: NativeClientConstructor
  NativeWallet: NativeWalletConstructor
  NativeExecutor: NativeExecutorConstructor
  NativeP384RollingKeypair: NativeP384RollingKeypairConstructor
  NativePqMigrationKeypair: NativePqMigrationKeypairConstructor
  NativePqMigrationSigner: NativePqMigrationSignerConstructor
  NativeSlhPqMigrationKeypair: NativeSlhPqMigrationKeypairConstructor
  NativeSlhPqMigrationSigner: NativeSlhPqMigrationSignerConstructor
  NativeMlDsa44PqMigrationKeypair: NativeMlDsa44PqMigrationKeypairConstructor
  NativeMlDsa44PqMigrationSigner: NativeMlDsa44PqMigrationSignerConstructor
  NativeLoadedPqKeypair: { readonly prototype: NativeLoadedPqKeypairHandle }
  NativeLoadedSlhPqKeypair: { readonly prototype: NativeLoadedSlhPqKeypairHandle }
  NativeLoadedMlDsa44PqKeypair: { readonly prototype: NativeLoadedMlDsa44PqKeypairHandle }

  bindingVersion(): string
  ledgerEnabled(): boolean
  pqProverEnabled(): boolean
  pqMigrationSignatureVersion(): number
  pqSlhMigrationSignatureVersion(): number
  pqMlDsa44SignatureVersion(): number
  wireTag(): string
  wireRoundtrip(value: unknown): unknown
  valueToCorpusJson(value: unknown): unknown
  u256LeToDecimal(raw: Buffer): string
  coreValueDescriptorRoundtrip(value: unknown): unknown
  coreValueDescriptorToWire(value: unknown): unknown
  wireToCoreValueDescriptor(value: unknown): unknown
  coreValueDescriptorToCorpusJson(value: unknown): unknown
  coreValueDescriptorDisplay(value: unknown): string
  coreValueString(value: string): unknown
  coreValueHex(value: Buffer): unknown
  coreValueRecord(fields: Array<{ name: string; value: unknown }>): unknown
  coreValueNull(): unknown
  coreValueBool(value: boolean): unknown
  coreValueInt(value: bigint): unknown
  coreValueUint(value: bigint): unknown
  coreValueU256Le(raw: Buffer): unknown
  coreValueBytes(value: Buffer): unknown
  coreValueList(items: unknown[]): unknown
  coreValueTuple(items: unknown[]): unknown
  coreValueDict(entries: Array<{ key: unknown; value: unknown }>): unknown

  keypairFromDescriptor(descriptor: Buffer, ss58Format: number): NativeKeypairHandle
  keypairFromHashedDescriptorForAccount(descriptor: Buffer, account: Buffer, ss58Format?: number | null): NativeKeypairHandle
  keypairFromMigratedSeed(masterSeed: Buffer, account: Buffer, cryptoType?: number | null, ss58Format?: number | null): NativeKeypairHandle
  decodeReceivingAddress(address: string): Buffer
  encodeReceivingAddress(descriptor: Buffer): string
  verifyAuthorization(proof: Buffer, payload: Buffer, descriptor: Buffer, generation: bigint, commitment: Buffer, account?: Buffer | null): boolean
  rejectsLegacyPublicKeys(account: Buffer): boolean
  hashedV1AlgByte(cryptoType: number): number
  deriveHashedV1MigrationSeed(miniSecret: Buffer): Buffer
  scopeHashedV1MigrationSeed(seed: Buffer, account: Buffer, genesis: Buffer, algorithm: number): Buffer
  deriveSubstrateSuriHashedV1Seed(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Buffer
  verifyPqTransaction(publicKey: Buffer, payload: Buffer, signature: Buffer): boolean
  verifySlhPqTransaction(publicKey: Buffer, payload: Buffer, signature: Buffer): boolean
  verifyMlDsa44PqTransaction(publicKey: Buffer, payload: Buffer, signature: Buffer): boolean
  verifyP384RollingSignature(publicKey: Buffer, signature: Buffer, payload: Buffer, next: Buffer): boolean
  verifyP384TransitionSignature(publicKey: Buffer, signature: Buffer, payload: Buffer, nextAlg: number, nextHash: Buffer): boolean
  miniSecretFromMnemonic(mnemonic: string, password?: string | null): Buffer
  derivePqSeed(miniSecret: Buffer): Buffer
  deriveSlhPqSeed(miniSecret: Buffer): Buffer
  deriveMlDsa44Seed(miniSecret: Buffer): Buffer
  deriveSubstrateSuriAddress(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Buffer
  deriveSubstrateSuriPqSeed(mnemonic: string, password?: string | null, suriPath?: string | null, classicalScheme?: number | null): Buffer
  bip39SeedFromMnemonic(phrase: string, passphrase?: string | null): Buffer
  parseBip32Path(path: string): number[]
  ledgerPath(account?: number | null, index?: number | null): number[]
  defaultEvmPath(index?: number | null): number[]
  deriveLedgerAddress(seed: Buffer, path: number[]): Buffer
  deriveEvmAddress(seed: Buffer, path: number[]): Buffer
  deriveLedgerPqSeed(seed: Buffer, path: number[]): Buffer
  deriveEvmPqSeed(seed: Buffer, path: number[]): Buffer
  deriveLedgerHashedV1Seed(seed: Buffer, path: number[]): Buffer
  deriveEvmHashedV1Seed(seed: Buffer, path: number[]): Buffer
  pqConsensusKeysDecode(data: Buffer): NativePqConsensusKeys
  pqConsensusKeysDecodeForScheme(data: Buffer, scheme: string): NativePqConsensusKeys
  evmPath(index: number): string
  evmBindMessage(genesisHash: Buffer, address: Buffer, pqPublic: Buffer): string
  evmCommitmentBindMessage(genesisHash: Buffer, address: Buffer, alg: number, commitment: Buffer): Buffer
  evmH160FromPublicKey(publicKey: Buffer): Buffer
  evmH160FromPrivateKey(privateKey: Buffer): Buffer
  evmMappedAccount(address: Buffer): Buffer
  evmPrivateKeyFromMnemonic(mnemonic: string, path?: string | null, passphrase?: string | null): Buffer
  evmPqKeyFromMnemonic(mnemonic: string, path?: string | null, passphrase?: string | null): NativePqMigrationKeypairHandle
  evmCommitmentSignatureFromPrivateKey(privateKey: Buffer, genesisHash: Buffer, address: Buffer, publicKey: Buffer, keyAlg?: number | null): Buffer
  evmBindFromMnemonic(mnemonic: string, genesisHash: Buffer, path?: string | null, passphrase?: string | null): NativeEvmPqDerivation
  evmBindFromPrivateKey(privateKey: Buffer, pqKey: NativePqMigrationKeypairHandle, genesisHash: Buffer): NativeEvmPqDerivation
  migrateProof(miniSecret: Buffer, pqPublic: Buffer, keyAlg: number, genesisHash: Buffer, classicalScheme?: number | null): Promise<unknown>
  proveMnemonicMigration(mnemonic: string, pqPublic: Buffer, keyAlg: number, genesisHash: Buffer, password?: string | null, suriPath?: string | null, expectedAddress?: Buffer | null, classicalScheme?: number | null): Promise<unknown>
  proveLedgerMigration(seed: Buffer, path: number[], addr: Buffer, pqPublic: Buffer, keyAlg: number, genesisHash: Buffer): Promise<unknown>
  proveEvmMigration(seed: Buffer, path: number[], addr: Buffer, pqPublic: Buffer, keyAlg: number, genesisHash: Buffer): Promise<unknown>
  proveLedgerMnemonicMigration(mnemonic: string, path: number[], addr: Buffer, pqPublic: Buffer, keyAlg: number, genesisHash: Buffer, passphrase?: string | null): Promise<unknown>
  proveEvmMnemonicMigration(mnemonic: string, path: number[], addr: Buffer, pqPublic: Buffer, keyAlg: number, genesisHash: Buffer, passphrase?: string | null): Promise<unknown>
  keypairNew(
    ss58Address: string | null | undefined,
    publicKey: Buffer | null | undefined,
    cryptoType: number,
    ss58Format: number,
  ): NativeKeypairHandle
  keypairFromMnemonic(
    mnemonic: string,
    cryptoType: number,
    password?: string | null,
  ): NativeKeypairHandle
  keypairFromSeed(seed: Buffer, cryptoType: number): NativeKeypairHandle
  keypairFromUri(uri: string, cryptoType: number): NativeKeypairHandle
  keypairFromPrivateKey(privateKey: string, cryptoType: number): NativeKeypairHandle
  keypairFromEncryptedJson(jsonData: string, passphrase: string): Promise<NativeKeypairHandle>
  generateMnemonic(nWords: number): string
  encryptFor(ss58Address: string, message: Buffer, cryptoType: number): Buffer
  verifySignature(
    message: Buffer,
    signature: Buffer,
    ss58Address: string,
    cryptoType: number,
  ): boolean
  publicKeyFromSs58(ss58Address: string): Buffer
  verifyStrict(message: Buffer, signature: Buffer, ss58Address: string, cryptoType: number): boolean
  encodePasswordForEnvironment(name: string, password: string): string
  decodePasswordFromEnvironment(name: string, value: string): string
  ss58FromPublic(publicKey: Buffer, ss58Format: number): string
  accountIdFromEcdsaPublic(publicKey: Buffer): Buffer
  ss58FromEcdsaPublic(publicKey: Buffer, ss58Format: number): string
  serializeKeypair(keypair: NativeKeypairHandle): Buffer
  dangerouslySerializeKeypair(keypair: NativeKeypairHandle): Buffer
  keypairToKeyfileData(
    keypair: NativeKeypairHandle,
    password?: string | null,
  ): Promise<Buffer>
  deserializeKeypair(keyfileData: Buffer): NativeKeypairHandle
  deserializeKeypairFromKeyfile(
    keyfileData: Buffer,
    password?: string | null,
  ): Promise<NativeKeypairHandle>
  readKeypairKeyfile(path: string, password?: string | null): Promise<NativeKeypairHandle>
  writeKeypairKeyfile(
    keypair: NativeKeypairHandle,
    path: string,
    password: string | null | undefined,
    overwrite: boolean,
    allowPlaintext: boolean,
  ): Promise<void>
  writeKeypairPairKeyfile(
    privateKeypair: NativeKeypairHandle,
    privatePath: string,
    privatePassword: string | null | undefined,
    publicKeypair: NativeKeypairHandle,
    publicPath: string,
    overwrite: boolean,
    allowPlaintext: boolean,
  ): Promise<void>
  encryptKeyfileData(keyfileData: Buffer, password: string): Promise<Buffer>
  writeWalletKeyfiles(coldkey: NativeKeypairHandle, coldkeyPublic: NativeKeypairHandle, hotkey: NativeKeypairHandle, hotkeyPublic: NativeKeypairHandle, paths: string[], coldkeyPassword: string | null | undefined, hotkeyPassword: string | null | undefined, overwrite: boolean, coldkeyAllowPlaintext: boolean, hotkeyAllowPlaintext: boolean): Promise<void>
  decryptKeyfileData(keyfileData: Buffer, password?: string | null): Promise<Buffer>
  keyfileDataIsEncrypted(keyfileData: Buffer): boolean
  keyfileDataIsEncryptedNacl(keyfileData: Buffer): boolean
  keyfileDataIsEncryptedAnsible(keyfileData: Buffer): boolean
  keyfileDataIsEncryptedLegacy(keyfileData: Buffer): boolean
  keyfileDataEncryptionMethod(keyfileData: Buffer): string
  getPasswordFromEnvironment(name: string): string | null | undefined
  cryptoEd25519(): number
  cryptoSr25519(): number
  defaultSs58Format(): number

  convertTypeString(name: string): string
  primitiveFromName(name: string): string | null | undefined
  normalizeTypeSpec(spec: unknown): unknown
  eraBirth(period: bigint, current: bigint): bigint
  multisigAccountId(
    signatories: Buffer[],
    threshold: number,
    safe?: boolean,
  ): { accountId: Buffer; sortedSignatories: Buffer[] }
  multisigSs58(accountId: Buffer, ss58Format: number): string
  encodeCompact(value: bigint): Buffer
  decodeCompactU128(
    data: Buffer,
    strict: boolean,
  ): { value: bigint; offset: number; remaining: number }
  decodeCompactLength(
    data: Buffer,
    strict: boolean,
  ): { value: bigint; offset: number; remaining: number }
  decodeOptionalOpaqueMetadata(data: Buffer): Buffer | null | undefined
  hashStorageParam(hasher: string, data: Buffer): Buffer
  storagePrefixFor(prefix: string, name: string): Buffer
  concatHashLength(hasher: string): number
  parallelDecodeThreshold(): number

  metadataDigest(metadataBytes: Buffer, info: Record<string, unknown>): Buffer
  generateExtrinsicProof(
    callData: Buffer,
    includedInExtrinsic: Buffer,
    includedInSignedData: Buffer,
    metadataBytes: Buffer,
    info: Record<string, unknown>,
  ): Buffer

  mlkemSeal(publicKey: Buffer, plaintext: Buffer, includeKeyHash: boolean): Buffer
  mlkemTwox128(data: Buffer): Buffer
  mlkemNonceLength(): number
  mlkemKdfId(): Buffer

  timelockEncryptAndCompress(data: Buffer, revealRound: bigint): Promise<Buffer>
  timelockDecryptAndDecompress(
    encryptedData: Buffer,
    signatureBytes: Buffer,
  ): Promise<Buffer>
  timelockGenerateCommitV2(
    uids: number[],
    values: number[],
    versionKey: bigint,
    state: NativeEpochScheduleState,
    subnetRevealPeriodEpochs: bigint,
    blockTime: number,
    hotkey: Buffer,
  ): Promise<{ ciphertext: Buffer; revealRound: bigint }>
  timelockEncryptCommitment(
    data: string,
    blocksUntilReveal: bigint,
    blockTime: number,
  ): Promise<{ ciphertext: Buffer; revealRound: bigint }>
  timelockEncryptNBlocks(
    data: Buffer,
    nBlocks: bigint,
    blockTime: number,
  ): Promise<{ ciphertext: Buffer; revealRound: bigint }>
  timelockEncryptAtRound(
    data: Buffer,
    revealRound: bigint,
  ): Promise<{ ciphertext: Buffer; revealRound: bigint }>
  timelockGetRoundInfo(round?: bigint | null): Promise<{ round: bigint; signature: string }>
  timelockGetRevealRoundSignature(
    revealRound: bigint | null | undefined,
    noErrors: boolean,
  ): Promise<string | null | undefined>
  timelockDecrypt(
    encryptedData: Buffer,
    noErrors: boolean,
  ): Promise<Buffer | null | undefined>
  timelockDecryptWithSignature(encryptedData: Buffer, signatureHex: string): Promise<Buffer>
  epochShouldRun(state: NativeEpochScheduleState, block: bigint): boolean
  epochCurrentPreRunCoinbase(state: NativeEpochScheduleState, block: bigint): bigint
  epochCurrentWithLookahead(state: NativeEpochScheduleState, block: bigint): bigint
  epochSimulateRunCoinbase(
    state: NativeEpochScheduleState,
    block: bigint,
  ): NativeEpochScheduleState
  epochAdvanceBlocks(
    state: NativeEpochScheduleState,
    start: bigint,
    end: bigint,
  ): NativeEpochScheduleState
  epochPredictFirstRevealBlock(
    state: NativeEpochScheduleState,
    revealPeriodEpochs: bigint,
  ): bigint
  epochPredictFirstRevealBlockResult(
    state: NativeEpochScheduleState,
    revealPeriodEpochs: bigint,
  ): { ok: boolean; block?: bigint | null; error?: string | null }
  encodeWeightsTlockPayload(value: Record<string, unknown>): Buffer
  decodeWeightsTlockPayload(data: Buffer): {
    hotkey: Buffer
    uids: number[]
    values: number[]
    versionKey: bigint
  }
  encodeTimelockUserData(value: Record<string, unknown>): Buffer
  decodeTimelockUserData(data: Buffer): { encryptedData: Buffer; revealRound: bigint }
  timelockMaxTempo(): number
  timelockMaxTempoU64(): bigint
  timelockDrandPublicKey(): string
  timelockGenesisTime(): bigint
  timelockDrandPeriod(): bigint
  timelockQuicknetChainHash(): string
  timelockDrandEndpoints(): string[]
  timelockSecurityBlockOffset(): bigint
  timelockCommitInclusionBlockOffset(): bigint
  timelockMaxSimulationBlocks(revealPeriodEpochs: bigint): bigint
}

// The generated napi-rs loader sits one directory above dist/native.js.
// eslint-disable-next-line @typescript-eslint/no-var-requires
const native = require('../native.cjs') as NativeBinding

export default native
