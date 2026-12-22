/**
 * Chain-gated off-chain account messaging client (public spaces, moderation, and zero-setup DMs).
 *
 * Statements are signed directly by the account's Bittensor keypair (`sr25519` or `ed25519`)
 * or by a zero-delay `ProxyType::Messaging` delegate. Direct messages use universal zero-setup
 * Ristretto255/X25519 ECDH + XChaCha20-Poly1305 in Rust `bittensor-core` across Node (N-API)
 * and browser (WASM); private keys never cross the JSON boundary.
 */
import { messagingCall as rawMessagingCall } from '#bittensor-messaging'
import { bytesHex, hexBytes } from './portable'

export type MessagingBytesLike = string | Uint8Array
export type MessagingSpaceRef = MessagingBytesLike | number | null

export interface MessagingKeypairLike {
  readonly ss58Address: string
  nativeHandle?(): unknown
  wasmHandle?(): unknown
}

export type MessagingSigner =
  | MessagingKeypairLike
  | { coldkey?: MessagingKeypairLike; hotkey?: MessagingKeypairLike; keypair?: MessagingKeypairLike }

export type MessagingScope =
  | { kind: 'public'; space: string; channelId: number }
  | { kind: 'moderation'; space: string }
  | { kind: 'private'; topic: string }

export type MessagingFilter =
  | { type: 'ids'; ids: string[] }
  | {
      type: 'scopes'
      scopes: MessagingScope[]
      authors?: string[]
      since?: number
      before?: [number, string]
      limit?: number
    }
  | {
      type: 'authors'
      authors: string[]
      since?: number
      before?: [number, string]
      limit?: number
    }

export type ModAction =
  | { kind: 'remove'; target: string }
  | { kind: 'ban'; account: string; active: boolean }

export interface MessagingChannelInfo {
  id: number
  name: string
  post: unknown
}

export interface MessagingSpaceInfo {
  netuid: number | null
  id: string
  owner: string | null
  channels: MessagingChannelInfo[]
  moderators: string[]
}

export interface StatementSubmitResult {
  status: 'new' | 'known' | 'malformed' | 'refused' | 'internalError' | string
  reason?: string
  ok: boolean
}

export interface StatementPage {
  statements: string[]
  nextCursor: [number, string] | null
  truncated: boolean
}

export type StatementEvent =
  | { kind: 'page'; page: StatementPage }
  | { kind: 'caughtUp'; caughtUp: boolean }
  | { kind: 'statement'; statement: string }

export interface AccountStatus {
  usedBytes: number
  budgetBytes: number
  remainingBytes: number
  tokenBucketBytes: number
}

export interface StatementStatus {
  archive: boolean
  retentionMs: number
  maxStoreBytes: number
  globalBytes: number
  diskHorizonMs: number
  caughtUp: boolean
  account: AccountStatus | null
}

export interface VerifiedMessage {
  id: string
  author: string
  authorHex: string
  signer: string
  timeMs: number
  data: Uint8Array
  text: string | null
  spaceId?: string | null
  channelId?: number | null
}

export interface VerifiedModAction {
  id: string
  author: string
  authorHex: string
  signer: string
  timeMs: number
  action: ModAction
}

export interface MessagePage {
  messages: VerifiedMessage[]
  nextCursor: [number, string] | null
  truncated: boolean
}

export interface SentStatement {
  id: string
  raw: string
  result: StatementSubmitResult
}

export type LiveMessageEvent =
  | { kind: 'page'; page: MessagePage }
  | { kind: 'caughtUp'; caughtUp: boolean }
  | { kind: 'message'; message: VerifiedMessage }

export interface MessagingSubscription<T> extends AsyncIterable<T> {
  unsubscribe(): Promise<void>
}

const REFUSAL_HINTS: Record<string, string> = {
  unauthorized:
    'account lacks authority: verify stake or neuron registration, PostRule (client.messaging.canPost), ProxyType::Messaging delegation when author != signer, ban status, and moderator status for moderation actions',
  rateLimited: 'per-author token bucket or byte quota reached; wait for refill or stake more TAO',
  outOfWindow: 'statement timeMs is outside the node clock window',
  superseded: 'a newer statement with a higher (timeMs, hash) already occupies this slot',
  removed: 'this statement was removed by a moderator',
}

export class MessagingError extends Error {
  readonly kind: string
  readonly status?: string
  readonly reason?: string
  readonly statementId?: string
  constructor(
    message: string,
    kind = 'messaging',
    extra?: { status?: string; reason?: string; statementId?: string },
  ) {
    super(message)
    this.name = 'MessagingError'
    this.kind = kind
    this.status = extra?.status
    this.reason = extra?.reason
    this.statementId = extra?.statementId
  }
}

function checkSubmit(result: StatementSubmitResult, statementId: string, check: boolean): void {
  if (!check || result.ok) return
  const reason = result.reason ?? result.status
  const hint = REFUSAL_HINTS[reason]
  const detail = hint ? ` (${hint})` : ''
  throw new MessagingError(`statement ${result.status}: ${reason}${detail}`, reason, {
    status: result.status,
    reason: result.reason,
    statementId,
  })
}

function resolveKeypair(signer: MessagingSigner, useHotkey = false): MessagingKeypairLike {
  if (signer == null || typeof signer !== 'object') {
    throw new TypeError('signer must be a Keypair or Wallet')
  }
  const direct = signer as MessagingKeypairLike
  if (typeof direct.nativeHandle === 'function' || typeof direct.wasmHandle === 'function') {
    return direct
  }
  const container = signer as {
    coldkey?: MessagingKeypairLike
    hotkey?: MessagingKeypairLike
    keypair?: MessagingKeypairLike
  }
  const chosen = useHotkey
    ? (container.hotkey ?? container.keypair)
    : (container.coldkey ?? container.keypair ?? container.hotkey)
  if (
    chosen != null &&
    (typeof chosen.nativeHandle === 'function' || typeof chosen.wasmHandle === 'function')
  ) {
    return chosen
  }
  throw new TypeError('signer must be a Keypair or Wallet with a Keypair handle')
}

function signerHandle(signer?: MessagingSigner | null, useHotkey = false): unknown {
  if (signer == null) return undefined
  const kp = resolveKeypair(signer, useHotkey)
  return typeof kp.nativeHandle === 'function' ? kp.nativeHandle() : kp.wasmHandle!()
}

export function messagingCall<T = Record<string, unknown>>(
  operation: string,
  payload: Record<string, unknown>,
  signer?: MessagingSigner | null,
): T {
  const handle = signerHandle(signer)
  const parsed = JSON.parse(rawMessagingCall(operation, JSON.stringify(payload), handle)) as {
    value?: T
    error?: { kind?: string; message?: string }
  }
  if (parsed.error) {
    throw new MessagingError(parsed.error.message ?? 'messaging operation failed', parsed.error.kind ?? 'messaging')
  }
  return parsed.value as T
}

const utf8Encoder = new TextEncoder()
const utf8Decoder = new TextDecoder('utf-8', { fatal: true })

function toHex(value: MessagingBytesLike, expectedLen?: number, label = 'bytes'): string {
  if (typeof value !== 'string' && !(value instanceof Uint8Array)) {
    throw new TypeError(`${label} must be a hex string or Uint8Array (got ${value === null ? 'null' : typeof value})`)
  }
  const bytes = typeof value === 'string' ? hexBytes(value) : value
  if (expectedLen != null && bytes.length !== expectedLen) {
    throw new RangeError(`${label} must be ${expectedLen} bytes (got ${bytes.length})`)
  }
  return bytesHex(bytes)
}

function payloadHex(data: string | Uint8Array): string {
  if (typeof data === 'string') return bytesHex(utf8Encoder.encode(data))
  if (data instanceof Uint8Array) return bytesHex(data)
  throw new TypeError(`message data must be string or Uint8Array (got ${typeof data})`)
}

function decodeUtf8(bytes: Uint8Array): string | null {
  try {
    return utf8Decoder.decode(bytes)
  } catch {
    return null
  }
}

function rejectUnknownOptions(options: Record<string, unknown>, allowed: readonly string[], context: string): void {
  for (const key of Object.keys(options)) {
    if (!allowed.includes(key)) {
      throw new MessagingError(`unknown ${context} option '${key}'; allowed: ${allowed.join(', ')}`, 'type')
    }
  }
}

const ZERO_HASH_HEX = '0x' + '00'.repeat(32)

function normalizeAuthorsInput(
  authors: MessagingBytesLike | MessagingBytesLike[],
  codec: MessagingCodecAdapter,
): string[] {
  const list = Array.isArray(authors) ? authors : [authors]
  return list.map(a => accountHex(a, codec))
}

function resolveBefore(
  before?: [number, MessagingBytesLike],
  cursor?: [number, MessagingBytesLike],
  until?: number,
): [number, string] | undefined {
  if (before != null && cursor != null) {
    throw new MessagingError("pass either 'cursor' or 'before', not both", 'type')
  }
  const raw = cursor ?? before
  const explicit: [number, string] | undefined = raw
    ? [Math.trunc(raw[0]), toHex(raw[1], 32, 'cursorId')]
    : undefined
  if (until == null) return explicit
  const untilBound: [number, string] = [Math.trunc(until) + 1, ZERO_HASH_HEX]
  if (!explicit) return untilBound
  if (explicit[0] < untilBound[0]) return explicit
  if (explicit[0] > untilBound[0]) return untilBound
  return explicit[1] <= untilBound[1] ? explicit : untilBound
}

export function foldActiveBans(actions: VerifiedModAction[]): string[] {
  const latest = new Map<string, { timeMs: number; id: string; active: boolean }>()
  for (const item of actions) {
    if (item.action.kind !== 'ban') continue
    const prev = latest.get(item.action.account)
    const newer = !prev || item.timeMs > prev.timeMs || (item.timeMs === prev.timeMs && item.id > prev.id)
    if (newer) {
      latest.set(item.action.account, { timeMs: item.timeMs, id: item.id, active: item.action.active })
    }
  }
  return [...latest.entries()]
    .filter(([, v]) => v.active)
    .sort((a, b) => (b[1].timeMs !== a[1].timeMs ? b[1].timeMs - a[1].timeMs : b[1].id.localeCompare(a[1].id)))
    .map(([k]) => k)
}

export function scopePublic(spaceId: MessagingBytesLike, channelId = 0): MessagingScope {
  return { kind: 'public', space: toHex(spaceId, 32, 'spaceId'), channelId: Math.trunc(channelId) }
}

export function scopeModeration(spaceId: MessagingBytesLike): MessagingScope {
  return { kind: 'moderation', space: toHex(spaceId, 32, 'spaceId') }
}

export function scopePrivate(topic: MessagingBytesLike): MessagingScope {
  return { kind: 'private', topic: toHex(topic, 32, 'topic') }
}

export function filterIds(ids: MessagingBytesLike[]): MessagingFilter {
  return { type: 'ids', ids: ids.map(id => toHex(id, 32, 'id')) }
}

export interface MessagingCodecAdapter {
  publicKeyFromSs58(address: string): Uint8Array
  ss58FromPublic(publicKey: Uint8Array, format?: number): string
}

export interface MessagingHostClient {
  genesisHash(): Promise<string>
  rpc<T = unknown>(method: string, params?: unknown[]): Promise<T>
  query(pallet: string, item: string, params?: unknown[]): Promise<unknown>
  runtime(api: string, method: string, params?: unknown[]): Promise<unknown>
  execute(intent: { op: string; [key: string]: unknown }, wallet: unknown, options?: Record<string, unknown>): Promise<unknown>
  readonly transport: {
    subscribe(
      subscribeMethod: string,
      params: unknown[],
      unsubscribeMethod: string,
      options?: Record<string, unknown>,
    ): Promise<AsyncIterable<unknown> & { unsubscribe(): Promise<void> }>
  }
}

function accountHex(account: MessagingBytesLike, codec: MessagingCodecAdapter): string {
  if (account instanceof Uint8Array) return toHex(account, 32, 'account')
  const trimmed = account.trim()
  if (/^0x[0-9a-fA-F]{64}$/.test(trimmed) || /^[0-9a-fA-F]{64}$/.test(trimmed)) {
    return toHex(trimmed, 32, 'account')
  }
  return bytesHex(codec.publicKeyFromSs58(trimmed))
}

function accountSs58(account: MessagingBytesLike, codec: MessagingCodecAdapter): string {
  if (typeof account === 'string') {
    const trimmed = account.trim()
    if (!/^0x[0-9a-fA-F]{64}$/.test(trimmed) && !/^[0-9a-fA-F]{64}$/.test(trimmed)) {
      codec.publicKeyFromSs58(trimmed)
      return trimmed
    }
  }
  return codec.ss58FromPublic(hexBytes(accountHex(account, codec)))
}

function formatModActionOut(action: ModAction, codec: MessagingCodecAdapter): ModAction {
  if (action.kind === 'ban') {
    return { ...action, account: accountSs58(action.account, codec) }
  }
  return action
}

function parseSubmitResult(raw: unknown): StatementSubmitResult {
  if (typeof raw === 'string') return { status: raw, ok: raw === 'new' || raw === 'known' }
  if (raw != null && typeof raw === 'object') {
    const rec = raw as { status?: string; reason?: string }
    const status = String(rec.status ?? '')
    return { status, reason: rec.reason, ok: status === 'new' || status === 'known' }
  }
  throw new MessagingError(`unexpected statement_submit response: ${String(raw)}`)
}

function parseStatementPage(raw: unknown): StatementPage {
  const rec = (raw ?? {}) as { statements?: string[]; nextCursor?: [number, string]; truncated?: boolean }
  return {
    statements: (rec.statements ?? []).map(String),
    nextCursor: rec.nextCursor ? [Number(rec.nextCursor[0]), String(rec.nextCursor[1])] : null,
    truncated: Boolean(rec.truncated),
  }
}

function parseStatementStatus(raw: unknown): StatementStatus {
  const rec = (raw ?? {}) as {
    archive?: boolean
    retentionMs?: number
    maxStoreBytes?: number
    globalBytes?: number
    diskHorizonMs?: number
    caughtUp?: boolean
    account?: {
      usedBytes?: number
      budgetBytes?: number
      remainingBytes?: number
      tokenBucketBytes?: number
    } | null
  }
  return {
    archive: Boolean(rec.archive),
    retentionMs: Number(rec.retentionMs ?? 0),
    maxStoreBytes: Number(rec.maxStoreBytes ?? 0),
    globalBytes: Number(rec.globalBytes ?? 0),
    diskHorizonMs: Number(rec.diskHorizonMs ?? 0),
    caughtUp: Boolean(rec.caughtUp),
    account: rec.account
      ? {
          usedBytes: Number(rec.account.usedBytes ?? 0),
          budgetBytes: Number(rec.account.budgetBytes ?? 0),
          remainingBytes: Number(rec.account.remainingBytes ?? 0),
          tokenBucketBytes: Number(rec.account.tokenBucketBytes ?? 0),
        }
      : null,
  }
}

function parseStatementEvent(raw: unknown): StatementEvent {
  const rec = (raw ?? {}) as { page?: unknown; caughtUp?: boolean; statement?: string }
  if ('page' in rec) return { kind: 'page', page: parseStatementPage(rec.page) }
  if ('caughtUp' in rec) return { kind: 'caughtUp', caughtUp: Boolean(rec.caughtUp) }
  if ('statement' in rec) return { kind: 'statement', statement: String(rec.statement) }
  throw new MessagingError(`unexpected statement_event payload: ${JSON.stringify(raw)}`)
}

function createSubscription<T>(
  run: (
    emit: (value: T) => void,
    setCleanup: (cleanup: () => Promise<void>) => void,
  ) => Promise<void>,
  signal?: AbortSignal,
): MessagingSubscription<T> {
  const queue: T[] = []
  let waiters: Array<(res: IteratorResult<T>) => void> = []
  let finished = false
  let failure: unknown = null
  let cleanup: (() => Promise<void>) | null = null
  let cleanupPromise: Promise<void> | null = null

  const wakeAllDone = () => {
    const pending = waiters
    waiters = []
    for (const resolve of pending) resolve({ value: undefined as unknown as T, done: true })
  }

  const emit = (value: T) => {
    if (finished) return
    const waiter = waiters.shift()
    if (waiter) waiter({ value, done: false })
    else queue.push(value)
  }

  const unsubscribe = (): Promise<void> => {
    finished = true
    wakeAllDone()
    if (!cleanupPromise) {
      cleanupPromise = cleanup ? cleanup().catch(() => {}) : Promise.resolve()
    }
    return cleanupPromise
  }

  const onAbort = () => { void unsubscribe() }
  if (signal) {
    if (signal.aborted) finished = true
    else signal.addEventListener('abort', onAbort, { once: true })
  }

  if (!finished) {
    void run(emit, fn => {
      cleanup = fn
      if (finished) void unsubscribe()
    })
      .catch(err => {
        if (!finished) failure = err
      })
      .finally(() => {
        if (signal) signal.removeEventListener('abort', onAbort)
        finished = true
        wakeAllDone()
      })
  }

  return {
    unsubscribe,
    [Symbol.asyncIterator](): AsyncIterator<T> {
      return {
        next(): Promise<IteratorResult<T>> {
          if (queue.length > 0) return Promise.resolve({ value: queue.shift()!, done: false })
          if (failure != null) {
            const err = failure
            failure = null
            return Promise.reject(err)
          }
          if (finished) return Promise.resolve({ value: undefined as unknown as T, done: true })
          return new Promise(resolve => { waiters.push(resolve) })
        },
        async return(): Promise<IteratorResult<T>> {
          await unsubscribe()
          return { value: undefined as unknown as T, done: true }
        },
      }
    },
  }
}

export class MessagingClient {
  private readonly slotClock = new Map<string, number>()

  constructor(
    private readonly client: MessagingHostClient,
    private readonly codec: MessagingCodecAdapter,
  ) {}

  private nextTimeMs(slotKey: string | null, timeMs?: number): number {
    if (timeMs != null) return Math.trunc(timeMs)
    const now = Date.now()
    if (slotKey == null) return now
    const prev = this.slotClock.get(slotKey) ?? 0
    const ts = now > prev ? now : prev + 1
    this.slotClock.set(slotKey, ts)
    return ts
  }

  private async resolveSpaceId(space: MessagingSpaceRef): Promise<string> {
    if (space === null || typeof space === 'number') {
      for (const info of await this.spaces()) {
        if (info.netuid === space) return info.id
      }
      throw new MessagingError(`no live messaging space for netuid=${String(space)}`, 'not_found')
    }
    return toHex(space, 32, 'spaceId')
  }

  filterScopes(
    scopes: MessagingScope[],
    options: {
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      until?: number
      before?: [number, MessagingBytesLike]
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): MessagingFilter {
    const before = resolveBefore(options.before, options.cursor, options.until)
    return {
      type: 'scopes',
      scopes,
      ...(options.authors != null ? { authors: normalizeAuthorsInput(options.authors, this.codec) } : {}),
      ...(options.since != null ? { since: Math.trunc(options.since) } : {}),
      ...(before ? { before } : {}),
      ...(options.limit != null ? { limit: Math.trunc(options.limit) } : {}),
    }
  }

  filterAuthors(
    authors: MessagingBytesLike | MessagingBytesLike[],
    options: {
      since?: number
      until?: number
      before?: [number, MessagingBytesLike]
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): MessagingFilter {
    const before = resolveBefore(options.before, options.cursor, options.until)
    return {
      type: 'authors',
      authors: normalizeAuthorsInput(authors, this.codec),
      ...(options.since != null ? { since: Math.trunc(options.since) } : {}),
      ...(before ? { before } : {}),
      ...(options.limit != null ? { limit: Math.trunc(options.limit) } : {}),
    }
  }

  async genesisHash(): Promise<string> {
    return toHex(await this.client.genesisHash(), 32, 'genesisHash')
  }

  // --- On-chain authority ---------------------------------------------------

  async addProxy(
    wallet: unknown,
    delegate: MessagingBytesLike,
    options: { delay?: number; waitForFinalization?: boolean } = {},
  ): Promise<unknown> {
    rejectUnknownOptions(options as Record<string, unknown>, ['delay', 'waitForFinalization'], 'addProxy')
    return this.client.execute(
      {
        op: 'add_proxy',
        delegate_ss58: accountSs58(delegate, this.codec),
        proxy_type: 'Messaging',
        delay: Math.trunc(options.delay ?? 0),
      },
      wallet,
      { waitForFinalization: options.waitForFinalization ?? true },
    )
  }

  async removeProxy(
    wallet: unknown,
    delegate: MessagingBytesLike,
    options: { delay?: number; waitForFinalization?: boolean } = {},
  ): Promise<unknown> {
    rejectUnknownOptions(options as Record<string, unknown>, ['delay', 'waitForFinalization'], 'removeProxy')
    return this.client.execute(
      {
        op: 'remove_proxy',
        delegate_ss58: accountSs58(delegate, this.codec),
        proxy_type: 'Messaging',
        delay: Math.trunc(options.delay ?? 0),
      },
      wallet,
      { waitForFinalization: options.waitForFinalization ?? true },
    )
  }

  async configureSpace(
    wallet: unknown,
    netuid: number | null,
    channels: Array<{ id: number; name: string; post?: unknown }>,
    moderators: string[] = [],
    options: { waitForFinalization?: boolean } = {},
  ): Promise<unknown> {
    return this.client.execute(
      { op: 'set_messaging_space', netuid, channels, moderators },
      wallet,
      { waitForFinalization: options.waitForFinalization ?? true },
    )
  }

  async spaces(): Promise<MessagingSpaceInfo[]> {
    const rows = (await this.client.runtime('MessagingRuntimeApi', 'messaging_spaces', [])) as any[] ?? []
    const toText = (v: unknown) => typeof v === 'string' ? v : new TextDecoder().decode(v instanceof Uint8Array ? v : Uint8Array.from(v as number[]))
    return rows.map((row: any) => ({
      netuid: row.netuid == null ? null : Number(row.netuid),
      id: toHex(row.id instanceof Uint8Array ? row.id : typeof row.id === 'string' ? row.id : Uint8Array.from(row.id), 32),
      owner: row.owner == null ? null : String(row.owner),
      channels: (row.channels ?? []).map((ch: any) => ({ id: Number(ch.id), name: toText(ch.name), post: ch.post })),
      moderators: (row.moderators ?? []).map(String),
    }))
  }

  async canSign(author: MessagingBytesLike, signer: MessagingBytesLike): Promise<boolean> {
    const authorHex = accountHex(author, this.codec)
    const signerHex = accountHex(signer, this.codec)
    if (authorHex === signerHex) return true
    const value = await this.client.runtime('MessagingRuntimeApi', 'messaging_can_sign', [
      accountSs58(authorHex, this.codec),
      accountSs58(signerHex, this.codec),
    ])
    return Boolean(value)
  }

  async budget(account: MessagingBytesLike): Promise<number> {
    const value = await this.client.runtime('MessagingRuntimeApi', 'messaging_budget', [accountSs58(account, this.codec)])
    return Number(value ?? 0)
  }

  async canPost(account: MessagingBytesLike, netuid: number | null = null, channelId = 0): Promise<boolean> {
    const value = await this.client.runtime('MessagingRuntimeApi', 'messaging_can_post', [
      accountSs58(account, this.codec),
      netuid,
      Math.trunc(channelId),
    ])
    return Boolean(value)
  }

  async resolveEncryptionKey(account: MessagingBytesLike): Promise<string> {
    const accHex = accountHex(account, this.codec)
    const accSs58 = accountSs58(accHex, this.codec)
    const raw = (await this.client.query('Proxy', 'Proxies', [accSs58])) as any
    const rows = Array.isArray(raw) ? raw[0] : null
    if (Array.isArray(rows)) {
      for (const entry of rows) {
        if (!entry || typeof entry !== 'object') continue
        const ptype = typeof entry.proxy_type === 'string'
          ? entry.proxy_type
          : (entry.proxy_type && typeof entry.proxy_type === 'object' ? Object.keys(entry.proxy_type)[0] : null)
        if (ptype === 'Messaging' && Number(entry.delay ?? 0) === 0 && entry.delegate != null) {
          return accountHex(String(entry.delegate), this.codec)
        }
      }
    }
    return accHex
  }

  // --- Raw statement store RPC & helpers ------------------------------------

  async submitStatement(raw: MessagingBytesLike): Promise<StatementSubmitResult> {
    return parseSubmitResult(await this.client.rpc('statement_submit', [toHex(raw)]))
  }

  async readStatements(filter: MessagingFilter): Promise<StatementPage> {
    return parseStatementPage(await this.client.rpc('statement_read', [filter]))
  }

  async status(account?: MessagingBytesLike | null): Promise<StatementStatus> {
    const param = account != null ? accountHex(account, this.codec) : null
    return parseStatementStatus(await this.client.rpc('statement_status', [param]))
  }

  subscribeStatements(filter: MessagingFilter, options: { signal?: AbortSignal } = {}): MessagingSubscription<StatementEvent> {
    return createSubscription(async (emit, setCleanup) => {
      const sub = await this.client.transport.subscribe('statement_subscribe', [filter], 'statement_unsubscribe', {
        signal: options.signal,
        resubscribe: false,
      })
      setCleanup(() => sub.unsubscribe())
      for await (const item of sub) {
        if (item != null && typeof item === 'object') emit(parseStatementEvent(item))
      }
    }, options.signal)
  }

  decodeStatementHeader(raw: MessagingBytesLike): Record<string, unknown> {
    return messagingCall('statement.decode_header', { raw: toHex(raw) })
  }

  async verifyStatement(raw: MessagingBytesLike): Promise<Record<string, unknown>> {
    const verified = messagingCall<Record<string, unknown>>('statement.verify', {
      genesis: await this.genesisHash(),
      raw: toHex(raw),
    })
    if (!(await this.canSign(String(verified.author), String(verified.signer)))) {
      throw new MessagingError('signer is not authorized for statement author', 'invalid_signature')
    }
    return verified
  }

  async signRawStatement(
    signer: MessagingSigner,
    scope: MessagingScope,
    data: MessagingBytesLike,
    options: { author?: MessagingBytesLike | null; channel?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean } = {},
  ): Promise<{ hash: string; raw: string }> {
    rejectUnknownOptions(options as Record<string, unknown>, ['author', 'channel', 'timeMs', 'useHotkey'], 'signRawStatement')
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      scope,
      channel: options.channel == null ? null : toHex(options.channel, 32, 'channel'),
      timeMs: options.timeMs ?? Date.now(),
      data: toHex(data),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    return messagingCall('statement.sign_raw', payload, kp)
  }

  // --- Internal helpers -----------------------------------------------------

  private async checkSigner(authorHex: string, signerHex: string, cache: Map<string, boolean>): Promise<boolean> {
    if (authorHex === signerHex) return true
    const key = `${authorHex}:${signerHex}`
    if (cache.has(key)) return cache.get(key)!
    const ok = await this.canSign(authorHex, signerHex)
    cache.set(key, ok)
    return ok
  }

  private toVerifiedMessage(
    opened: any,
    extra: { spaceId?: string | null; channelId?: number | null } = {},
  ): VerifiedMessage {
    const data = hexBytes(String(opened.data))
    return {
      id: String(opened.hash),
      author: accountSs58(opened.author, this.codec),
      authorHex: String(opened.author),
      signer: String(opened.signer),
      timeMs: Number(opened.time),
      data,
      text: decodeUtf8(data),
      ...(extra.spaceId !== undefined ? { spaceId: extra.spaceId } : {}),
      ...(extra.channelId !== undefined ? { channelId: extra.channelId } : {}),
    }
  }

  private async *iterMessages(
    buildFilter: (cursor?: [number, string]) => MessagingFilter,
    decodeBatch: (raws: string[]) => Promise<VerifiedMessage[]>,
    maxItems?: number,
  ): AsyncIterable<VerifiedMessage> {
    let cursor: [number, string] | undefined
    let yielded = 0
    while (true) {
      const page = await this.readStatements(buildFilter(cursor))
      for (const msg of await decodeBatch(page.statements)) {
        yield msg
        yielded += 1
        if (maxItems != null && yielded >= maxItems) return
      }
      if (!page.truncated || !page.nextCursor || (cursor && page.nextCursor[0] === cursor[0] && page.nextCursor[1] === cursor[1])) {
        return
      }
      cursor = page.nextCursor
    }
  }

  private subscribeMessages(
    setup: () => Promise<{ filter: MessagingFilter; decode: (raws: string[]) => Promise<VerifiedMessage[]> } | null>,
    signal?: AbortSignal,
  ): MessagingSubscription<LiveMessageEvent> {
    return createSubscription(async (emit, setCleanup) => {
      const resolved = await setup()
      if (!resolved) return
      const sub = this.subscribeStatements(resolved.filter, { signal })
      setCleanup(() => sub.unsubscribe())
      for await (const evt of sub) {
        if (evt.kind === 'page') {
          const messages = await resolved.decode(evt.page.statements)
          emit({ kind: 'page', page: { messages, nextCursor: evt.page.nextCursor, truncated: evt.page.truncated } })
        } else if (evt.kind === 'caughtUp') {
          emit({ kind: 'caughtUp', caughtUp: evt.caughtUp })
        } else {
          for (const message of await resolved.decode([evt.statement])) emit({ kind: 'message', message })
        }
      }
    }, signal)
  }

  // --- Public channels & moderation -----------------------------------------

  async sendPublic(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    data: string | Uint8Array,
    options: {
      channelId?: number
      author?: MessagingBytesLike | null
      timeMs?: number
      useHotkey?: boolean
      check?: boolean
    } = {},
  ): Promise<SentStatement> {
    rejectUnknownOptions(
      options as Record<string, unknown>,
      ['channelId', 'author', 'timeMs', 'useHotkey', 'check'],
      'sendPublic',
    )
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const spaceHex = await this.resolveSpaceId(space)
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      space: spaceHex,
      channelId: Math.trunc(options.channelId ?? 0),
      timeMs: options.timeMs ?? Date.now(),
      data: payloadHex(data),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>('public.build_message', payload, kp)
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  private async openPublicBatch(
    raws: string[],
    genesis: string,
    signerCache: Map<string, boolean>,
    expected: { space?: string; channels?: Set<number> } = {},
  ): Promise<VerifiedMessage[]> {
    const out: VerifiedMessage[] = []
    for (const raw of raws) {
      try {
        const hdr = this.decodeStatementHeader(raw)
        const scope = hdr.scope as { kind?: string; space?: string; channelId?: number } | undefined
        if (!scope || scope.kind !== 'public' || !scope.space || scope.channelId == null) continue
        const sp = String(scope.space)
        const ch = Math.trunc(Number(scope.channelId))
        if (expected.space != null && sp !== expected.space) continue
        if (expected.channels != null && !expected.channels.has(ch)) continue
        if (!(await this.checkSigner(String(hdr.author), String(hdr.signer), signerCache))) continue
        const opened = messagingCall('public.open_message', { genesis, raw, space: sp, channelId: ch })
        out.push(this.toVerifiedMessage(opened, { spaceId: sp, channelId: ch }))
      } catch (err) {
        if (err instanceof MessagingError) continue
        throw err
      }
    }
    return out
  }

  private async resolvePublicChannels(
    spaceHex: string,
    channelId: number | null | undefined,
    channels?: number[],
  ): Promise<number[]> {
    if (channels != null) return [...new Set(channels.map(c => Math.trunc(c)))]
    if (channelId !== null && channelId !== undefined) return [Math.trunc(channelId)]
    const match = (await this.spaces()).find(s => s.id === spaceHex)
    return match ? match.channels.map(c => c.id) : []
  }

  async getPublicMessages(ids: MessagingBytesLike[]): Promise<VerifiedMessage[]> {
    const unique = [...new Set(ids.map(id => toHex(id, 32, 'id')))]
    if (!unique.length) return []
    const genesis = await this.genesisHash()
    const signerCache = new Map<string, boolean>()
    const out: VerifiedMessage[] = []
    for (let i = 0; i < unique.length; i += 128) {
      const page = await this.readStatements(filterIds(unique.slice(i, i + 128)))
      out.push(...await this.openPublicBatch(page.statements, genesis, signerCache))
    }
    return out
  }

  async readPublic(
    space: MessagingSpaceRef = null,
    options: {
      channelId?: number | null
      channels?: number[]
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      until?: number
      before?: [number, MessagingBytesLike]
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): Promise<MessagePage> {
    rejectUnknownOptions(
      options as Record<string, unknown>,
      ['channelId', 'channels', 'authors', 'since', 'until', 'before', 'cursor', 'limit'],
      'readPublic',
    )
    const spaceHex = await this.resolveSpaceId(space)
    const channelIds = await this.resolvePublicChannels(spaceHex, options.channelId === undefined ? 0 : options.channelId, options.channels)
    if (!channelIds.length) return { messages: [], nextCursor: null, truncated: false }
    const genesis = await this.genesisHash()
    const page = await this.readStatements(this.filterScopes(channelIds.map(ch => scopePublic(spaceHex, ch)), options))
    const messages = await this.openPublicBatch(page.statements, genesis, new Map(), {
      space: spaceHex,
      channels: new Set(channelIds),
    })
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *iterPublic(
    space: MessagingSpaceRef = null,
    options: {
      channelId?: number | null
      channels?: number[]
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      until?: number
      pageSize?: number
      maxItems?: number
    } = {},
  ): AsyncIterable<VerifiedMessage> {
    rejectUnknownOptions(
      options as Record<string, unknown>,
      ['channelId', 'channels', 'authors', 'since', 'until', 'pageSize', 'maxItems'],
      'iterPublic',
    )
    const spaceHex = await this.resolveSpaceId(space)
    const channelIds = await this.resolvePublicChannels(spaceHex, options.channelId === undefined ? 0 : options.channelId, options.channels)
    if (!channelIds.length) return
    const genesis = await this.genesisHash()
    const scopes = channelIds.map(ch => scopePublic(spaceHex, ch))
    const expected = { space: spaceHex, channels: new Set(channelIds) }
    const signerCache = new Map<string, boolean>()
    yield* this.iterMessages(
      cursor => this.filterScopes(scopes, { authors: options.authors, since: options.since, until: options.until, cursor, limit: options.pageSize ?? 100 }),
      raws => this.openPublicBatch(raws, genesis, signerCache, expected),
      options.maxItems,
    )
  }

  subscribePublic(
    space: MessagingSpaceRef = null,
    options: {
      channelId?: number | null
      channels?: number[]
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      limit?: number
      signal?: AbortSignal
    } = {},
  ): MessagingSubscription<LiveMessageEvent> {
    rejectUnknownOptions(
      options as Record<string, unknown>,
      ['channelId', 'channels', 'authors', 'since', 'limit', 'signal'],
      'subscribePublic',
    )
    return this.subscribeMessages(async () => {
      const spaceHex = await this.resolveSpaceId(space)
      const channelIds = await this.resolvePublicChannels(spaceHex, options.channelId === undefined ? 0 : options.channelId, options.channels)
      if (!channelIds.length) return null
      const genesis = await this.genesisHash()
      const expected = { space: spaceHex, channels: new Set(channelIds) }
      const signerCache = new Map<string, boolean>()
      return {
        filter: this.filterScopes(channelIds.map(ch => scopePublic(spaceHex, ch)), options),
        decode: raws => this.openPublicBatch(raws, genesis, signerCache, expected),
      }
    }, options.signal)
  }

  async readByAuthor(
    authors: MessagingBytesLike | MessagingBytesLike[],
    options: {
      since?: number
      until?: number
      before?: [number, MessagingBytesLike]
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): Promise<MessagePage> {
    rejectUnknownOptions(options as Record<string, unknown>, ['since', 'until', 'before', 'cursor', 'limit'], 'readByAuthor')
    const genesis = await this.genesisHash()
    const page = await this.readStatements(this.filterAuthors(authors, options))
    const messages = await this.openPublicBatch(page.statements, genesis, new Map())
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *iterByAuthor(
    authors: MessagingBytesLike | MessagingBytesLike[],
    options: { since?: number; until?: number; pageSize?: number; maxItems?: number } = {},
  ): AsyncIterable<VerifiedMessage> {
    rejectUnknownOptions(options as Record<string, unknown>, ['since', 'until', 'pageSize', 'maxItems'], 'iterByAuthor')
    const genesis = await this.genesisHash()
    const signerCache = new Map<string, boolean>()
    yield* this.iterMessages(
      cursor => this.filterAuthors(authors, { since: options.since, until: options.until, cursor, limit: options.pageSize ?? 100 }),
      raws => this.openPublicBatch(raws, genesis, signerCache),
      options.maxItems,
    )
  }

  subscribeByAuthor(
    authors: MessagingBytesLike | MessagingBytesLike[],
    options: { since?: number; limit?: number; signal?: AbortSignal } = {},
  ): MessagingSubscription<LiveMessageEvent> {
    rejectUnknownOptions(options as Record<string, unknown>, ['since', 'limit', 'signal'], 'subscribeByAuthor')
    return this.subscribeMessages(async () => {
      const genesis = await this.genesisHash()
      const signerCache = new Map<string, boolean>()
      return {
        filter: this.filterAuthors(authors, options),
        decode: raws => this.openPublicBatch(raws, genesis, signerCache),
      }
    }, options.signal)
  }

  private async sendMod(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    action: ModAction,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    rejectUnknownOptions(options as Record<string, unknown>, ['author', 'timeMs', 'useHotkey', 'check'], 'moderation')
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const modHex = options.author != null ? accountHex(options.author, this.codec) : accountHex(kp.ss58Address, this.codec)
    const spaceHex = await this.resolveSpaceId(space)
    const targetKey = action.kind === 'remove' ? action.target : action.account
    const built = messagingCall<{ hash: string; raw: string }>(
      'public.build_mod_action',
      {
        genesis: await this.genesisHash(),
        moderator: modHex,
        space: spaceHex,
        timeMs: this.nextTimeMs(`pubmod:${modHex}:${spaceHex}:${action.kind}:${targetKey}`, options.timeMs),
        action,
      },
      kp,
    )
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  removeMessage(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    targetId: MessagingBytesLike,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ) {
    return this.sendMod(signer, space, { kind: 'remove', target: toHex(targetId, 32, 'targetId') }, options)
  }

  ban(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    account: MessagingBytesLike,
    options: { active?: boolean; author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ) {
    const { active = true, ...rest } = options
    return this.sendMod(signer, space, { kind: 'ban', account: accountHex(account, this.codec), active }, rest)
  }

  async readModeration(
    space: MessagingSpaceRef = null,
    options: { since?: number; until?: number; before?: [number, MessagingBytesLike]; cursor?: [number, MessagingBytesLike]; limit?: number } = {},
  ): Promise<VerifiedModAction[]> {
    rejectUnknownOptions(options as Record<string, unknown>, ['since', 'until', 'before', 'cursor', 'limit'], 'readModeration')
    const spaceHex = await this.resolveSpaceId(space)
    const genesis = await this.genesisHash()
    const page = await this.readStatements(this.filterScopes([scopeModeration(spaceHex)], options))
    const signerCache = new Map<string, boolean>()
    const out: VerifiedModAction[] = []
    for (const raw of page.statements) {
      try {
        const hdr = this.decodeStatementHeader(raw)
        if (!(await this.checkSigner(String(hdr.author), String(hdr.signer), signerCache))) continue
        const opened = messagingCall<any>('public.open_mod_action', { genesis, raw, space: spaceHex })
        out.push({
          id: opened.hash,
          author: accountSs58(opened.author, this.codec),
          authorHex: opened.author,
          signer: opened.signer,
          timeMs: Number(opened.time),
          action: formatModActionOut(opened.action as ModAction, this.codec),
        })
      } catch (err) {
        if (err instanceof MessagingError) continue
        throw err
      }
    }
    return out
  }

  async activeBans(space: MessagingSpaceRef = null, options: { limit?: number } = {}): Promise<string[]> {
    rejectUnknownOptions(options as Record<string, unknown>, ['limit'], 'activeBans')
    const maxActions = options.limit ?? 500
    const spaceHex = await this.resolveSpaceId(space)
    const genesis = await this.genesisHash()
    const signerCache = new Map<string, boolean>()
    const actions: VerifiedModAction[] = []
    let cursor: [number, string] | undefined
    while (actions.length < maxActions) {
      const page = await this.readStatements(
        this.filterScopes([scopeModeration(spaceHex)], { cursor, limit: Math.min(maxActions - actions.length, 500) }),
      )
      for (const raw of page.statements) {
        try {
          const hdr = this.decodeStatementHeader(raw)
          if (!(await this.checkSigner(String(hdr.author), String(hdr.signer), signerCache))) continue
          const opened = messagingCall<any>('public.open_mod_action', { genesis, raw, space: spaceHex })
          actions.push({
            id: opened.hash,
            author: accountSs58(opened.author, this.codec),
            authorHex: opened.author,
            signer: opened.signer,
            timeMs: Number(opened.time),
            action: formatModActionOut(opened.action as ModAction, this.codec),
          })
        } catch (err) {
          if (err instanceof MessagingError) continue
          throw err
        }
      }
      if (!page.truncated || !page.nextCursor || (cursor && page.nextCursor[0] === cursor[0] && page.nextCursor[1] === cursor[1])) {
        break
      }
      cursor = page.nextCursor
    }
    return foldActiveBans(actions)
  }

  // --- Universal zero-setup direct messages ---------------------------------

  async sendDm(
    signer: MessagingSigner,
    recipient: MessagingBytesLike,
    data: string | Uint8Array,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    rejectUnknownOptions(options as Record<string, unknown>, ['author', 'timeMs', 'useHotkey', 'check'], 'sendDm')
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const targetKey = await this.resolveEncryptionKey(recipient)
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      recipient: targetKey,
      timeMs: options.timeMs ?? Date.now(),
      data: payloadHex(data),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>('dm.build_message', payload, kp)
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  private async openDmBatch(
    raws: string[],
    genesis: string,
    kp: MessagingKeypairLike,
    signerCache: Map<string, boolean>,
    outgoingRecipients: string[] = [],
  ): Promise<VerifiedMessage[]> {
    const mePubHex = accountHex(kp.ss58Address, this.codec)
    const out: VerifiedMessage[] = []
    for (const raw of raws) {
      try {
        const hdr = this.decodeStatementHeader(raw)
        if (!(await this.checkSigner(String(hdr.author), String(hdr.signer), signerCache))) continue
        if (String(hdr.signer) === mePubHex && outgoingRecipients.length > 0) {
          let opened: unknown = null
          for (const recip of outgoingRecipients) {
            try {
              opened = messagingCall('dm.open_message', { genesis, raw, recipient: recip }, kp)
              break
            } catch {
              continue
            }
          }
          if (opened != null) out.push(this.toVerifiedMessage(opened))
        } else {
          const opened = messagingCall('dm.open_message', { genesis, raw }, kp)
          out.push(this.toVerifiedMessage(opened))
        }
      } catch (err) {
        if (err instanceof MessagingError) continue
        throw err
      }
    }
    return out
  }

  async readInbox(
    signer: MessagingSigner,
    options: {
      since?: number
      until?: number
      before?: [number, MessagingBytesLike]
      cursor?: [number, MessagingBytesLike]
      limit?: number
      useHotkey?: boolean
    } = {},
  ): Promise<MessagePage> {
    rejectUnknownOptions(options as Record<string, unknown>, ['since', 'until', 'before', 'cursor', 'limit', 'useHotkey'], 'readInbox')
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const genesis = await this.genesisHash()
    const topic = messagingCall<{ topic: string }>('derive.dm_topic', {
      genesis,
      recipient: accountHex(kp.ss58Address, this.codec),
    }).topic
    const page = await this.readStatements(this.filterScopes([scopePrivate(topic)], options))
    const messages = await this.openDmBatch(page.statements, genesis, kp, new Map())
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  subscribeInbox(
    signer: MessagingSigner,
    options: { since?: number; limit?: number; useHotkey?: boolean; signal?: AbortSignal } = {},
  ): MessagingSubscription<LiveMessageEvent> {
    rejectUnknownOptions(options as Record<string, unknown>, ['since', 'limit', 'useHotkey', 'signal'], 'subscribeInbox')
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    return this.subscribeMessages(async () => {
      const genesis = await this.genesisHash()
      const topic = messagingCall<{ topic: string }>('derive.dm_topic', {
        genesis,
        recipient: accountHex(kp.ss58Address, this.codec),
      }).topic
      const signerCache = new Map<string, boolean>()
      return {
        filter: this.filterScopes([scopePrivate(topic)], options),
        decode: raws => this.openDmBatch(raws, genesis, kp, signerCache),
      }
    }, options.signal)
  }

  private async dmConversation(
    genesis: string,
    mePubHex: string,
    peerHex: string,
  ): Promise<{ scopes: MessagingScope[]; outgoingTargets: string[] }> {
    const peerTarget = await this.resolveEncryptionKey(peerHex)
    const outgoingTargets = [...new Set([peerTarget, peerHex])]
    const targets = [...new Set([mePubHex, ...outgoingTargets])]
    const topics = [...new Set(targets.map(t => messagingCall<{ topic: string }>('derive.dm_topic', { genesis, recipient: t }).topic))]
    return { scopes: topics.map(t => scopePrivate(t)), outgoingTargets }
  }

  async readDm(
    signer: MessagingSigner,
    peer: MessagingBytesLike,
    options: {
      author?: MessagingBytesLike | null
      since?: number
      until?: number
      before?: [number, MessagingBytesLike]
      cursor?: [number, MessagingBytesLike]
      limit?: number
      useHotkey?: boolean
    } = {},
  ): Promise<MessagePage> {
    rejectUnknownOptions(options as Record<string, unknown>, ['author', 'since', 'until', 'before', 'cursor', 'limit', 'useHotkey'], 'readDm')
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const genesis = await this.genesisHash()
    const mePubHex = accountHex(kp.ss58Address, this.codec)
    const meAuthorHex = options.author != null ? accountHex(options.author, this.codec) : mePubHex
    const peerHex = accountHex(peer, this.codec)
    const { scopes, outgoingTargets } = await this.dmConversation(genesis, mePubHex, peerHex)
    const authors = [...new Set([meAuthorHex, peerHex])]
    const page = await this.readStatements(this.filterScopes(scopes, { ...options, authors }))
    const messages = await this.openDmBatch(page.statements, genesis, kp, new Map(), outgoingTargets)
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *iterDm(
    signer: MessagingSigner,
    peer: MessagingBytesLike,
    options: {
      author?: MessagingBytesLike | null
      since?: number
      until?: number
      pageSize?: number
      maxItems?: number
      useHotkey?: boolean
    } = {},
  ): AsyncIterable<VerifiedMessage> {
    rejectUnknownOptions(options as Record<string, unknown>, ['author', 'since', 'until', 'pageSize', 'maxItems', 'useHotkey'], 'iterDm')
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const genesis = await this.genesisHash()
    const mePubHex = accountHex(kp.ss58Address, this.codec)
    const meAuthorHex = options.author != null ? accountHex(options.author, this.codec) : mePubHex
    const peerHex = accountHex(peer, this.codec)
    const { scopes, outgoingTargets } = await this.dmConversation(genesis, mePubHex, peerHex)
    const authors = [...new Set([meAuthorHex, peerHex])]
    const signerCache = new Map<string, boolean>()
    yield* this.iterMessages(
      cursor => this.filterScopes(scopes, { authors, since: options.since, until: options.until, cursor, limit: options.pageSize ?? 100 }),
      raws => this.openDmBatch(raws, genesis, kp, signerCache, outgoingTargets),
      options.maxItems,
    )
  }

  subscribeDm(
    signer: MessagingSigner,
    peer: MessagingBytesLike,
    options: {
      author?: MessagingBytesLike | null
      since?: number
      limit?: number
      useHotkey?: boolean
      signal?: AbortSignal
    } = {},
  ): MessagingSubscription<LiveMessageEvent> {
    rejectUnknownOptions(options as Record<string, unknown>, ['author', 'since', 'limit', 'useHotkey', 'signal'], 'subscribeDm')
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    return this.subscribeMessages(async () => {
      const genesis = await this.genesisHash()
      const mePubHex = accountHex(kp.ss58Address, this.codec)
      const meAuthorHex = options.author != null ? accountHex(options.author, this.codec) : mePubHex
      const peerHex = accountHex(peer, this.codec)
      const { scopes, outgoingTargets } = await this.dmConversation(genesis, mePubHex, peerHex)
      const authors = [...new Set([meAuthorHex, peerHex])]
      const signerCache = new Map<string, boolean>()
      return {
        filter: this.filterScopes(scopes, { ...options, authors }),
        decode: raws => this.openDmBatch(raws, genesis, kp, signerCache, outgoingTargets),
      }
    }, options.signal)
  }
}

export function createMessagingClient(
  client: MessagingHostClient,
  codec: MessagingCodecAdapter,
): MessagingClient {
  return new MessagingClient(client, codec)
}
