import { checkMultisigShield, checkSigningSpec, type MultisigPins } from './multisig-pins'
import { transactionAffordability } from './transaction-affordability'
import { evaluatePolicy } from './policy'
import { isDefiniteSubmissionRejection, markSubmissionNotSent, SubmissionUncertainError, SubmissionNotSentError } from './transport'
import { serializeUnsignedTransaction, restoreUnsignedTransaction, type UnsignedTransactionState, type UnsignedRuntime, type SerializedUnsignedTransaction } from './unsigned-transaction'
import { extrinsicSignerAccountId } from './extrinsic-signer'
import { ProtectedWalletClient } from './protected-transactions'
import { createProtectedProxyBackend } from './protected-proxy-adapter'
import { createProtectedAccountSession, type ProtectedAccountClientOptions } from './protected-proxy-session'
import { registerWallet, registrationDepositForTypes, estimateWalletRegistrationFee, walletPublicKey, requireWalletIdentity, bindWalletRegistrationSigner, type WalletRegistrationOptions, type WalletRegistrationAdapter } from './wallet-registration'
import type { ProtectedKeypair } from './protected-accounts'
import { verifyAuthorization, decodeReceivingAddress, Keypair } from './browser'
import { parseRecipient } from './receiving'
import { isProtectedCrypto } from './wallet-types'
import { normalizeSignatureBytes } from './signatures'
import { gammaReceiptData } from './gamma'
import { resolveEvmRecipient } from './evm-alias'
import { authorizeRegistrationSponsorship, type RegistrationSponsorshipOptions } from './registration-sponsorship'
import { chainErrorFromDispatch, type ChainErrorInfo } from './chain-errors'
import { followShieldedResult } from './shielded-receipt'
import { maximumShieldedCiphertextSize, shieldedCiphertextSize, validateShieldedCiphertextSize } from './shield-size'
import { callNeedsDecode, composeShieldCarrierDescriptor, inspectRawCallShielding, resolveCarrierTarget, resolveShieldCarrierFeePayer, validateCarrierOptions } from './shield-carrier'
import { MultisigCallCache, prepareMultisigApproval, type MultisigApprovalRequest } from './multisig-workflow'
import { UpgradeClient, type UpgradeAdapter } from './upgrade'
import { createMessagingClient, type MessagingClient } from './messaging'
import { bindReadNamespace, type AccountsReadNamespace, type SubnetsReadNamespace, type StakingReadNamespace, type NeuronsReadNamespace, type ChainReadNamespace, type EpochsReadNamespace, type HyperparametersReadNamespace, type DelegationReadNamespace, type LeasingReadNamespace, type CollateralReadNamespace, type LocksReadNamespace, type IdentityReadNamespace, type WeightsReadNamespace, type GammaReadNamespace, type LendingReadNamespace, type PricesReadNamespace } from './read-namespaces'
import {
  Runtime, initBrowser, publicKeyFromSs58, accountIdFromEcdsaPublic, ss58FromPublic, verifySignature, verifyStrict,
  blake2_256, storagePrefixFor, decodeOptionalOpaqueMetadata, eraBirth, metadataDigest,
  generateExtrinsicProof, generateCommitV2, encryptAtRound, multisigAccountId, sealMevShieldTransaction,
  type BrowserTransactionParams,
} from './browser'
import { Balance, type BalanceLike } from './balance'
import { JsonRpcTransport, ChainError, EndpointValidationError, withRequestSignal, type JsonRpcTransportOptions, type RpcRequestOptions } from './transport'
import { bytesHex as hex, hexBytes, concatBytes } from './portable'
import { dispatchRead, listReads, type ReadName, type ReadArgs, type ReadParams, type ReadResult, type ReadView } from './reads'
import { fetchMetagraph, type CommitmentReadOptions } from './metagraph'
import { Intent, wrapPreparedMultisig, intentFromJSON, intentSignerRole, listIntentTools, checkIntentPolicy, copyIntentDescriptor, encodeIntentCall, PROXY_TYPES, type IntentContext, type IntentDescriptor, type IntentPolicy, type IntentReader, type PreparedIntent } from './intents'
import { resolveTransactionFeePayer } from './fee-payer'
import { createEvmAddressUtilities } from './evm'
import { normalizeHeader, normalizeStatus, nestedDispatchError, eventName, eventExtrinsicIndex, feeFromEvent, dispatchFailureMessage, type BlockHeader } from './receipt'
import type { UnsignedTransaction } from './external-signers'
import type { ScaleValue } from './types'

export const NETWORKS = Object.freeze({ finney: 'wss://entrypoint-finney.opentensor.ai:443', test: 'wss://test.finney.opentensor.ai:443', archive: 'wss://archive.chain.opentensor.ai:443', devnet: 'wss://dev.chain.opentensor.ai:443', local: 'ws://127.0.0.1:9944' })
export const FALLBACK_ENDPOINTS: Readonly<Record<string, readonly string[]>> = Object.freeze({ finney: ['wss://lite.chain.opentensor.ai:443', 'wss://lite.sub.latent.to:443'], archive: ['wss://archive.sub.latent.to:443'] })
export const ARCHIVE_ENDPOINTS: Readonly<Record<string, readonly string[]>> = Object.freeze({ finney: ['wss://archive.chain.opentensor.ai:443', 'wss://archive.sub.latent.to:443'], archive: ['wss://archive.sub.latent.to:443'] })
export const DEFAULT_ERA_PERIOD = 128
export const MEV_SHIELD_ERA_PERIOD = 8
const FINNEY_GENESIS = '0x2f0555cc76fc2840a25a6ea3b9637146806f1f44b090c175ffde2a7e5ab36c03'
export type Descriptor = readonly [string, string]
export type BlockRef = number | string | null | undefined
export interface CachedMetadata {
  genesisHash: string
  specVersion: number
  transactionVersion?: number
  metadata: Uint8Array
  ss58Format?: number
}
export interface ClientOptions extends JsonRpcTransportOptions {
  endpoint?: string; fallbackEndpoints?: string[]; archiveEndpoints?: string[]; expectedGenesisHash?: string; retryForever?: boolean
  headRuntimeTtlMs?: number; historicalRuntimeCacheSize?: number
  cachedMetadata?: CachedMetadata
}
export interface BrowserSigner {
  readonly ss58Address?: string; readonly address?: string; readonly publicKey?: Uint8Array; readonly cryptoType?: number
  readonly genesisHash?: string | null; readonly requiresMetadataHash?: boolean; readonly requiresMetadataProof?: boolean
  sign?(payload: Uint8Array, context?: any): unknown | Promise<unknown>
  signBytes?(payload: Uint8Array, context?: any): unknown | Promise<unknown>
  signPayload?(payload: any, context?: any): unknown | Promise<unknown>
  signRaw?(request: { address: string; data: string; type: 'bytes' }): unknown | Promise<unknown>
  setShieldStage?(stage: 0 | 1 | 2): void
  beginTwoStageSigning?(): void
}
export interface SubmitOptions extends MultisigPins {
  nonce?: number; period?: number | null; tip?: bigint; tipAssetId?: bigint | null; metadataHash?: Uint8Array | null
  allowRawCall?: boolean; policy?: IntentPolicy; waitForInclusion?: boolean; waitForFinalization?: boolean
  timeoutMs?: number; signal?: AbortSignal; mevShield?: boolean; expectedCallHash?: string
  carrierReal?: string; carrierProxyType?: string | null
}
export interface WorkflowOptions extends SubmitOptions, RegistrationSponsorshipOptions {
  proxyFor?: string; proxyType?: string | null; proxiedCarrier?: boolean; context?: IntentContext
}
export interface ExtrinsicResult {
  status: 'submitted' | 'inBlock' | 'finalized' | 'failed' | 'unknown'; success?: boolean; message: string
  extrinsicHash: string; blockHash?: string; blockNumber?: number; extrinsicIndex?: number; finalized?: boolean
  data?: Record<string, unknown>
  events: unknown[]; fee?: Balance; error?: unknown; chainError?: ChainErrorInfo; shielded?: boolean; innerExtrinsicHash?: string; carrierExtrinsicHash?: string; carrierFee?: Balance
}
export interface PreparedTransaction extends UnsignedTransaction {
  runtime: Runtime; txParams: BrowserTransactionParams; nonce: number; blockHash: string; blockNumber: number
}
type RuntimeEntry = { runtime: Runtime; metadata: Uint8Array; version: any; properties: any }
type Call = IntentDescriptor | Uint8Array

/** Browser chain I/O backed by the same Rust SCALE and crypto implementation as Node. */
export class Client {
  async resolveEvmRecipient(address: string) { return resolveEvmRecipient(await this.intentReader(await this.finalizedHead()),address) }
  readonly balances: AccountsReadNamespace = bindReadNamespace({}, 'Accounts & keys', block => this.at(block)) as AccountsReadNamespace
  readonly subnets: SubnetsReadNamespace = bindReadNamespace({}, 'Subnets', block => this.at(block)) as SubnetsReadNamespace
  readonly staking: StakingReadNamespace = bindReadNamespace({}, 'Staking', block => this.at(block)) as StakingReadNamespace
  readonly neurons: NeuronsReadNamespace = bindReadNamespace({}, 'Neurons & registration', block => this.at(block)) as NeuronsReadNamespace
  readonly chain: ChainReadNamespace = bindReadNamespace({}, 'Chain', block => this.at(block)) as ChainReadNamespace
  readonly epochs: EpochsReadNamespace = bindReadNamespace({}, 'Epochs & timing', block => this.at(block)) as EpochsReadNamespace
  readonly hyperparameters: HyperparametersReadNamespace = bindReadNamespace({}, 'Hyperparameters', block => this.at(block)) as HyperparametersReadNamespace
  readonly delegation: DelegationReadNamespace = bindReadNamespace({}, 'Delegation', block => this.at(block)) as DelegationReadNamespace
  readonly leasing: LeasingReadNamespace = bindReadNamespace({}, 'Leases & crowdloans', block => this.at(block)) as LeasingReadNamespace
  readonly collateral: CollateralReadNamespace = bindReadNamespace({}, 'Mining & collateral', block => this.at(block)) as CollateralReadNamespace
  readonly locks: LocksReadNamespace = bindReadNamespace({}, 'Locks & conviction', block => this.at(block)) as LocksReadNamespace
  readonly identity: IdentityReadNamespace = bindReadNamespace({}, 'Identity & commitments', block => this.at(block)) as IdentityReadNamespace
  readonly weights: WeightsReadNamespace = bindReadNamespace({}, 'Weights & bonds', block => this.at(block)) as WeightsReadNamespace
  readonly gamma: GammaReadNamespace = bindReadNamespace({}, 'Gamma', block => this.at(block)) as GammaReadNamespace
  readonly lending: LendingReadNamespace = bindReadNamespace({}, 'Lending', block => this.at(block)) as LendingReadNamespace
  readonly prices: PricesReadNamespace = bindReadNamespace({}, 'Prices & swaps', block => this.at(block)) as PricesReadNamespace
  readonly messaging: MessagingClient = createMessagingClient(this, { publicKeyFromSs58, ss58FromPublic })
  readonly transport: JsonRpcTransport
  readonly network: string
  private genesis?: string
  private archiveTransport?: JsonRpcTransport
  private readonly archiveEndpoints: string[]
  private runtimeCache = new Map<string, RuntimeEntry>()
  private runtimesBySpecVersion = new Map<number, RuntimeEntry>()
  private runtimeInFlight = new Map<number, Promise<RuntimeEntry>>()
  private headRuntimeCache?: { entry: RuntimeEntry; fetchedAt: number }
  private headRuntimeInFlight?: Promise<RuntimeEntry>
  private propertiesPromise?: Promise<any>
  private cacheEpoch = 0
  private transactionQueues = new Map<string, Promise<unknown>>()
  private nonceFloors = new Map<string, number>()
  private nonceTokens = new Map<string, object>()
  private importedTransactions = new WeakMap<PreparedTransaction, SerializedUnsignedTransaction>()
  constructor(network = 'finney', readonly options: ClientOptions = {}) {
    const target = options.endpoint ?? network
    this.network = Object.entries(NETWORKS).find(([, endpoint]) => endpoint === target)?.[0] ?? target
    const label = this.network
    this.archiveEndpoints = options.archiveEndpoints ?? [...ARCHIVE_ENDPOINTS[label ?? ''] ?? []]
    const endpoint = NETWORKS[label as keyof typeof NETWORKS] ?? target
    if (!/^wss?:\/\//.test(endpoint) && !/^https?:\/\//.test(endpoint)) throw new TypeError(`unknown network ${network}`)
    const expected = options.expectedGenesisHash ?? (['finney', 'archive'].includes(label ?? '') ? FINNEY_GENESIS : undefined)
    if (expected != null && !/^0x[0-9a-fA-F]{64}$/.test(expected)) throw new TypeError('expectedGenesisHash must be a 32-byte hex string')
    const fallbacks = options.fallbackEndpoints ?? [...FALLBACK_ENDPOINTS[label] ?? []]
    if (fallbacks.length && expected == null) throw new ChainError('fallbackEndpoints require expectedGenesisHash for custom or untrusted networks')
    this.transport = new JsonRpcTransport(endpoint, fallbacks, options.retryForever, {
      ...options,
      validateEndpoint: async (url, request) => {
        const actual = String(await request('chain_getBlockHash', [0])).toLowerCase()
        if (!/^0x[0-9a-f]{64}$/.test(actual)) throw new EndpointValidationError('invalid genesis hash')
        if ((expected ?? this.genesis)?.toLowerCase() !== actual && (expected ?? this.genesis) != null) throw new EndpointValidationError(`endpoint ${url} belongs to another chain`)
        this.genesis = actual
        await options.validateEndpoint?.(url, request)
      },
    })
  }
  get endpoint(): string { return this.transport.endpoint }
  async connect(): Promise<this> { await initBrowser(); await this.runtimeAt(); return this }
  async close(): Promise<void> { this.transport.close(); this.archiveTransport?.close() }
  async rpc<T = any>(method: string, params: unknown[] = [], options?: RpcRequestOptions): Promise<T> {
    try { return await this.transport.request(method, params, options) as T }
    catch (error) {
      // Only replay historical reads, never a submission, against the archive pool.
      if (!this.archiveEndpoints.length || !/^(?:state_(?:call|getStorage|getStorageHash|queryStorageAt|getKeysPaged|getMetadata|getRuntimeVersion)|chain_get(?:Block|Header))$/.test(method) || !/state.*(?:discarded|pruned)|pruned.*state|unknown block|state unavailable/i.test(String(error))) throw error
      const expected = await this.genesisHash()
      this.archiveTransport ??= new JsonRpcTransport(this.archiveEndpoints[0], this.archiveEndpoints.slice(1), this.options.retryForever, {
        ...this.options, validateEndpoint: async (url, request) => {
          if (String(await request('chain_getBlockHash', [0])).toLowerCase() !== expected.toLowerCase()) throw new EndpointValidationError(`archive endpoint ${url} belongs to another chain`)
          await this.options.validateEndpoint?.(url, request)
        },
      })
      return await this.archiveTransport.request(method, params, options) as T
    }
  }
  async blockHash(block?: number | null): Promise<string> { return this.rpc('chain_getBlockHash', block == null ? [] : [block]) }
  async blockNumber(hash?: string): Promise<number> { return normalizeHeader(await this.rpc('chain_getHeader', hash ? [hash] : [])).number }
  block(): Promise<number> { return this.blockNumber() }
  finalizedHead(): Promise<string> { return this.rpc('chain_getFinalizedHead') }
  async genesisHash(): Promise<string> { return this.genesis ??= await this.blockHash(0) }
  async resolveBlockHash(block?: BlockRef): Promise<string> { return typeof block === 'string' ? block : block == null ? this.finalizedHead() : this.blockHash(block) }
  invalidateRuntimeCache(): void {
    this.cacheEpoch += 1
    this.runtimeCache.clear()
    this.runtimesBySpecVersion.clear()
    this.runtimeInFlight.clear()
    this.headRuntimeCache = undefined
    this.headRuntimeInFlight = undefined
    this.propertiesPromise = undefined
  }
  private cacheRuntimeHash(hash: string, entry: RuntimeEntry): void {
    this.runtimeCache.set(hash, entry)
    const limit = this.options.historicalRuntimeCacheSize ?? 64
    while (this.runtimeCache.size > Math.max(0, limit)) {
      this.runtimeCache.delete(this.runtimeCache.keys().next().value!)
    }
  }
  async exportMetadata(): Promise<CachedMetadata> {
    const [genesisHash, entry] = await Promise.all([this.genesisHash(), this.runtimeEntry()])
    const ss58Format = Number(first(entry.properties?.ss58Format ?? entry.properties?.ss58Prefix) ?? 42)
    return {
      genesisHash,
      specVersion: Number(entry.version.specVersion),
      transactionVersion: Number(entry.version.transactionVersion),
      metadata: entry.metadata.slice(),
      ss58Format,
    }
  }
  private systemProperties(): Promise<any> {
    const epoch = this.cacheEpoch
    const task = this.propertiesPromise ??= this.rpc('system_properties').catch(error => {
      if (this.cacheEpoch === epoch && this.propertiesPromise === task) this.propertiesPromise = undefined
      throw error
    })
    return task
  }
  private async loadSpecEntry(hash: string, version: any): Promise<RuntimeEntry> {
    const spec = Number(version.specVersion)
    const existing = this.runtimesBySpecVersion.get(spec)
    if (existing) return existing
    const inFlight = this.runtimeInFlight.get(spec)
    if (inFlight) return inFlight
    const epoch = this.cacheEpoch
    const task = (async () => {
      const properties = await this.systemProperties()
      let ss58 = Number(first(properties?.ss58Format ?? properties?.ss58Prefix) ?? 42)
      const preloaded = this.options.cachedMetadata
      let metadata: Uint8Array | null = null
      if (preloaded && preloaded.specVersion === spec && preloaded.metadata.length > 0) {
        const genesis = await this.genesisHash()
        if (genesis.toLowerCase() === preloaded.genesisHash.toLowerCase()) {
          metadata = preloaded.metadata.slice()
          if (preloaded.ss58Format != null) ss58 = preloaded.ss58Format
        }
      }
      if (!metadata) {
        try { metadata = decodeOptionalOpaqueMetadata(hexBytes(await this.rpc('state_call', ['Metadata_metadata_at_version', '0x0f000000', hash]))) }
        catch (error) { if (!/Metadata_metadata_at_version.*(?:not found|not available|unknown function)|method not found/i.test(`${error} ${(error as { data?: unknown })?.data ?? ''}`)) throw error }
        metadata ??= hexBytes(await this.rpc('state_getMetadata', [hash]))
      }
      const entry: RuntimeEntry = {
        runtime: new Runtime(metadata, version.specVersion, version.transactionVersion, ss58),
        metadata,
        version,
        properties,
      }
      if (this.cacheEpoch === epoch) {
        this.runtimesBySpecVersion.set(spec, entry)
        const limit = this.options.historicalRuntimeCacheSize ?? 64
        while (this.runtimesBySpecVersion.size > Math.max(1, limit)) {
          this.runtimesBySpecVersion.delete(this.runtimesBySpecVersion.keys().next().value!)
        }
      }
      return entry
    })()
    this.runtimeInFlight.set(spec, task)
    try { return await task }
    finally { if (this.runtimeInFlight.get(spec) === task) this.runtimeInFlight.delete(spec) }
  }
  private async runtimeEntry(block?: BlockRef): Promise<RuntimeEntry> {
    await initBrowser()
    if (block == null) {
      const ttl = this.options.headRuntimeTtlMs ?? 30_000
      if (this.headRuntimeCache && ttl > 0 && Date.now() - this.headRuntimeCache.fetchedAt < ttl) {
        return this.headRuntimeCache.entry
      }
      if (this.headRuntimeInFlight) return this.headRuntimeInFlight
      const epoch = this.cacheEpoch
      const task = (async () => {
        const hash = await this.finalizedHead()
        const version = await this.rpc('state_getRuntimeVersion', [hash])
        const entry = await this.loadSpecEntry(hash, version)
        if (this.cacheEpoch === epoch) {
          this.cacheRuntimeHash(hash, entry)
          this.headRuntimeCache = { entry, fetchedAt: Date.now() }
        }
        return entry
      })()
      this.headRuntimeInFlight = task
      try { return await task }
      finally { if (this.headRuntimeInFlight === task) this.headRuntimeInFlight = undefined }
    }
    const hash = await this.resolveBlockHash(block)
    const cached = this.runtimeCache.get(hash)
    if (cached) return cached
    const epoch = this.cacheEpoch
    const version = await this.rpc('state_getRuntimeVersion', [hash])
    const entry = await this.loadSpecEntry(hash, version)
    if (this.cacheEpoch === epoch) this.cacheRuntimeHash(hash, entry)
    return entry
  }
  async currentRuntime(): Promise<Runtime> { return this.runtimeAt(await this.blockHash()) }
  async runtimeAt(block?: BlockRef): Promise<Runtime> { return (await this.runtimeEntry(block)).runtime }
  async query(item: Descriptor, params?: ScaleValue[], block?: BlockRef): Promise<any>
  async query(pallet: string, item: string, params?: ScaleValue[], block?: BlockRef): Promise<any>
  async query(pallet: string | Descriptor, item: string | ScaleValue[] = [], params?: ScaleValue[] | BlockRef, block?: BlockRef): Promise<any> {
    const [module, name, args, at] = storageArgs(pallet, item, params, block)
    const hash = await this.resolveBlockHash(at), runtime = await this.runtimeAt(hash)
    if (module === 'System' && name === 'Events') return (await this.eventsAt(hash)).events
    return decodeStorage(runtime, module, name, await this.rpc('state_getStorage', [hex(runtime.storageKey(module, name, args)), hash]))
  }
  async queryBatch(item: Descriptor, sets: ScaleValue[][], block?: BlockRef): Promise<any[]>
  async queryBatch(pallet: string, item: string, sets: ScaleValue[][], block?: BlockRef): Promise<any[]>
  async queryBatch(pallet: string | Descriptor, item: string | ScaleValue[][], sets?: ScaleValue[][] | BlockRef, block?: BlockRef): Promise<any[]> {
    const [module, name] = typeof pallet === 'string' ? [pallet, item as string] : pallet
    const params = (typeof pallet === 'string' ? sets : item) as ScaleValue[][]
    if (!params.length) return []
    const hash = await this.resolveBlockHash(typeof pallet === 'string' ? block : sets as BlockRef), runtime = await this.runtimeAt(hash)
    if (module === 'System' && name === 'Events') {
      const { events } = await this.eventsAt(hash)
      return params.map(() => events)
    }
    const keys = runtime.storageKeyBatch(module, name, params).map((key) => hex(key).toLowerCase())
    const uniqueKeys = [...new Set(keys)]
    const rawChanges = (await this.rpc('state_queryStorageAt', [uniqueKeys, hash]))[0]?.changes ?? []
    const changes = new Map<string, string | null>(rawChanges.map(([key, value]: [string, string | null]) => [key.toLowerCase(), value]))
    return keys.map(key => decodeStorage(runtime, module, name, changes.get(key)))
  }
  async queryMap(item: Descriptor, params?: ScaleValue[], block?: BlockRef): Promise<Array<[any, any]>>
  async queryMap(pallet: string, item: string, params?: ScaleValue[], block?: BlockRef, options?: { pageSize?: number; maxPages?: number; maxResults?: number; signal?: AbortSignal }): Promise<Array<[any, any]>>
  async queryMap(pallet: string | Descriptor, item: string | ScaleValue[] = [], params?: ScaleValue[] | BlockRef, block?: BlockRef, options: { pageSize?: number; maxPages?: number; maxResults?: number; signal?: AbortSignal } = {}): Promise<Array<[any, any]>> {
    const [module, name, args, at] = storageArgs(pallet, item, params, block)
    const hash = await this.resolveBlockHash(at), runtime = await this.runtimeAt(hash)
    const prefix = hex(runtime.storageKey(module, name, args)), pageSize = options.pageSize ?? 512
    if (!Number.isSafeInteger(pageSize) || pageSize <= 0) throw new TypeError('pageSize must be positive')
    const output: Array<[any, any]> = []; let start: string | null = null, pages = 0
    for (;;) {
      options.signal?.throwIfAborted()
      if (options.maxPages != null && pages >= options.maxPages) throw new ChainError('queryMap exceeded maxPages')
      const keys: string[] = await this.rpc('state_getKeysPaged', [prefix, pageSize, start, hash], options)
      if (!keys.length) return output
      if (keys.some((key, i) => (i > 0 && key <= keys[i - 1]) || (start != null && key <= start))) throw new ChainError('queryMap pagination did not advance')
      const changes: Array<[string, string | null]> = (await this.rpc('state_queryStorageAt', [keys, hash], options))[0]?.changes ?? []
      for (const pair of runtime.decodeMapChanges(module, name, changes.map(([key, value]) => ({ key, value })), args.length)) {
        output.push([pair.key, pair.value])
        if (options.maxResults != null && output.length >= options.maxResults) return output
      }
      start = keys[keys.length - 1]; pages++
    }
  }
  async constant(item: Descriptor, block?: BlockRef): Promise<any>
  async constant(pallet: string, name: string, block?: BlockRef): Promise<any>
  async constant(pallet: string | Descriptor, name?: string | BlockRef, block?: BlockRef): Promise<any> {
    const [module, item] = typeof pallet === 'string' ? [pallet, name as string] : pallet
    return (await this.runtimeAt(typeof pallet === 'string' ? block : name)).constant(module, item)
  }
  async runtimeCall(api: string, method: string, params: ScaleValue[] = [], block?: BlockRef): Promise<any> {
    const hash = await this.resolveBlockHash(block), runtime = await this.runtimeAt(hash), info = runtime.runtimeApis()[api]?.[method]
    if (!info) throw new ChainError(`runtime API ${api}.${method} not found`)
    if (params.length !== info.inputs.length) throw new TypeError(`${api}.${method} expects ${info.inputs.length} arguments`)
    const input = concatBytes(...info.inputs.map(([, type], index) => runtime.encode(type, params[index])))
    return runtime.decode(info.output, hexBytes(await this.rpc('state_call', [`${api}_${method}`, hex(input), hash])), false)
  }
  runtime(item: Descriptor, params: ScaleValue[] = [], block?: BlockRef): Promise<any> { return this.runtimeCall(item[0], item[1], params, block) }
  async composeCall(pallet: string, call: string, params: ScaleValue = {}, block?: BlockRef): Promise<Uint8Array> { return (await this.runtimeAt(block)).composeCall(pallet, call, params) }
  async compose(call: Call, block?: BlockRef): Promise<Uint8Array> { const runtime = await this.runtimeAt(block); return call instanceof Uint8Array ? call.slice() : encodeIntentCall(call, async (p, f, a) => runtime.composeCall(p, f, a as ScaleValue)) }
  async decodeCall(bytes: Uint8Array, block?: BlockRef): Promise<ScaleValue> { return (await this.runtimeAt(block)).decodeCall(bytes) }
  async at(block?: BlockRef): Promise<Snapshot> { const hash = await this.resolveBlockHash(block); return new Snapshot(this, await this.blockNumber(hash), hash) }
  balance(rao: BalanceLike, netuid = 0, symbol?: string | null): Balance { return Balance.fromRao(rao, netuid, symbol) }
  decodeAddress(address: string): Uint8Array { return publicKeyFromSs58(address) }
  async timestamp(block?: BlockRef): Promise<Date> { return new Date(Number(await this.query(['Timestamp', 'Now'], [], block))) }
  async blockTime(block?: BlockRef): Promise<number> {
    const hash = await this.resolveBlockHash(block), runtime = await this.runtimeAt(hash)
    let value = runtime.constant('Aura', 'SlotDuration')
    if (value == null && runtime.runtimeApis().AuraApi?.slot_duration) value = await this.runtimeCall('AuraApi', 'slot_duration', [], hash)
    if (value == null) value = Number(runtime.constant('Timestamp', 'MinimumPeriod')) * 2
    const seconds = Number(value) / 1000
    if (!(seconds > 0) || !Number.isFinite(seconds)) throw new ChainError('chain block time unavailable')
    return seconds
  }
  async isFastBlocks(): Promise<boolean> { return await this.blockTime() === 0.25 }
  read<N extends ReadName>(name: N, ...args: ReadArgs<N>): Promise<ReadResult<N>> { return dispatchRead(this, name, (args[0] ?? {}) as ReadParams[N]) }
  reads() { return listReads() }
  async metagraph(netuid: number, options: CommitmentReadOptions & { block?: BlockRef; commitments?: boolean } = {}) { return fetchMetagraph(await this.at(options.block), netuid, options) }
  async blockInfo(block?: BlockRef) {
    const hash = await this.resolveBlockHash(block), raw = await this.rpc('chain_getBlock', [hash])
    if (!raw?.block) return null
    const number = normalizeHeader(raw.block.header).number
    const runtime = await this.runtimeAt(number > 0 ? raw.block.header.parentHash : hash)
    return { number, hash, header: raw.block.header, extrinsics: raw.block.extrinsics, decodedExtrinsics: raw.block.extrinsics.map((value: string) => runtime.decodeExtrinsic(hexBytes(value))), timestamp: await this.timestamp(hash) }
  }
  async *blocks(options: { finalized?: boolean; signal?: AbortSignal } = {}): AsyncIterable<BlockHeader> {
    const sub = await this.transport.subscribe(options.finalized ? 'chain_subscribeFinalizedHeads' : 'chain_subscribeNewHeads', [], options.finalized ? 'chain_unsubscribeFinalizedHeads' : 'chain_unsubscribeNewHeads', options)
    const abort = () => { void sub.unsubscribe() }; options.signal?.addEventListener('abort', abort, { once: true })
    try { for await (const header of sub) { options.signal?.throwIfAborted(); yield normalizeHeader(header) } options.signal?.throwIfAborted() }
    finally { options.signal?.removeEventListener('abort', abort); await sub.unsubscribe() }
  }
  async waitForBlock(block?: number, options: { timeoutMs?: number; signal?: AbortSignal } = {}): Promise<BlockHeader> {
    const request = withRequestSignal(options), target = block ?? await this.blockNumber() + 1
    try {
      const current = normalizeHeader(await this.rpc('chain_getHeader', [], { signal: request.signal }))
      if (current.number >= target) return current
      for await (const header of this.blocks({ signal: request.signal })) if (header.number >= target) return header
      throw new ChainError('block subscription ended')
    }
    finally { request.cleanup() }
  }
  async waitTimestamp(target: Date, options: { timeoutMs?: number; signal?: AbortSignal } = {}): Promise<Date> {
    const request = withRequestSignal(options)
    try { for (;;) { request.signal?.throwIfAborted(); const now = await this.timestamp(); if (now >= target) return now; await this.waitForBlock(undefined, { signal: request.signal }) } }
    finally { request.cleanup() }
  }
  waitForTimestamp(target: Date, options: { timeoutMs?: number; signal?: AbortSignal } = {}) { return this.waitTimestamp(target, options) }
  waitForEpoch(netuid: number, options: { timeoutMs?: number; signal?: AbortSignal } = {}) { return this.waitEpoch(netuid, options) }
  async waitEpoch(netuid: number, options: { timeoutMs?: number; signal?: AbortSignal } = {}): Promise<number> {
    const snapshot = await this.at(), tempo = Number(await snapshot.query(['SubtensorModule', 'Tempo'], [netuid]))
    if (!(tempo > 0)) throw new ChainError('subnet has no active epoch schedule')
    const original = Number(await snapshot.query(['SubtensorModule', 'LastEpochBlock'], [netuid])), request = withRequestSignal(options)
    try { for (;;) { await this.waitForBlock(undefined, { signal: request.signal }); const current = Number(await this.query(['SubtensorModule', 'LastEpochBlock'], [netuid])); if (current > original) return current } }
    finally { request.cleanup() }
  }
  async prepareCall(call: Call, signer: BrowserSigner, options: SubmitOptions = {}): Promise<PreparedTransaction> {
    if (!options.allowRawCall) throw new ChainError('prepareCall requires allowRawCall: true; use prepareIntent for semantic policies')
    rejectDetachedPolicy(options)
    if (options.nonce == null) throw new ChainError('detached preparation requires an explicit nonce; reserveNonces can allocate one')
    return this.prepareRaw(call, pinSigner(signer), options)
  }
  private async prepareRaw(call: Call, signer: BrowserSigner, options: SubmitOptions, at?: string): Promise<PreparedTransaction> {
    const hash = at ?? await this.blockHash(), [{ runtime, metadata, version, properties }, number, genesisHash] = await Promise.all([this.runtimeEntry(hash), this.blockNumber(hash), this.genesisHash()])
    checkSigningSpec(options.expectedSpecVersion, runtime.specVersion)
    const address = signer.ss58Address ?? signer.address
    if (!address) throw new TypeError('signer must expose an address')
    if (signer.genesisHash && signer.genesisHash.toLowerCase() !== genesisHash.toLowerCase()) throw new ChainError('signer belongs to another chain')
    const publicKey = publicKeyFromSs58(address), cryptoType = signer.cryptoType ?? 1
    const signerPolicy = evaluatePolicy<{ ordinary: boolean; identity_matches: boolean; metadata_required: boolean; metadata_disabled: boolean }>('transaction.external_signer', { crypto_type: cryptoType, account: publicKey, public_key: signer.publicKey ? signerAccountId(signer.publicKey, cryptoType) : publicKey, requires_metadata_hash: Boolean(signer.requiresMetadataHash), requires_metadata_proof: Boolean(signer.requiresMetadataProof), metadata_disabled: options.metadataHash === null })
    if (!signerPolicy.identity_matches) throw new TypeError('signer public key does not match address')
    if (!signerPolicy.ordinary) throw new TypeError('unsupported signer scheme')
    const nonce = options.nonce ?? await this.peekNonce(address)
    if (!Number.isSafeInteger(nonce) || nonce < 0) throw new TypeError('invalid nonce')
    const period = options.period === undefined ? DEFAULT_ERA_PERIOD : options.period
    if (period != null && (!Number.isSafeInteger(period) || period < 4 || period > 65536)) throw new RangeError('era period must be between 4 and 65536 blocks')
    if (options.tip != null && (typeof options.tip !== 'bigint' || options.tip < 0n)) throw new TypeError('tip must be a nonnegative bigint')
    // Parent-state runtime APIs cannot read System.BlockHash[best] until the next
    // block initializes. Keep fresh metadata while anchoring mortality one block earlier.
    const eraAnchor = Math.max(0, number - 1)
    const era = period == null ? '00' : { period, current: eraAnchor }
    const eraBlockHash = period == null ? genesisHash : await this.blockHash(eraBirth(period, eraAnchor))
    const callData = await this.compose(call, hash)
    const chain = [Number(first(properties.ss58Format ?? properties.ss58Prefix) ?? 42), Number(first(properties.tokenDecimals) ?? 9), String(first(properties.tokenSymbol) ?? 'TAO')] as const
    const required = signerPolicy.metadata_required
    if (signerPolicy.metadata_disabled) throw new ChainError('metadataHash cannot be disabled for a signer that requires metadata proof')
    const metadataHash = options.metadataHash === undefined
      ? (required || runtime.signedExtensionIdentifiers().includes('CheckMetadataHash') ? metadataDigest(metadata, runtime.specVersion, version.specName, ...chain) : undefined)
      : options.metadataHash ?? undefined
    const txParams = { era, nonce, tip: options.tip ?? 0n, tipAssetId: options.tipAssetId, genesisHash: hexBytes(genesisHash), eraBlockHash: hexBytes(eraBlockHash), metadataHash }
    const parts = runtime.signaturePayloadParts(txParams), payload = runtime.signaturePayload(callData, txParams)
    const proof = signer.requiresMetadataProof ? generateExtrinsicProof(callData, parts.includedInExtrinsic, parts.includedInSignedData, metadata, runtime.specVersion, version.specName, ...chain) : undefined
    return { address, publicKey, cryptoType, callData, genesisHash, payload, ...parts, runtime, txParams, nonce, blockHash: hash, blockNumber: number, metadataProof: proof, signerPayload: runtime.signerPayload(address, callData, txParams) }
  }
  private signed(unsigned: PreparedTransaction, response: unknown) {
    const expectedPayload = unsigned.runtime.signaturePayload(unsigned.callData, unsigned.txParams)
    if (hex(expectedPayload) !== hex(unsigned.payload) || hex(publicKeyFromSs58(unsigned.address)) !== hex(unsigned.publicKey)) throw new ChainError('prepared transaction was modified after signing preparation')
    const signature = normalizeSignatureBytes(signatureBytes(response), unsigned.cryptoType)
    if (!verifyStrict(unsigned.payload, signature, unsigned.address, unsigned.cryptoType)) throw new ChainError('invalid transaction signature')
    const signed = unsigned.runtime.encodeSignedExtrinsic(unsigned.callData, unsigned.publicKey, signature, unsigned.cryptoType, { ...unsigned.txParams, metadataHashEnabled: unsigned.txParams.metadataHash != null })
    return { ...signed, hex: hex(signed.bytes), nonce: unsigned.nonce, signerAddress: unsigned.address }
  }
  private async signPrepared(unsigned: PreparedTransaction, signer: BrowserSigner) {
    const address = signer.ss58Address ?? signer.address
    if (!address || evaluatePolicy('transaction.signer_identity', { actual: { account: publicKeyFromSs58(address), crypto_type: signer.cryptoType ?? 1 }, expected: { account: unsigned.publicKey, crypto_type: unsigned.cryptoType } }) != null) throw new ChainError('signer identity changed after preparation')
    const { runtime: _runtime, ...fields } = unsigned
    const context = { ...structuredClone(fields), client: this, metadataHash: structuredClone(unsigned.txParams.metadataHash), proof: unsigned.metadataProof?.slice() }
    const response = signer.signBytes ? await signer.signBytes(unsigned.payload, context) : signer.signPayload ? await signer.signPayload(unsigned.signerPayload, context) : signer.signRaw ? await signer.signRaw({ address: unsigned.address, data: hex(unsigned.payload), type: 'bytes' }) : signer.sign ? await signer.sign(unsigned.payload, context) : undefined
    return this.signed(unsigned, response)
  }
  async signExtrinsic(call: Call, signer: BrowserSigner, options: SubmitOptions = {}) {
    if (options.nonce == null) throw new ChainError('detached signing requires an explicit nonce')
    signer = pinSigner(signer)
    return this.signPrepared(await this.prepareCall(call, signer, options), signer)
  }
  async exportPreparedCall(unsigned: PreparedTransaction): Promise<SerializedUnsignedTransaction> {
    const entry = await this.runtimeEntry(unsigned.blockHash)
    return serializeUnsignedTransaction(unsigned as unknown as UnsignedTransactionState, { blake2_256, publicKeyFromSs58 }, entry.metadata)
  }
  async importPreparedCall(json: unknown, options: SubmitOptions = {}): Promise<PreparedTransaction> {
    if (!options.allowRawCall) throw new ChainError('importPreparedCall requires allowRawCall: true; serialized bytes carry no semantic policy approval')
    if (options.policy && Object.values(options.policy).some(value => value != null)) throw new ChainError('imported calls cannot establish a semantic policy')
    const blockHash = await this.blockHash(), entry = await this.runtimeEntry(blockHash)
    const restored = restoreUnsignedTransaction(json, entry.runtime as unknown as UnsignedRuntime, { blake2_256, publicKeyFromSs58 }, entry.metadata, await this.genesisHash())
    const unsigned = { ...restored, runtime: entry.runtime, txParams: restored.txParams as BrowserTransactionParams, signerPayload: restored.signerPayload as Record<string, unknown>, blockHash, blockNumber: await this.blockNumber(blockHash) }
    this.importedTransactions.set(unsigned, serializeUnsignedTransaction(restored, { blake2_256, publicKeyFromSs58 }, entry.metadata))
    return unsigned
  }
  async submitSignature(unsigned: PreparedTransaction, signature: unknown, options: SubmitOptions = {}): Promise<ExtrinsicResult> {
    rejectDetachedPolicy(options)
    const serialized = this.importedTransactions.get(unsigned)
    const { runtime, ...fields } = unsigned
    unsigned = { ...structuredClone(fields), runtime }
    signature = signatureBytes(signature).slice()
    return this.serial({ address: serialized?.address ?? unsigned.address }, async () => {
      if (serialized) {
        const hash = await this.blockHash(), entry = await this.runtimeEntry(hash)
        const restored = restoreUnsignedTransaction(serialized, entry.runtime as unknown as UnsignedRuntime, { blake2_256, publicKeyFromSs58 }, entry.metadata, await this.genesisHash())
        // Rebuild from the admitted immutable JSON, not caller-mutated fields.
        unsigned = { ...unsigned, ...restored, runtime: entry.runtime, txParams: restored.txParams as BrowserTransactionParams, signerPayload: restored.signerPayload as Record<string, unknown> }
      }
      return this.broadcastExtrinsic(this.signed(unsigned, signature).bytes, options)
    })
  }
  async submit(call: Call, signer: BrowserSigner, options: SubmitOptions = {}): Promise<ExtrinsicResult> {
    if (!options.allowRawCall) throw new ChainError('raw calls require allowRawCall: true; use execute for semantic intents')
    if (options.policy && Object.values(options.policy).some(v => v != null)) throw new ChainError('raw calls cannot establish semantic spending or subnet policy')
    const decodeCall = callNeedsDecode(call)
      ? await this.currentRuntime().then(r => typeof (r as any)?.decodeCall === 'function' ? (data: Uint8Array) => (r as any).decodeCall(data) : undefined)
      : undefined
    const { mevShield } = inspectRawCallShielding(call, options, decodeCall)
    validateCarrierOptions({ ...options, mevShield })
    signer = pinSigner(signer)
    return this.serial(signer, () => this.submitPreparedCall(call, signer, { ...options, mevShield }))
  }
  async submitExtrinsic(bytes: Uint8Array, options: SubmitOptions = {}): Promise<ExtrinsicResult> {
    rejectDetachedPolicy(options)
    const submitted = bytes.slice(), decoded = (await this.currentRuntime()).decodeExtrinsic(submitted) as Record<string, any>
    const account = extrinsicSignerAccountId(decoded.address, publicKeyFromSs58)
    if (account == null) return this.broadcastExtrinsic(submitted, options)
    const signer = { address: ss58FromPublic(account) }
    return this.serial(signer, () => this.broadcastExtrinsic(submitted, options))
  }
  private async broadcastExtrinsic(bytes: Uint8Array, options: SubmitOptions): Promise<ExtrinsicResult> {
    const hash = hex(blake2_256(bytes))
    if (options.waitForInclusion === false && !options.waitForFinalization) { try { const accepted = await this.rpc('author_submitExtrinsic', [hex(bytes)], options); if (String(accepted).toLowerCase() !== hash) throw new ChainError('node returned a different submitted extrinsic hash'); return { status: 'submitted', message: 'Submitted', extrinsicHash: hash, events: [] } } catch (error) { if (isDefiniteSubmissionRejection(error)) throw error; throw new SubmissionUncertainError(hash, error) } }
    let startBlock: number
    try { options.signal?.throwIfAborted(); startBlock = await this.blockNumber() }
    catch (error) { throw new SubmissionNotSentError(error) }
    const request = withRequestSignal({ timeoutMs: options.timeoutMs ?? 120_000, signal: options.signal })
    let sub: Awaited<ReturnType<JsonRpcTransport['subscribe']>> | undefined
    let error: Error | undefined
    try {
      sub = await this.transport.subscribe('author_submitAndWatchExtrinsic', [hex(bytes)], 'author_unwatchExtrinsic', { signal: request.signal, resubscribe: false })
      request.onAbort(e => { error = e; void sub?.unsubscribe() })
      for await (const raw of sub) {
        if (error) throw error
        const status = normalizeStatus(raw), fatal = ['usurped', 'finalitytimeout', 'dropped', 'invalid'].find(key => key in status)
        if (fatal) throw new ChainError(`extrinsic ${fatal}`, raw)
        const included = options.waitForFinalization ? status.finalized : status.inblock ?? status.finalized
        if (included != null) return await this.resolveInclusion(hash, String(included), status.finalized != null)
      }
      throw error ?? new ChainError('extrinsic watch ended before inclusion')
    } catch (error) {
      if (!sub && isDefiniteSubmissionRejection(error)) throw error
      if (!request.signal?.aborted) {
        try {
          const head = options.waitForFinalization ? await this.finalizedHead() : await this.blockHash()
          const end = await this.blockNumber(head)
          for (let height = Math.max(startBlock, end - 64); height <= end; height++) {
            request.signal?.throwIfAborted()
            const receipt = await this.findExtrinsic(hash, height, !!options.waitForFinalization)
            if (receipt) return receipt
          }
        } catch { /* A failed read cannot establish rejection. */ }
      }
      throw new SubmissionUncertainError(hash, error)
    } finally { request.cleanup(); await sub?.unsubscribe().catch(() => {}) }
  }
  private async eventsAt(blockHash: string, header?: any): Promise<{ runtime: Runtime; events: unknown[] }> {
    header ??= await this.rpc('chain_getHeader', [blockHash])
    // Upgrade-block events use the runtime that executed the block, before its post-state metadata.
    const runtime = await this.runtimeAt(normalizeHeader(header).number > 0 ? header.parentHash : blockHash)
    const raw = await this.rpc('state_getStorage', [hex(runtime.storageKey('System', 'Events', [])), blockHash])
    const events = (decodeStorage(runtime, 'System', 'Events', raw) ?? []) as unknown[]
    if (events.some((event: unknown) => eventName(event) === 'System.CodeUpdated')) this.invalidateRuntimeCache()
    return { runtime, events }
  }
  async findExtrinsic(hash: string, block: BlockRef, finalized = false): Promise<ExtrinsicResult | null> {
    const blockHash = await this.resolveBlockHash(block), result = await this.rpc('chain_getBlock', [blockHash])
    if (!result?.block?.extrinsics.some((item: string) => hex(blake2_256(hexBytes(item))) === hash.toLowerCase())) return null
    return this.resolveInclusion(hash.toLowerCase(), blockHash, finalized, result.block)
  }
  private async resolveInclusion(hash: string, blockHash: string, finalized: boolean, foundBlock?: any): Promise<ExtrinsicResult> {
    const block = foundBlock ?? (await this.rpc('chain_getBlock', [blockHash])).block
    const index = block.extrinsics.findIndex((item: string) => hex(blake2_256(hexBytes(item))) === hash)
    if (index < 0) throw new ChainError('included extrinsic was not found in block')
    const decoded = await this.eventsAt(blockHash, block.header)
    const events = decoded.events.filter((event: unknown) => eventExtrinsicIndex(event) === index)
    const outerFailure = events.find(event => eventName(event) === 'System.ExtrinsicFailed')
    const nested = nestedDispatchError(events)
    const failed = outerFailure ?? (nested == null ? undefined : { attributes: { dispatch_error: nested } })
    const success = !failed && events.some(event => eventName(event) === 'System.ExtrinsicSuccess')
    const fee = events.find(event => eventName(event) === 'TransactionPayment.TransactionFeePaid')
    const data = await gammaReceiptData(events, async (pallet, error) => decoded.runtime.moduleError(pallet, error))
    return { status: failed ? 'failed' : success ? finalized ? 'finalized' : 'inBlock' : 'unknown', success: failed ? false : success || undefined, message: failed ? dispatchFailureMessage(decoded.runtime, failed) : success ? 'Success' : 'Included without a dispatch outcome', extrinsicHash: hash, blockHash, blockNumber: normalizeHeader(block.header).number, extrinsicIndex: index, finalized, events, ...(Object.keys(data).length ? { data } : {}), error: failed, chainError: failed ? chainErrorFromDispatch(failed, (pallet, error) => decoded.runtime.moduleError(pallet, error)) : undefined, fee: fee ? feeFromEvent(fee) : undefined }
  }
  private async resolveShieldedInner(outer: ExtrinsicResult, innerHash: string, period: number, options: SubmitOptions): Promise<ExtrinsicResult> {
    return followShieldedResult(outer, innerHash, period, this, options)
  }
  private async serial<T>(signer: BrowserSigner, action: () => Promise<T>): Promise<T> {
    const address = signer.ss58Address ?? signer.address
    if (!address) throw new TypeError('signer must expose an address')
    const key = hex(publicKeyFromSs58(address)), prior = this.transactionQueues.get(key) ?? Promise.resolve(), next = prior.catch(() => {}).then(action)
    this.transactionQueues.set(key, next)
    try { return await next } finally { if (this.transactionQueues.get(key) === next) this.transactionQueues.delete(key) }
  }
  private async peekNonce(address: string): Promise<number> {
    const nonce = Number(await this.rpc('system_accountNextIndex', [address]))
    if (!Number.isSafeInteger(nonce) || nonce < 0) throw new ChainError('invalid account nonce')
    return Math.max(nonce, this.nonceFloors.get(hex(publicKeyFromSs58(address))) ?? 0)
  }
  protectedWallet(keypair: ProtectedKeypair): ProtectedWalletClient {
    return new ProtectedWalletClient({
      decodeAddress: publicKeyFromSs58, hash: blake2_256,
      query: (p, s, args, block) => this.query(p, s, args, block),
      finalizedHead: () => this.finalizedHead(), blockHash: n => this.blockHash(n),
      blockNumber: block => this.blockNumber(block), runtimeAt: block => this.runtimeAt(block),
      accountNextIndex: async address => Number(await this.rpc('system_accountNextIndex', [address])),
      rpc: (method, params) => this.rpc(method, params),
      eraBirth, seal: sealMevShieldTransaction, verify: verifyAuthorization,
      intentReader: block => this.intentReader(block),
      submitBytes: (bytes, _address, options) => this.broadcastExtrinsic(bytes, options),
      followShielded: (carrier, hash, period, options) => this.resolveShieldedInner(carrier, hash, period, options),
      findExtrinsic: (hash, block, finalized) => this.findExtrinsic(hash, block, finalized),
    }, keypair, this)
  }
  protectedAccount(options: ProtectedAccountClientOptions<BrowserSigner, WorkflowOptions>) {
    const backend = createProtectedProxyBackend(this, {
      crypto: { accountId: publicKeyFromSs58, ss58Encode: ss58FromPublic, hash: blake2_256, fromDescriptor: Keypair.fromDescriptor },
      reader: hash => this.intentReader(hash), publicKeyFor: options.publicKeyFor,
      receiptBlockFor: options.receiptBlockFor, receiptSearchBlocks: options.receiptSearchBlocks,
      submit: options.submit ?? (async (intent, request) => {
        let signer: BrowserSigner
        try {
          if (!options.signerFor) throw new Error('protected account submission requires signerFor or a multisig submitter')
          signer = await options.signerFor(request.signerAddress)
          const address = signer.ss58Address ?? signer.address
          if (!address || hex(publicKeyFromSs58(address)) !== hex(publicKeyFromSs58(request.signerAddress))) throw new Error('protected account submitter returned a different signer')
        } catch (error) { throw new SubmissionNotSentError(error) }
        return this.execute(intent, signer, { ...options.transactionOptions, waitForFinalization: true, proxyFor: request.proxyFor, proxyType: request.forceProxyType })
      }),
    })
    return createProtectedAccountSession(backend, options.store, options.controllerWallet)
  }
  private walletRegistrationAdapter(): WalletRegistrationAdapter {
    const publicIdentity = (wallet: any, role: 'coldkey' | 'hotkey') => walletPublicKey(wallet, role, {
      decodeAddress: publicKeyFromSs58, ecdsaAccount: accountIdFromEcdsaPublic,
      accountContext: async () => { const runtime = await this.runtimeAt(); return { client: this, runtime, ss58Format: runtime.ss58Format } },
    })
    return {
      publicKey: publicIdentity, descriptorAccount: descriptor => Keypair.fromDescriptor(descriptor).ss58Address,
      decodeAddress: publicKeyFromSs58, finalizedHead: () => this.finalizedHead(), blockHash: () => this.blockHash(),
      reader: block => this.intentReader(block),
      estimateFee: (call, payer, block) => estimateWalletRegistrationFee(this, call, payer, block, publicKeyFromSs58),
      submit: async (call, payer, expected, options) => {
        const signer = await (payer.coldkey ?? payer)
        requireWalletIdentity(await publicIdentity(signer, 'coldkey'), expected, publicKeyFromSs58)
        const submitOptions = { allowRawCall: true, mevShield: true, waitForFinalization: true, signal: options.signal, timeoutMs: options.timeoutMs }
        return isProtectedCrypto(expected.cryptoType) ? this.protectedWallet(signer).submit(call, submitOptions) : this.submit(call, bindWalletRegistrationSigner(signer, expected, () => publicIdentity(signer, 'coldkey'), publicKeyFromSs58), submitOptions)
      },
    }
  }
  registerWallet(wallet: unknown, options: WalletRegistrationOptions = {}) {
    return registerWallet(this.walletRegistrationAdapter(), wallet, options)
  }
  registrationDepositForTypes(cryptoTypes: readonly number[]) {
    return registrationDepositForTypes(this.walletRegistrationAdapter(), cryptoTypes)
  }
  private reserveNonceRange(address: string, nonce: number, count: number): number {
    if (!Number.isSafeInteger(count) || count < 1 || !Number.isSafeInteger(nonce) || nonce < 0 || !Number.isSafeInteger(nonce + count)) throw new RangeError('invalid nonce reservation')
    const key = hex(publicKeyFromSs58(address)), start = Math.max(nonce, this.nonceFloors.get(key) ?? 0)
    if (!Number.isSafeInteger(start + count)) throw new RangeError('nonce reservation exceeds safe integer range')
    this.nonceFloors.set(key, start + count)
    this.nonceTokens.set(key, {})
    return start
  }
  /** Reserve consecutive nonces for manual signing. Reservations survive uncertain delivery. */
  reserveNonces(address: string, count = 1): Promise<number> {
    return this.serial({ address }, async () => this.reserveNonceRange(address, await this.peekNonce(address), count))
  }
  /** Clear a cached reservation only after reconciling inclusion, expiry, or an abandoned
   * signing request. Clearing while a shielded inner transaction is pending can reuse its nonce. */
  invalidateNonce(address: string): void {
    const key = hex(publicKeyFromSs58(address))
    this.nonceFloors.delete(key); this.nonceTokens.delete(key)
  }
  private retireIncludedNonce(address: string, nonce: number, token: object | undefined, result: ExtrinsicResult): void {
    const key = hex(publicKeyFromSs58(address))
    if (result.blockHash && token && this.nonceTokens.get(key) === token && (this.nonceFloors.get(key) ?? Infinity) <= nonce + 1) {
      this.nonceFloors.delete(key); this.nonceTokens.delete(key)
    }
  }
  async estimateFee(call: Call, account: string | BrowserSigner, options: SubmitOptions = {}, block?: BlockRef): Promise<Balance> {
    const signer = typeof account === 'string' ? { address: account } : account
    const address = signer.ss58Address ?? signer.address!
    const unsigned = await this.prepareRaw(call, signer, options, block == null ? undefined : await this.resolveBlockHash(block))
    const bytes = unsigned.runtime.encodeSignedExtrinsic(unsigned.callData, unsigned.publicKey, new Uint8Array(unsigned.cryptoType === 2 ? 65 : 64), unsigned.cryptoType, { ...unsigned.txParams, metadataHashEnabled: unsigned.txParams.metadataHash != null }).bytes
    const info = await this.rpc('payment_queryInfo', [hex(bytes), unsigned.blockHash])
    const payer = await resolveTransactionFeePayer(await this.intentReader(unsigned.blockHash), unsigned.runtime.decodeCall(unsigned.callData), address)
    // Keep the original tip encoded for length fees; sponsored calls discard its charge.
    return Balance.fromRao(BigInt(info.partialFee) + (payer.dropsTip ? 0n : options.tip ?? 0n))
  }
  /** Quote the actual inner envelope and matching Shield tier without requesting signatures. */
  async estimateShieldedFees(call: Call, account: string | BrowserSigner, options: SubmitOptions = {}, block?: BlockRef): Promise<{ innerFee: Balance; carrierFee: Balance }> {
    validateCarrierOptions({ ...options, mevShield: true })
    const signer = typeof account === 'string' ? { address: account } : account
    const hash = block == null ? await this.blockHash() : await this.resolveBlockHash(block)
    const nonce = options.nonce ?? await this.peekNonce(signer.ss58Address ?? signer.address!)
    const signing = shieldOptions({ ...options, nonce })
    const unsigned = await this.prepareRaw(call, signer, { ...signing, nonce: nonce + 1 }, hash)
    const inner = unsigned.runtime.encodeSignedExtrinsic(unsigned.callData, unsigned.publicKey, new Uint8Array(unsigned.cryptoType === 2 ? 65 : 64), unsigned.cryptoType, { ...unsigned.txParams, metadataHashEnabled: unsigned.txParams.metadataHash != null })
    const size = shieldedCiphertextSize(inner.bytes.length)
    const innerFee = await this.estimateFee(call, signer, { ...signing, nonce: nonce + 1 }, hash)
    const carrierCall = composeShieldCarrierDescriptor(new Uint8Array(size), options.carrierReal, options.carrierProxyType)
    const carrierFee = await this.estimateFee(carrierCall, signer, signing, hash)
    return { innerFee, carrierFee }
  }
  async estimateShieldedCarrierFee(account: string | BrowserSigner, ciphertextSize = maximumShieldedCiphertextSize(), carrierReal?: string, carrierProxyType?: string | null, block?: BlockRef): Promise<Balance> {
    validateCarrierOptions({ carrierReal, carrierProxyType, mevShield: true })
    const carrier = composeShieldCarrierDescriptor(new Uint8Array(validateShieldedCiphertextSize(ciphertextSize)), carrierReal, carrierProxyType)
    const signer = typeof account === 'string' ? { address: account } : account
    return this.estimateFee(carrier, signer, { allowRawCall: true, period: 8 }, block)
  }
  estimate_shielded_carrier_fee(account: string | BrowserSigner, ciphertextSize?: number, carrierReal?: string, carrierProxyType?: string | null, block?: BlockRef): Promise<Balance> {
    return this.estimateShieldedCarrierFee(account, ciphertextSize, carrierReal, carrierProxyType, block)
  }
  async estimateWeight(call: Call, address: string, block?: BlockRef): Promise<{ ref_time: bigint; proof_size: bigint }> {
    const unsigned = await this.prepareRaw(call, { address }, {}, block == null ? undefined : await this.resolveBlockHash(block)), bytes = unsigned.runtime.encodeSignedExtrinsic(unsigned.callData, unsigned.publicKey, new Uint8Array(64), 1, unsigned.txParams).bytes
    const { weight } = await this.rpc('payment_queryInfo', [hex(bytes), unsigned.blockHash])
    return { ref_time: BigInt(weight.refTime ?? weight.ref_time ?? weight), proof_size: BigInt(weight.proofSize ?? weight.proof_size ?? 0) }
  }
  async intentReader(block?: BlockRef): Promise<IntentReader> {
    const snapshot = await this.at(block), crypto = { blake2_256, publicKeyFromSs58, ss58FromPublic, verify: verifySignature }
    const reader: IntentReader = {
      descriptorAddress: descriptor => Keypair.fromDescriptor(descriptor).ss58Address,
      composeCall: call => this.compose(call, snapshot.hash),
      decodeCall: async data => (await this.runtimeAt(snapshot.hash)).decodeCall(data),
      hashCallData: data => blake2_256(data),
      specVersion: async () => (await this.runtimeAt(snapshot.hash)).specVersion,
      parseRecipient: (address, descriptor) => parseRecipient(address, decodeReceivingAddress, Keypair.fromDescriptor, publicKeyFromSs58, descriptor),
      supportsPqProfile: async profile => (await this.runtimeAt(snapshot.hash)).supportsMldsaProfile(profile),
      hasStorage: async (pallet, item, at) => (await this.runtimeAt(at)).metadataIr().pallets.find(entry => entry.name === pallet)?.storage.includes(item) ?? false,
      storageExists: async (pallet, item, params, at) => {
        const runtime = await this.runtimeAt(at)
        return await this.rpc('state_getStorageHash', [hex(runtime.storageKey(pallet, item, params as ScaleValue[])), at]) != null
      },
      moduleError: async (pallet, error, at) => (await this.runtimeAt(at ?? snapshot.hash)).moduleError(pallet, error),
      finalizedHead: () => this.finalizedHead(),
      queryMap: (p, f, a = [], limit) => this.queryMap(p, f, a as ScaleValue[], snapshot.hash, { maxResults: limit }),
      countStorageKeys: async (pallet, item, params, limit) => {
        if (!Number.isSafeInteger(limit) || limit <= 0) throw new RangeError('storage key limit must be positive')
        const runtime = await this.runtimeAt(snapshot.hash)
        let prefix = runtime.storageKey(pallet, pallet === 'SubtensorModule' && item === 'Alpha' ? 'AlphaV2' : item, params as ScaleValue[])
        if (pallet === 'SubtensorModule' && item === 'Alpha') prefix = concatBytes(storagePrefixFor(pallet, item), prefix.subarray(32))
        const keys = await this.rpc('state_getKeysPaged', [hex(prefix), limit, null, snapshot.hash])
        if (!Array.isArray(keys)) throw new ChainError('storage key admission count unavailable')
        return keys.length
      },
      query: (p, f, a = [], at) => this.query(p, f, a as ScaleValue[], at ?? snapshot.hash), runtimeCall: (p, f, a = [], at) => this.runtimeCall(p, f, a as ScaleValue[], at ?? snapshot.hash), constant: (p, f, at) => this.constant(p, f, at ?? snapshot.hash),
      blockNumber: async () => snapshot.block, blockHash: n => n == null ? Promise.resolve(snapshot.hash) : this.blockHash(n), blockTime: () => snapshot.blockTime(),
      decodeAddress: publicKeyFromSs58, encodeAddress: ss58FromPublic,
      multisigAccount: (signers, threshold, safe) => { const { accountId } = multisigAccountId(signers.map(publicKeyFromSs58), threshold, safe); return { address: ss58FromPublic(accountId), publicKey: accountId } },
      hashCall: async call => blake2_256(await this.compose(call, snapshot.hash)), estimateFee: async (call, signer) => (await this.estimateFee(call, signer, {}, snapshot.hash)).rao, estimateWeight: (call, signer) => this.estimateWeight(call, signer, snapshot.hash),
      evmMirror: createEvmAddressUtilities(crypto).h160ToSs58,
      encryptAtRound: async (data, round) => {
        const [ciphertext, actual] = encryptAtRound(data, round)
        return { ciphertext, revealRound: BigInt(actual) }
      },
      encryptWeightsV2: async o => { const [commit, revealRound] = generateCommitV2(o.uids, o.values, BigInt(o.versionKey), { ...o.state, lastEpochBlock: BigInt(o.state.lastEpochBlock), pendingEpochAt: BigInt(o.state.pendingEpochAt), subnetEpochIndex: BigInt(o.state.subnetEpochIndex), blocksSinceLastStep: BigInt(o.state.blocksSinceLastStep), currentBlock: BigInt(o.state.currentBlock) }, BigInt(o.subnetRevealPeriodEpochs), o.blockTime, o.hotkey); return { commit, revealRound: BigInt(revealRound) } },
    }
    reader.resolveFeePayer = async (call, address) => (await resolveTransactionFeePayer(reader, call, address)).address
    return reader
  }
  multisig(signatories: readonly string[], threshold: number, accountMode: 'legacy' | 'safe' = 'legacy'): BrowserMultisig { return new BrowserMultisig(this, signatories, threshold, accountMode) }
  private async submitPreparedCall(call: Call, signer: BrowserSigner, options: SubmitOptions, at?: string, ownsReservation = false): Promise<ExtrinsicResult> {
    let broadcastStarted = false
    try {
    validateCarrierOptions({ ...options, mevShield: Boolean(options.mevShield) })
    const blockHash = at ?? await this.blockHash()
    const address = signer.ss58Address ?? signer.address!
    const reserved = ownsReservation || options.nonce == null, count = options.mevShield ? 2 : 1
    const nonce = options.nonce ?? this.reserveNonceRange(address, await this.peekNonce(address), count)
    const token = this.nonceTokens.get(hex(publicKeyFromSs58(address)))
    let carrierReturned = false
    try {
    options = { ...options, nonce }
    const { policy: _policy, ...submissionOptions } = options
    if (!options.mevShield) {
      const signed = await this.signPrepared(await this.prepareRaw(call, signer, options, blockHash), signer)
      options.signal?.throwIfAborted()
      broadcastStarted = true
      const result = await this.broadcastExtrinsic(signed.bytes, submissionOptions)
      this.retireIncludedNonce(address, nonce, token, result)
      return result
    }
    const signingOptions = shieldOptions(options)
    if (!Number.isSafeInteger(nonce) || nonce < 0 || nonce >= Number.MAX_SAFE_INTEGER) throw new TypeError('invalid shielded nonce')
    // The planning/signing snapshot may be finalized or historical. Encryption
    // must use the best head's short-lived key, independently of that snapshot.
    const rawKey = await this.query(['MevShield', 'NextKey'], [], await this.blockHash())
    const key = typeof rawKey === 'string' ? hexBytes(rawKey) : rawKey instanceof Uint8Array ? rawKey : Array.isArray(rawKey) ? Uint8Array.from(rawKey) : new Uint8Array()
    if (key.length !== 1184) throw new ChainError('MevShield.NextKey is not an ML-KEM-768 key')
    if (typeof signer.setShieldStage === 'function') signer.setShieldStage(1)
    else signer.beginTwoStageSigning?.()
    const inner = await this.signPrepared(await this.prepareRaw(call, signer, { ...signingOptions, nonce: nonce + 1 }, blockHash), signer)
    const ciphertext = sealMevShieldTransaction(key, inner.bytes)
    validateShieldedCiphertextSize(ciphertext.length)
    const carrier = composeShieldCarrierDescriptor(ciphertext, options.carrierReal, options.carrierProxyType)
    if (typeof signer.setShieldStage === 'function') signer.setShieldStage(2)
    const outer = await this.signPrepared(await this.prepareRaw(carrier, signer, { ...signingOptions, nonce }, blockHash), signer)
    options.signal?.throwIfAborted()
    broadcastStarted = true
    const result = await this.broadcastExtrinsic(outer.bytes, submissionOptions)
    carrierReturned = true
    const followed = await this.resolveShieldedInner(
      options.carrierReal ? { ...result, data: { ...result.data, shield_carrier_real: options.carrierReal } } : result,
      hex(inner.hash),
      Number(signingOptions.period),
      options,
    )
    if (followed.data?.inner_extrinsic_hash && followed.extrinsicHash === hex(inner.hash)) this.retireIncludedNonce(address, nonce + 1, token, followed)
    const accountKey = hex(publicKeyFromSs58(address))
    if (reserved && followed.data?.inner_expiry_finalized === true && this.nonceFloors.get(accountKey) === nonce + 2) this.nonceFloors.set(accountKey, nonce + 1)
    return followed
    } catch (error) {
      const key = hex(publicKeyFromSs58(address))
      if (reserved && (!broadcastStarted || !carrierReturned && isDefiniteSubmissionRejection(error)) && this.nonceFloors.get(key) === nonce + count) this.nonceFloors.set(key, nonce)
      throw error
    } finally {
      signer.setShieldStage?.(0)
    }
    } catch (error) { throw broadcastStarted ? error : markSubmissionNotSent(error) }
  }
  async prepareMultisig(request: MultisigApprovalRequest, block?: BlockRef) {
    return prepareMultisigApproval(this.intentReader(block), request)
  }
  upgrades(): UpgradeClient {
    const adapter = (hash?: string): UpgradeAdapter => ({
      query: (item, params = []) => this.query(item, params as ScaleValue[], hash),
      queryMap: (item, params = []) => this.queryMap(item, params as ScaleValue[], hash),
      compose: call => this.compose(call, hash),
      crypto: { blake2_256, publicKeyFromSs58, ss58FromPublic },
      multisig: (signatories, threshold) => ({ address: ss58FromPublic(multisigAccountId(signatories.map(publicKeyFromSs58), threshold).accountId) }),
      estimateWeight: (call, address) => this.estimateWeight(call, address, hash),
      at: async () => adapter(hash ?? await this.finalizedHead()),
    })
    return new UpgradeClient(adapter())
  }
  async prepareIntent(intent: Intent, context: IntentContext): Promise<PreparedIntent> { return intent.prepare(await this.intentReader(), context) }
  tools() { return listIntentTools() }
  async preflight(intent: Intent, context: IntentContext, policy: IntentPolicy = {}, options: WorkflowOptions = {}) { return this.plan(intent, context, policy, options) }
  async plan(intent: Intent, context: IntentContext, policy: IntentPolicy = {}, options: WorkflowOptions = {}) {
    return this.planForSigner(intent, context, policy, options)
  }
  private async planForSigner(intent: Intent, context: IntentContext, policy: IntentPolicy = {}, options: WorkflowOptions = {}, signer?: BrowserSigner) {
    validateCarrierOptions({ ...options, op: intent.op })
    if (options.proxyType != null && !PROXY_TYPES.includes(options.proxyType)) throw new TypeError('unknown proxy type')
    const role = intentSignerRole(intent)
    const signerAddress = context.feePayer ?? (role === 'hotkey' ? context.hotkey ?? context.coldkey : context.coldkey)
    if (options.proxyFor) {
      publicKeyFromSs58(options.proxyFor)
      context = { ...context, coldkey: options.proxyFor, feePayer: signerAddress, ...(role === 'hotkey' ? { hotkey: options.proxyFor, hotkeyPublicKey: publicKeyFromSs58(options.proxyFor) } : {}) }
    }
    const snapshot = await this.at(await this.blockHash()), baseReader = await this.intentReader(snapshot.hash)
    const wrap = (call: IntentDescriptor): IntentDescriptor => options.proxyFor ? { pallet: 'Proxy', call: 'proxy', params: { real: options.proxyFor, force_proxy_type: options.proxyType ?? null, call } } : call
    const reader: IntentReader = { ...baseReader, resolveFeePayer: async (call, address) => (await resolveTransactionFeePayer(baseReader, wrap(call), address)).address, estimateFee: (call, address) => baseReader.estimateFee!(wrap(call), address) }
    const prepared = await intent.prepare(reader, context), call = wrap(prepared.call)
    const payer = await resolveTransactionFeePayer(baseReader, call, prepared.feePayer)
    const execution = evaluatePolicy<{ shielded: boolean; violations: string[] }>('transaction.execution', { shielded: options.mevShield, shield_default: prepared.mevShieldDefault, shield_required: prepared.mevShieldRequired, expected_hash: options.expectedCallHash, actual_hash: prepared.extras.multisig_call_hash })
    const shielded = execution.shielded
    checkMultisigShield(options, shielded)
    const carrierTarget = resolveCarrierTarget({ ...options, op: intent.op, mevShield: shielded })
    const signingOptions = shielded ? shieldOptions({ ...options, ...carrierTarget }) : { ...options }
    const nonce = options.nonce ?? await this.peekNonce(prepared.feePayer)
    if (!Number.isSafeInteger(nonce) || nonce < 0 || nonce >= Number.MAX_SAFE_INTEGER) throw new TypeError('invalid nonce')
    if (signingOptions.metadataHash == null && (signer?.requiresMetadataHash || signer?.requiresMetadataProof)) {
      const unsigned = await this.prepareRaw(call, signer, { ...signingOptions, nonce }, snapshot.hash)
      signingOptions.metadataHash = unsigned.txParams.metadataHash as Uint8Array
    }
    const feeSigner = signer ?? prepared.feePayer
    const { innerFee, carrierFee } = shielded
      ? await this.estimateShieldedFees(call, feeSigner, { ...signingOptions, nonce, ...carrierTarget }, snapshot.hash)
      : { innerFee: await this.estimateFee(call, feeSigner, { ...signingOptions, nonce }, snapshot.hash), carrierFee: Balance.fromRao(0) }
    const carrierFeePayer = shielded && carrierTarget.carrierReal
      ? await resolveShieldCarrierFeePayer(baseReader, carrierTarget.carrierReal, prepared.feePayer, snapshot.hash)
      : prepared.feePayer
    const fee = Balance.fromRao(innerFee.rao + carrierFee.rao), violations = checkIntentPolicy(prepared, policy, fee.rao)
    if (execution.violations.includes('shield_required')) violations.push('this intent requires MEV shielding')
    if (execution.violations.includes('call_hash')) violations.push('multisig call changed from expectedCallHash')
    const owner = payer.address
    const affordability = await transactionAffordability({
      spends: prepared.spendByAccount.map(row => ({ address: row.address, amount: row.amountRao })),
      charges: [{ address: owner, amount: innerFee.rao }, { address: carrierFeePayer, amount: carrierFee.rao }, ...((prepared.extras.registrationSponsorships ?? []) as Array<{payer:string;depositRao:bigint}>).map(row => ({ address: row.payer, amount: row.depositRao }))],
      reserves: prepared.requiredFreeByAccount.map(row => ({ address: row.address, required: row.requiredRao, available: row.availableRao })),
      reserveCharges: [{ address: carrierFeePayer, amount: carrierFee.rao }, { address: owner, amount: payer.dropsTip ? 0n : options.tip ?? 0n }],
    }, publicKeyFromSs58, async address => BigInt((await snapshot.query(['System', 'Account'], [address]))?.data?.free ?? 0))
    const ownerKey = hex(publicKeyFromSs58(owner)), carrierKey = hex(publicKeyFromSs58(carrierFeePayer)), signerKey = hex(publicKeyFromSs58(prepared.feePayer))
    for (const row of affordability.required) {
      if (row.affordable) continue
      const key = hex(publicKeyFromSs58(row.address))
      if (key === ownerKey) violations.push(`fee payer needs ${row.amount} rao; available ${row.available}`)
      else if (shielded && key === carrierKey) violations.push(key === signerKey ? 'signing account cannot cover the MEV carrier fee' : `carrier fee payer ${carrierFeePayer} cannot cover the MEV carrier fee`)
      else violations.push(`dispatch account ${row.address} cannot cover outgoing spend`)
    }
    for (const row of affordability.reserves) if (!row.affordable) violations.push(`account ${row.address} cannot cover its reserves, outgoing spend, tip and MEV carrier fee`)
    return { prepared, call, fee, carrierFee, shielded, violations, ok: violations.length === 0, blockHash: snapshot.hash, nonce, signingOptions, carrierTarget }
  }
  submitShielded(intent: Intent, signer: BrowserSigner, options: WorkflowOptions = {}) { return this.execute(intent, signer, { ...options, mevShield: true }) }
  executeTool(spec: Record<string, unknown>, signer: BrowserSigner, options: WorkflowOptions = {}) { return this.execute(intentFromJSON(spec), signer, options) }
  async execute(intent: Intent, signer: BrowserSigner, options: WorkflowOptions = {}): Promise<ExtrinsicResult> {
    if (signer instanceof Keypair && isProtectedCrypto(signer.cryptoType)) return this.protectedWallet(signer).execute(intent, { ...options, tip: BigInt(options.tip ?? 0), tipAssetId: options.tipAssetId == null ? null : BigInt(options.tipAssetId) })
    validateCarrierOptions({ ...options, op: intent.op })
    signer = pinSigner(signer)
    return this.serial(signer, async () => {
      let handedOff = false
      try {
      const address = signer.ss58Address ?? signer.address!, context = options.context ?? { coldkey: address, ...(intentSignerRole(intent) === 'hotkey' ? { hotkey: address, hotkeyPublicKey: publicKeyFromSs58(address) } : {}) }
      let plan = await this.planForSigner(intent, context, options.policy, options, signer)
      if (plan.violations.length) throw new ChainError(`transaction rejected: ${plan.violations.join('; ')}`)
      const shield = options.mevShield ?? plan.prepared.mevShieldDefault
      const reserved = options.nonce == null, count = shield ? 2 : 1
      const submissionNonce = reserved ? this.reserveNonceRange(address, plan.nonce, count) : plan.nonce
      const key = hex(publicKeyFromSs58(address)), token = this.nonceTokens.get(key)
      try {
        // A reservation may have advanced during planning. Price the exact nonce
        // that will be signed, including changes in SCALE compact-encoded length.
        if (submissionNonce !== plan.nonce) plan = await this.planForSigner(intent, context, options.policy, { ...options, nonce: submissionNonce }, signer)
        const { prepared, call, violations, blockHash, signingOptions, carrierTarget } = plan
        if (violations.length) throw new ChainError(`transaction rejected: ${violations.join('; ')}`)
        if (hex(publicKeyFromSs58(prepared.feePayer)) !== key) throw new ChainError('signer differs from intent fee payer')
        if (evaluatePolicy<{ violations: string[] }>('transaction.execution', { shielded: shield, shield_required: prepared.mevShieldRequired }).violations.includes('shield_required')) throw new ChainError('this intent requires MEV shielding')
        await authorizeRegistrationSponsorship(prepared, options)
        handedOff = true
        return await this.submitPreparedCall(call, signer, { ...signingOptions, ...carrierTarget, nonce: submissionNonce, mevShield: shield }, blockHash, reserved)
      } catch (error) {
        if (!handedOff && reserved && this.nonceTokens.get(key) === token && this.nonceFloors.get(key) === submissionNonce + count) this.nonceFloors.set(key, submissionNonce)
        throw error
      }
      } catch (error) { throw handedOff ? error : markSubmissionNotSent(error) }
    })
  }
}

/** Deterministic multisig approvals with live pending-state and deposit checks. */
export class BrowserMultisig {
  private readonly preparedCalls = new MultisigCallCache()
  readonly address: string
  readonly signatories: readonly string[]
  constructor(readonly client: Client, signatories: readonly string[], readonly threshold: number, readonly accountMode: 'legacy' | 'safe' = 'legacy') {
    if (!['legacy','safe'].includes(accountMode)) throw new RangeError('invalid account mode')
    const ids = signatories.map(publicKeyFromSs58), distinct = new Set(ids.map(hex))
    if (distinct.size !== ids.length) throw new RangeError('duplicate multisig signatory')
    if (!Number.isInteger(threshold) || threshold < 1 || threshold > ids.length || threshold > 65535) throw new RangeError('invalid multisig threshold')
    this.signatories = Object.freeze(signatories.slice().sort((a, b) => hex(publicKeyFromSs58(a)).localeCompare(hex(publicKeyFromSs58(b)))))
    this.address = ss58FromPublic(multisigAccountId(ids, threshold, accountMode === 'safe').accountId)
  }
  async prepare(call: IntentDescriptor, signerAddress: string, expectedCallHash?: string, pins: MultisigPins = {}) {
    return this.client.prepareMultisig({ accountMode: this.accountMode, call, signatories: this.signatories, threshold: this.threshold, signerAddress, expectedCallHash, expectedSpecVersion: pins.expectedSpecVersion, expectedTimepoint: pins.expectedTimepoint })
  }
  /** Release saved intent inputs only after its operation has completed or been cancelled. */
  async forgetPreparedCall(call: Intent, expectedCallHash: string): Promise<void> {
    await this.preparedCalls.forget(call, expectedCallHash)
  }
  async approve(call: Intent | IntentDescriptor, signer: BrowserSigner, options: SubmitOptions = {}): Promise<ExtrinsicResult> {
    if (!(call instanceof Intent)) call = copyIntentDescriptor(call)
    options = { ...options, expectedTimepoint: options.expectedTimepoint && { ...options.expectedTimepoint } }
    if (!(signer instanceof Keypair && isProtectedCrypto(signer.cryptoType))) signer = pinSigner(signer)
    const address = signer.ss58Address ?? signer.address
    if (!address) throw new TypeError('signer must expose an address')
    const identity = hex(publicKeyFromSs58(address))
    if (!this.signatories.some(member => hex(publicKeyFromSs58(member)) === identity)) throw new ChainError('signer is not a member of this multisig')
    if (call instanceof Intent) {
      const reader = await this.client.intentReader()
      const hotkey = intentSignerRole(call) === 'hotkey'
      const context = { coldkey: this.address, feePayer: address, accountMode: this.accountMode, ...(hotkey ? { hotkey: this.address, hotkeyPublicKey: publicKeyFromSs58(this.address) } : {}) }
      const inner = this.threshold === 1 ? await call.prepare(reader, context) : await this.preparedCalls.prepare(reader, call, context)
      const approval = await prepareMultisigApproval(reader, { accountMode: this.accountMode, call: inner.call, signatories: this.signatories, threshold: this.threshold, signerAddress: address, expectedCallHash: options.expectedCallHash, expectedSpecVersion: options.expectedSpecVersion, expectedTimepoint: options.expectedTimepoint })
      const wrapped = wrapPreparedMultisig(this.threshold === 1 ? 'multisig_threshold_1' : 'multisig_execute', {
        account_mode: this.accountMode,
        other_signatories: this.signatories.filter(member => hex(publicKeyFromSs58(member)) !== identity), call: call.toJSON(),
        ...(this.threshold === 1 ? {} : { threshold: this.threshold, timepoint: approval.timepoint }),
      }, inner)
      return this.client.execute(wrapped, signer, { ...options, expectedCallHash: approval.callHash })
    }
    if (!options.allowRawCall) throw new ChainError('descriptor multisig approval requires allowRawCall: true; pass an Intent for semantic policies')
    if (options.policy && Object.values(options.policy).some(value => value != null)) throw new ChainError('raw multisig calls cannot establish a semantic policy')
    // Explicit shielding also protects opaque calls that cannot be inspected.
    const shielding = options.mevShield === true ? { required: true, operations: [] } : evaluatePolicy<{ required: boolean; operations: string[] }>('transaction.descriptor_shielding', { call })
    const mevShield = options.mevShield ?? shielding.required
    validateCarrierOptions({ ...options, op: 'multisig_approve', mevShield })
    checkMultisigShield(options, mevShield)
    if (shielding.required && !mevShield) throw new ChainError(`${shielding.operations.join(', ') || 'this operation'} requires MEV shielding`)
    const approval = await this.prepare(call, address, options.expectedCallHash, options)
    const submission = { ...options, expectedSpecVersion: approval.specVersion, mevShield }
    const signing = mevShield ? shieldOptions(submission) : submission
    const { innerFee: fee, carrierFee } = mevShield
      ? await this.client.estimateShieldedFees(approval.call, signer, signing)
      : { innerFee: await this.client.estimateFee(approval.call, signer, signing), carrierFee: Balance.fromRao(0) }
    if (approval.violations.length || approval.availableFreeRao < approval.depositRao + fee.rao + carrierFee.rao) throw new ChainError('multisig signer cannot cover deposit and fees')
    return this.client.submit(approval.call, signer, submission)
  }
}

export class Snapshot implements ReadView {
  async specVersion(): Promise<number> { return (await this.client.runtimeAt(this.hash)).specVersion }
  spec_version(): Promise<number> { return this.specVersion() }
  async moduleError(pallet: number, error: number) { return (await this.client.runtimeAt(this.hash)).moduleError(pallet, error) }
  readonly balances: AccountsReadNamespace = bindReadNamespace({}, 'Accounts & keys', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as AccountsReadNamespace
  readonly subnets: SubnetsReadNamespace = bindReadNamespace({}, 'Subnets', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as SubnetsReadNamespace
  readonly staking: StakingReadNamespace = bindReadNamespace({}, 'Staking', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as StakingReadNamespace
  readonly neurons: NeuronsReadNamespace = bindReadNamespace({}, 'Neurons & registration', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as NeuronsReadNamespace
  readonly chain: ChainReadNamespace = bindReadNamespace({}, 'Chain', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as ChainReadNamespace
  readonly epochs: EpochsReadNamespace = bindReadNamespace({}, 'Epochs & timing', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as EpochsReadNamespace
  readonly hyperparameters: HyperparametersReadNamespace = bindReadNamespace({}, 'Hyperparameters', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as HyperparametersReadNamespace
  readonly delegation: DelegationReadNamespace = bindReadNamespace({}, 'Delegation', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as DelegationReadNamespace
  readonly leasing: LeasingReadNamespace = bindReadNamespace({}, 'Leases & crowdloans', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as LeasingReadNamespace
  readonly collateral: CollateralReadNamespace = bindReadNamespace({}, 'Mining & collateral', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as CollateralReadNamespace
  readonly locks: LocksReadNamespace = bindReadNamespace({}, 'Locks & conviction', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as LocksReadNamespace
  readonly identity: IdentityReadNamespace = bindReadNamespace({}, 'Identity & commitments', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as IdentityReadNamespace
  readonly weights: WeightsReadNamespace = bindReadNamespace({}, 'Weights & bonds', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as WeightsReadNamespace
  readonly gamma: GammaReadNamespace = bindReadNamespace({}, 'Gamma', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as GammaReadNamespace
  readonly lending: LendingReadNamespace = bindReadNamespace({}, 'Lending', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as LendingReadNamespace
  readonly prices: PricesReadNamespace = bindReadNamespace({}, 'Prices & swaps', block => block == null || block === this.block ? Promise.resolve(this) : this.client.at(block)) as PricesReadNamespace
  constructor(readonly client: Client, readonly block: number, readonly hash: string) {}
  async hasStorage(item: Descriptor): Promise<boolean> { return (await this.client.runtimeAt(this.hash)).metadataIr().pallets.find(pallet => pallet.name === item[0])?.storage.includes(item[1]) ?? false }
  query(item: Descriptor, params: ScaleValue[] = []) { return this.client.query(item, params, this.hash) }
  queryBatch(item: Descriptor, sets: ScaleValue[][]) { return this.client.queryBatch(item, sets, this.hash) }
  queryMap(item: Descriptor, params: ScaleValue[] = []) { return this.client.queryMap(item, params, this.hash) }
  runtime(item: Descriptor, params: ScaleValue[] = []) { return this.client.runtime(item, params, this.hash) }
  constant(item: Descriptor) { return this.client.constant(item, this.hash) }
  async at(block?: number | null): Promise<Snapshot> { return block == null || block === this.block ? this : this.client.at(block) }
  decodeAddress(address: string): Uint8Array { return publicKeyFromSs58(address) }
  balance(rao: BalanceLike, netuid = 0, symbol?: string | null) { return this.client.balance(rao, netuid, symbol) }
  timestamp() { return this.client.timestamp(this.hash) }
  blockTime() { return this.client.blockTime(this.hash) }
  async isFastBlocks() { return await this.blockTime() === 0.25 }
  blockInfo(block?: BlockRef) { return this.client.blockInfo(block == null ? this.hash : block) }
  read<N extends ReadName>(name: N, ...args: ReadArgs<N>): Promise<ReadResult<N>> { return dispatchRead(this, name, (args[0] ?? {}) as ReadParams[N]) }
  metagraph(netuid: number, options: CommitmentReadOptions & { commitments?: boolean } = {}) { return fetchMetagraph(this, netuid, options) }
}
export { Client as BrowserChainClient, Client as SubtensorClient }
function first(value: unknown): unknown { return Array.isArray(value) ? value[0] : value }
function storageArgs(pallet: string | Descriptor, item: string | ScaleValue[], params: ScaleValue[] | BlockRef, block: BlockRef): [string, string, ScaleValue[], BlockRef] { return typeof pallet === 'string' ? [pallet, item as string, params as ScaleValue[] ?? [], block] : [pallet[0], pallet[1], item as ScaleValue[], params as BlockRef] }
function decodeStorage(runtime: Runtime, pallet: string, item: string, raw?: string | null) { const entry = runtime.storageEntry(pallet, item); return raw == null ? entry.modifier === 'Optional' ? null : runtime.decode(entry.valueType, entry.defaultBytes, false) : runtime.decode(entry.valueType, hexBytes(raw), false) }
function signatureBytes(response: any): Uint8Array { const raw = response?.signature ?? response; if (typeof raw === 'string') return hexBytes(raw); if (raw instanceof Uint8Array) return raw; throw new ChainError('signer did not return a signature') }

function signerAccountId(publicKey: Uint8Array, cryptoType: number): Uint8Array {
  return cryptoType === 2 && publicKey.length === 33 ? accountIdFromEcdsaPublic(publicKey) : publicKey
}

function pinSigner(signer: BrowserSigner): BrowserSigner {
  const address = signer.ss58Address ?? signer.address
  if (!address) throw new TypeError('signer must expose an address')
  const publicKey = publicKeyFromSs58(address), cryptoType = signer.cryptoType ?? 1
  const genesisHash = signer.genesisHash?.toLowerCase() ?? null
  const requiresMetadataHash = Boolean(signer.requiresMetadataHash), requiresMetadataProof = Boolean(signer.requiresMetadataProof)
  const assertIdentity = () => {
    const current = signer.ss58Address ?? signer.address
    if (evaluatePolicy('transaction.signer_identity', {
      actual: { account: current ? publicKeyFromSs58(current) : null, public_key: signer.publicKey == null ? (current ? publicKeyFromSs58(current) : null) : signerAccountId(signer.publicKey, cryptoType), crypto_type: signer.cryptoType ?? 1, genesis_hash: signer.genesisHash?.toLowerCase() ?? null, requires_metadata_hash: Boolean(signer.requiresMetadataHash), requires_metadata_proof: Boolean(signer.requiresMetadataProof) },
      expected: { account: publicKey, public_key: publicKey, crypto_type: cryptoType, genesis_hash: genesisHash, requires_metadata_hash: requiresMetadataHash, requires_metadata_proof: requiresMetadataProof },
    })) {
      throw new ChainError('signer identity changed while the transaction was pending')
    }
  }
  assertIdentity()
  const pinned: BrowserSigner = { address, ss58Address: address, publicKey, cryptoType, genesisHash, requiresMetadataHash, requiresMetadataProof }
  for (const name of ['sign', 'signBytes', 'signPayload', 'signRaw'] as const) {
    const method = signer[name]
    if (method) pinned[name] = (async (...args: any[]) => {
      assertIdentity()
      const response = await (method as (...args: any[]) => unknown).apply(signer, args)
      assertIdentity()
      return response
    }) as any
  }
  if (typeof signer.setShieldStage === 'function') pinned.setShieldStage = stage => { assertIdentity(); signer.setShieldStage!(stage) }
  if (typeof signer.beginTwoStageSigning === 'function') pinned.beginTwoStageSigning = () => { assertIdentity(); signer.beginTwoStageSigning!() }
  return Object.freeze(pinned)
}

function shieldOptions(options: SubmitOptions): SubmitOptions {
  if (options.period === null || (options.period != null && (!Number.isSafeInteger(options.period) || options.period < 4 || options.period > MEV_SHIELD_ERA_PERIOD))) throw new RangeError('shielded extrinsics require a mortal era of 4 to 8 blocks')
  return { ...options, period: options.period ?? MEV_SHIELD_ERA_PERIOD }
}

function rejectDetachedPolicy(options: SubmitOptions): void {
  if (options.policy && Object.values(options.policy).some(value => value != null)) throw new ChainError('detached bytes cannot establish a semantic policy; use execute with an Intent')
}
