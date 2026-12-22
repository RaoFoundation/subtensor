// Off-chain account messaging over Subtensor's chain-gated statement store.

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
  post: string | { MinStake: bigint }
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
  spaceId?: string
  channelId?: number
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

export interface GroupInfo {
  groupKey: string
  topic: string
}

export type LiveMessageEvent =
  | { kind: 'page'; page: MessagePage }
  | { kind: 'caughtUp'; caughtUp: boolean }
  | { kind: 'message'; message: VerifiedMessage }

export interface MessagingCodecAdapter {
  publicKeyFromSs58(address: string): Uint8Array
  ss58FromPublic(publicKey: Uint8Array, format?: number): string
}

export interface MessagingHostClient {
  genesisHash(): Promise<string>
  query(pallet: string, item: string, params?: unknown[]): Promise<unknown>
  runtime(api: string, method: string, params?: unknown[]): Promise<unknown>
  rpc(method: string, params?: unknown[]): Promise<unknown>
  rpcSubscribe(
    subscribeMethod: string,
    params: unknown[],
    unsubscribeMethod: string,
    onEvent: (value: unknown) => void,
  ): Promise<() => Promise<void>>
}

const REFUSAL_HINTS: Record<string, string> = {
  outOfWindow: 'timestamp outside node clock skew (60s) or 30-day retention window',
  unauthorized: 'signer not authorized, account below 0.1 TAO / neuron floor, or PostRule failed',
  removed: 'message was removed by a space moderator',
  banned: 'author is banned in this space',
  superseded: 'a newer statement already occupies this replacement slot',
  budgetExceeded: 'account byte quota exceeded; stake more TAO or let older messages age out',
  rateLimited: 'local ingress rate limit reached; retry shortly',
  malformed: 'invalid statement encoding, size limit exceeded, or bad signature',
  internalError: 'node statement store reported an internal error',
}

export class MessagingError extends Error {
  readonly kind: string
  readonly statementId?: string
  readonly reason?: string

  constructor(message: string, kind = 'messaging_error', statementId?: string, reason?: string) {
    super(message)
    this.name = 'MessagingError'
    this.kind = kind
    this.statementId = statementId
    this.reason = reason
  }
}

function checkSubmit(result: StatementSubmitResult, statementId: string, check: boolean): void {
  if (!check || result.ok) return
  const reason = result.reason ?? result.status
  const hint = REFUSAL_HINTS[reason]
  throw new MessagingError(
    `statement ${statementId} rejected: ${reason}${hint ? ` (${hint})` : ''}`,
    result.status,
    statementId,
    result.reason,
  )
}

function resolveKeypair(signer: MessagingSigner, useHotkey = false): MessagingKeypairLike {
  if (!signer || typeof signer !== 'object') {
    throw new MessagingError('expected a Keypair or wallet-like signer', 'invalid_key')
  }
  const direct = signer as MessagingKeypairLike
  if (typeof direct.nativeHandle === 'function' || typeof direct.wasmHandle === 'function') {
    return direct
  }
  const c = signer as { coldkey?: MessagingKeypairLike; hotkey?: MessagingKeypairLike; keypair?: MessagingKeypairLike }
  const chosen = useHotkey ? (c.hotkey ?? c.keypair) : (c.coldkey ?? c.keypair ?? c.hotkey)
  if (chosen && (typeof chosen.nativeHandle === 'function' || typeof chosen.wasmHandle === 'function')) {
    return chosen
  }
  throw new MessagingError('expected a Keypair or wallet-like signer', 'invalid_key')
}

export function messagingCall<T = Record<string, unknown>>(
  operation: string,
  payload: Record<string, unknown>,
  signer?: MessagingSigner | null,
  useHotkey = false,
): T {
  const kp = signer ? resolveKeypair(signer, useHotkey) : null
  const handle = kp ? (typeof kp.nativeHandle === 'function' ? kp.nativeHandle() : kp.wasmHandle!()) : undefined
  const raw = rawMessagingCall(operation, JSON.stringify(payload), handle)
  const resp = JSON.parse(raw) as { value?: T; error?: { kind?: string; message?: string } }
  if (resp.error) {
    throw new MessagingError(resp.error.message ?? 'messaging core error', resp.error.kind ?? 'error')
  }
  return resp.value as T
}

const utf8Encoder = new TextEncoder()
const utf8Decoder = new TextDecoder('utf-8', { fatal: true })

function toHex(value: MessagingBytesLike, expectedLen?: number, label = 'bytes'): string {
  const raw = value instanceof Uint8Array ? value : hexBytes(value.trim())
  if (expectedLen !== undefined && raw.length !== expectedLen) {
    throw new MessagingError(`${label} must be ${expectedLen} bytes, got ${raw.length}`, 'type')
  }
  return bytesHex(raw)
}

function payloadHex(data: string | Uint8Array): string {
  const raw = typeof data === 'string' ? utf8Encoder.encode(data) : data
  return bytesHex(raw)
}

function decodeUtf8(bytes: Uint8Array): string | null {
  try {
    return utf8Decoder.decode(bytes)
  } catch {
    return null
  }
}

function accountHex(account: MessagingBytesLike, codec: MessagingCodecAdapter): string {
  if (account instanceof Uint8Array) return toHex(account, 32, 'account')
  const s = account.trim()
  if (/^(0x)?[0-9a-fA-F]{64}$/.test(s)) return toHex(s, 32, 'account')
  return bytesHex(codec.publicKeyFromSs58(s))
}

function accountSs58(account: MessagingBytesLike, codec: MessagingCodecAdapter): string {
  return codec.ss58FromPublic(hexBytes(accountHex(account, codec)), 42)
}

function normalizeAuthors(
  authors: MessagingBytesLike | MessagingBytesLike[],
  codec: MessagingCodecAdapter,
): string[] {
  const list = Array.isArray(authors) ? authors : [authors]
  return list.map(a => accountHex(a, codec))
}

function pageFields(options: {
  since?: number
  until?: number
  cursor?: [number, MessagingBytesLike]
  limit?: number
}): { since?: number; before?: [number, string]; limit?: number } {
  const out: { since?: number; before?: [number, string]; limit?: number } = {}
  if (options.since !== undefined) out.since = Math.trunc(options.since)
  if (options.cursor !== undefined) {
    out.before = [Math.trunc(options.cursor[0]), toHex(options.cursor[1], 32, 'cursor')]
  } else if (options.until !== undefined) {
    out.before = [Math.trunc(options.until), `0x${'ff'.repeat(32)}`]
  }
  if (options.limit !== undefined) out.limit = Math.trunc(options.limit)
  return out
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
  return { type: 'ids', ids: ids.map(h => toHex(h, 32, 'statementId')) }
}

function parseSubmitResult(raw: unknown): StatementSubmitResult {
  if (typeof raw === 'string') return { status: raw, ok: raw === 'new' || raw === 'known' }
  if (raw && typeof raw === 'object') {
    const obj = raw as { status?: string; reason?: string }
    const status = String(obj.status ?? 'unknown')
    return { status, reason: obj.reason, ok: status === 'new' || status === 'known' }
  }
  throw new MessagingError(`unexpected statement_submit response: ${String(raw)}`)
}

function parseStatementPage(raw: unknown): StatementPage {
  const obj = (raw ?? {}) as { statements?: unknown[]; nextCursor?: [number, string] | null; truncated?: boolean }
  const nc = Array.isArray(obj.nextCursor) && obj.nextCursor.length === 2
    ? ([Number(obj.nextCursor[0]), String(obj.nextCursor[1])] as [number, string])
    : null
  return {
    statements: Array.isArray(obj.statements) ? obj.statements.map(String) : [],
    nextCursor: nc,
    truncated: Boolean(obj.truncated),
  }
}

function parseStatementStatus(raw: unknown): StatementStatus {
  const obj = (raw ?? {}) as Record<string, any>
  const acc = obj.account && typeof obj.account === 'object' ? obj.account : null
  return {
    archive: Boolean(obj.archive),
    retentionMs: Number(obj.retentionMs ?? 0),
    maxStoreBytes: Number(obj.maxStoreBytes ?? 0),
    globalBytes: Number(obj.globalBytes ?? 0),
    diskHorizonMs: Number(obj.diskHorizonMs ?? 0),
    caughtUp: Boolean(obj.caughtUp),
    account: acc
      ? {
          usedBytes: Number(acc.usedBytes ?? 0),
          budgetBytes: Number(acc.budgetBytes ?? 0),
          remainingBytes: Number(acc.remainingBytes ?? 0),
          tokenBucketBytes: Number(acc.tokenBucketBytes ?? 0),
        }
      : null,
  }
}

function parseStatementEvent(raw: unknown): StatementEvent {
  if (raw && typeof raw === 'object') {
    const obj = raw as Record<string, unknown>
    if ('page' in obj) return { kind: 'page', page: parseStatementPage(obj.page) }
    if ('caughtUp' in obj) return { kind: 'caughtUp', caughtUp: Boolean(obj.caughtUp) }
    if ('statement' in obj) return { kind: 'statement', statement: String(obj.statement) }
  }
  throw new MessagingError(`unexpected statement_subscribe event: ${String(raw)}`)
}

async function* rpcEventStream(
  client: MessagingHostClient,
  filter: MessagingFilter,
  signal?: AbortSignal,
): AsyncGenerator<StatementEvent> {
  const queue: StatementEvent[] = []
  let wake: (() => void) | null = null
  let closed = false
  let unsub: (() => Promise<void>) | null = null
  const onAbort = () => {
    closed = true
    wake?.()
  }
  signal?.addEventListener('abort', onAbort, { once: true })
  try {
    unsub = await client.rpcSubscribe('statement_subscribe', [filter], 'statement_unsubscribe', raw => {
      if (closed) return
      queue.push(parseStatementEvent(raw))
      const w = wake
      wake = null
      w?.()
    })
    while (!closed) {
      while (queue.length > 0) {
        yield queue.shift()!
        if (closed) return
      }
      await new Promise<void>(resolve => {
        wake = resolve
      })
    }
  } finally {
    closed = true
    signal?.removeEventListener('abort', onAbort)
    if (unsub) await unsub().catch(() => {})
  }
}

export class MessagingClient {
  private cachedGenesis: string | null = null

  constructor(
    private readonly client: MessagingHostClient,
    private readonly codec: MessagingCodecAdapter,
  ) {}

  filterScopes(
    scopes: MessagingScope[],
    options: {
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      until?: number
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): MessagingFilter {
    const flt: MessagingFilter = { type: 'scopes', scopes: [...scopes], ...pageFields(options) }
    if (options.authors !== undefined) flt.authors = normalizeAuthors(options.authors, this.codec)
    return flt
  }

  filterAuthors(
    authors: MessagingBytesLike | MessagingBytesLike[],
    options: {
      since?: number
      until?: number
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): MessagingFilter {
    return { type: 'authors', authors: normalizeAuthors(authors, this.codec), ...pageFields(options) }
  }

  async genesisHash(): Promise<string> {
    if (!this.cachedGenesis) {
      this.cachedGenesis = toHex(await this.client.genesisHash(), 32, 'genesis')
    }
    return this.cachedGenesis
  }

  // --- Chain reads & proxy encryption-key resolution ------------------------

  async spaces(): Promise<MessagingSpaceInfo[]> {
    const raw = (await this.client.runtime('MessagingRuntimeApi', 'messaging_spaces', [])) as any[]
    return (raw ?? []).map(sp => ({
      netuid: sp.netuid == null ? null : Number(sp.netuid),
      id: toHex(sp.id, 32, 'spaceId'),
      owner: sp.owner == null ? null : accountSs58(sp.owner, this.codec),
      channels: (sp.channels ?? []).map((ch: any) => ({
        id: Number(ch.id),
        name: typeof ch.name === 'string' ? ch.name : (decodeUtf8(new Uint8Array(ch.name ?? [])) ?? ''),
        post: ch.post,
      })),
      moderators: (sp.moderators ?? []).map((m: any) => accountSs58(m, this.codec)),
    }))
  }

  async canSign(author: MessagingBytesLike, signer: MessagingBytesLike): Promise<boolean> {
    const a = accountHex(author, this.codec)
    const s = accountHex(signer, this.codec)
    if (a === s) return true
    return Boolean(
      await this.client.runtime('MessagingRuntimeApi', 'messaging_can_sign', [
        accountSs58(a, this.codec),
        accountSs58(s, this.codec),
      ]),
    )
  }

  async budget(account: MessagingBytesLike): Promise<number> {
    return Number(
      await this.client.runtime('MessagingRuntimeApi', 'messaging_budget', [accountSs58(account, this.codec)]),
    )
  }

  async canPost(account: MessagingBytesLike, netuid: number | null = null, channelId = 0): Promise<boolean> {
    return Boolean(
      await this.client.runtime('MessagingRuntimeApi', 'messaging_can_post', [
        accountSs58(account, this.codec),
        netuid,
        Math.trunc(channelId),
      ]),
    )
  }

  async resolveEncryptionKey(account: MessagingBytesLike): Promise<string> {
    const accHex = accountHex(account, this.codec)
    const raw = (await this.client.query('Proxy', 'Proxies', [accountSs58(accHex, this.codec)])) as any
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

  // --- Low-level statement store RPC ----------------------------------------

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

  subscribeStatements(
    filter: MessagingFilter,
    options: { signal?: AbortSignal } = {},
  ): AsyncGenerator<StatementEvent> {
    return rpcEventStream(this.client, filter, options.signal)
  }

  async verifyStatement(raw: MessagingBytesLike): Promise<Record<string, unknown>> {
    return messagingCall('statement.verify', { genesis: await this.genesisHash(), raw: toHex(raw) })
  }

  async signRawStatement(
    signer: MessagingSigner,
    scope: MessagingScope,
    data: string | Uint8Array,
    options: { author?: MessagingBytesLike | null; channel?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean } = {},
  ): Promise<{ hash: string; raw: string }> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      scope,
      timeMs: options.timeMs ?? Date.now(),
      data: payloadHex(data),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    if (options.channel != null) payload.channel = toHex(options.channel, 32, 'channel')
    return messagingCall('statement.sign_raw', payload, signer, options.useHotkey ?? false)
  }

  // --- Internal helpers -----------------------------------------------------

  private async resolveSpaceId(space: MessagingSpaceRef): Promise<string> {
    if (space === null || typeof space === 'number') {
      const match = (await this.spaces()).find(s => s.netuid === space)
      if (!match) {
        throw new MessagingError(
          `no live messaging space for ${space === null ? 'general space' : `subnet ${space}`}`,
          'unknown_space',
        )
      }
      return match.id
    }
    return toHex(space, 32, 'spaceId')
  }

  private async checkSigner(authorHex: string, signerHex: string, cache: Map<string, boolean>): Promise<boolean> {
    if (authorHex === signerHex) return true
    const key = `${authorHex}:${signerHex}`
    let ok = cache.get(key)
    if (ok === undefined) {
      ok = await this.canSign(authorHex, signerHex)
      cache.set(key, ok)
    }
    return ok
  }

  private toMessage(opened: any, extra: { spaceId?: string; channelId?: number } = {}): VerifiedMessage {
    const authorHex = String(opened.author)
    const data = hexBytes(String(opened.data))
    return {
      id: String(opened.hash),
      author: accountSs58(authorHex, this.codec),
      authorHex,
      signer: String(opened.signer),
      timeMs: Number(opened.time),
      data,
      text: decodeUtf8(data),
      ...extra,
    }
  }

  private async *streamMessages(
    filter: MessagingFilter,
    openBatch: (raws: string[], cache: Map<string, boolean>) => Promise<VerifiedMessage[]>,
    signal?: AbortSignal,
  ): AsyncGenerator<LiveMessageEvent> {
    const cache = new Map<string, boolean>()
    for await (const ev of this.subscribeStatements(filter, { signal })) {
      if (ev.kind === 'page') {
        const messages = await openBatch(ev.page.statements, cache)
        yield {
          kind: 'page',
          page: { messages, nextCursor: ev.page.nextCursor, truncated: ev.page.truncated },
        }
      } else if (ev.kind === 'caughtUp') {
        yield ev
      } else {
        for (const message of await openBatch([ev.statement], cache)) {
          yield { kind: 'message', message }
        }
      }
    }
  }

  private async openPublicBatch(
    raws: string[],
    genesis: string,
    cache: Map<string, boolean>,
    expected: { space?: string; channels?: Set<number> } = {},
  ): Promise<VerifiedMessage[]> {
    const out: VerifiedMessage[] = []
    for (const raw of raws) {
      let ver: any
      try {
        ver = messagingCall('statement.verify', { genesis, raw })
      } catch (err) {
        if (err instanceof MessagingError) continue
        throw err
      }
      const scope = ver.scope as { kind?: string; space?: string; channelId?: number } | undefined
      if (!scope || scope.kind !== 'public' || ver.channel != null || !scope.space || scope.channelId == null) {
        continue
      }
      const sp = String(scope.space)
      const ch = Math.trunc(Number(scope.channelId))
      if (expected.space != null && sp !== expected.space) continue
      if (expected.channels != null && !expected.channels.has(ch)) continue
      if (!(await this.checkSigner(String(ver.author), String(ver.signer), cache))) continue
      out.push(this.toMessage(ver, { spaceId: sp, channelId: ch }))
    }
    return out
  }

  private async resolvePublicChannels(
    space: MessagingSpaceRef,
    channelId: number | null | undefined,
    channels?: number[],
  ): Promise<{ spaceHex: string; chIds: number[] }> {
    const spaceHex = await this.resolveSpaceId(space)
    if (channels != null) return { spaceHex, chIds: [...new Set(channels.map(c => Math.trunc(c)))] }
    if (channelId !== null && channelId !== undefined) return { spaceHex, chIds: [Math.trunc(channelId)] }
    const match = (await this.spaces()).find(s => s.id === spaceHex)
    return { spaceHex, chIds: match ? match.channels.map(c => c.id) : [] }
  }

  // --- Public channels ------------------------------------------------------

  async sendPublic(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    data: string | Uint8Array,
    options: { channelId?: number; author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      space: await this.resolveSpaceId(space),
      channelId: Math.trunc(options.channelId ?? 0),
      timeMs: options.timeMs ?? Date.now(),
      data: payloadHex(data),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>('public.build_message', payload, signer, options.useHotkey ?? false)
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  async readPublic(
    space: MessagingSpaceRef = null,
    options: {
      channelId?: number | null
      channels?: number[]
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      until?: number
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): Promise<MessagePage> {
    const { spaceHex, chIds } = await this.resolvePublicChannels(
      space,
      options.channelId === undefined ? 0 : options.channelId,
      options.channels,
    )
    if (chIds.length === 0) return { messages: [], nextCursor: null, truncated: false }
    const page = await this.readStatements(
      this.filterScopes(chIds.map(id => scopePublic(spaceHex, id)), options),
    )
    const messages = await this.openPublicBatch(page.statements, await this.genesisHash(), new Map(), {
      space: spaceHex,
      channels: new Set(chIds),
    })
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *subscribePublic(
    space: MessagingSpaceRef = null,
    options: {
      channelId?: number | null
      channels?: number[]
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      limit?: number
      signal?: AbortSignal
    } = {},
  ): AsyncGenerator<LiveMessageEvent> {
    const { spaceHex, chIds } = await this.resolvePublicChannels(
      space,
      options.channelId === undefined ? 0 : options.channelId,
      options.channels,
    )
    if (chIds.length === 0) return
    const genesis = await this.genesisHash()
    const chSet = new Set(chIds)
    yield* this.streamMessages(
      this.filterScopes(chIds.map(id => scopePublic(spaceHex, id)), options),
      (raws, c) => this.openPublicBatch(raws, genesis, c, { space: spaceHex, channels: chSet }),
      options.signal,
    )
  }

  async readByAuthor(
    authors: MessagingBytesLike | MessagingBytesLike[],
    options: { since?: number; until?: number; cursor?: [number, MessagingBytesLike]; limit?: number } = {},
  ): Promise<MessagePage> {
    const page = await this.readStatements(this.filterAuthors(authors, options))
    const messages = await this.openPublicBatch(page.statements, await this.genesisHash(), new Map())
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *subscribeByAuthor(
    authors: MessagingBytesLike | MessagingBytesLike[],
    options: { since?: number; limit?: number; signal?: AbortSignal } = {},
  ): AsyncGenerator<LiveMessageEvent> {
    const genesis = await this.genesisHash()
    yield* this.streamMessages(
      this.filterAuthors(authors, options),
      (raws, c) => this.openPublicBatch(raws, genesis, c),
      options.signal,
    )
  }

  // --- Moderation -----------------------------------------------------------

  private async sendMod(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    action: ModAction,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      space: await this.resolveSpaceId(space),
      timeMs: options.timeMs ?? Date.now(),
      action,
    }
    if (options.author != null) payload.moderator = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>('public.build_mod_action', payload, signer, options.useHotkey ?? false)
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  removeMessage(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    targetId: MessagingBytesLike,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    return this.sendMod(signer, space, { kind: 'remove', target: toHex(targetId, 32, 'targetId') }, options)
  }

  ban(
    signer: MessagingSigner,
    space: MessagingSpaceRef,
    account: MessagingBytesLike,
    options: { active?: boolean; author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    return this.sendMod(
      signer,
      space,
      { kind: 'ban', account: accountHex(account, this.codec), active: options.active ?? true },
      options,
    )
  }

  private async openModBatch(
    raws: string[],
    genesis: string,
    spaceHex: string,
    cache: Map<string, boolean>,
  ): Promise<VerifiedModAction[]> {
    const out: VerifiedModAction[] = []
    for (const raw of raws) {
      let opened: any
      try {
        opened = messagingCall('public.open_mod_action', { genesis, raw, space: spaceHex })
      } catch (err) {
        if (err instanceof MessagingError) continue
        throw err
      }
      if (!(await this.checkSigner(String(opened.author), String(opened.signer), cache))) continue
      const action: ModAction = opened.action.kind === 'ban'
        ? { kind: 'ban', account: accountSs58(opened.action.account, this.codec), active: Boolean(opened.action.active) }
        : { kind: 'remove', target: String(opened.action.target) }
      out.push({
        id: String(opened.hash),
        author: accountSs58(opened.author, this.codec),
        authorHex: String(opened.author),
        signer: String(opened.signer),
        timeMs: Number(opened.time),
        action,
      })
    }
    return out
  }

  async readModeration(
    space: MessagingSpaceRef = null,
    options: { since?: number; until?: number; cursor?: [number, MessagingBytesLike]; limit?: number } = {},
  ): Promise<VerifiedModAction[]> {
    const spaceHex = await this.resolveSpaceId(space)
    const page = await this.readStatements(this.filterScopes([scopeModeration(spaceHex)], options))
    return this.openModBatch(page.statements, await this.genesisHash(), spaceHex, new Map())
  }

  async activeBans(space: MessagingSpaceRef = null, options: { limit?: number } = {}): Promise<string[]> {
    const maxActions = options.limit ?? 500
    const spaceHex = await this.resolveSpaceId(space)
    const genesis = await this.genesisHash()
    const cache = new Map<string, boolean>()
    const banned = new Set<string>()
    let cursor: [number, string] | undefined
    let seen = 0
    while (seen < maxActions) {
      const page = await this.readStatements(
        this.filterScopes([scopeModeration(spaceHex)], { cursor, limit: Math.min(maxActions - seen, 500) }),
      )
      for (const item of await this.openModBatch(page.statements, genesis, spaceHex, cache)) {
        seen += 1
        if (item.action.kind === 'ban' && item.action.active) banned.add(item.action.account)
      }
      if (!page.truncated || !page.nextCursor || (cursor && page.nextCursor[0] === cursor[0] && page.nextCursor[1] === cursor[1])) {
        break
      }
      cursor = page.nextCursor
    }
    return [...banned].sort()
  }

  // --- Universal direct messages --------------------------------------------

  async sendDm(
    signer: MessagingSigner,
    recipient: MessagingBytesLike,
    data: string | Uint8Array,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      recipient: await this.resolveEncryptionKey(recipient),
      timeMs: options.timeMs ?? Date.now(),
      data: payloadHex(data),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>('dm.build_message', payload, signer, options.useHotkey ?? false)
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  private async openDmBatch(
    raws: string[],
    genesis: string,
    kp: MessagingKeypairLike,
    cache: Map<string, boolean>,
    outgoingRecipients: string[] = [],
  ): Promise<VerifiedMessage[]> {
    const mePub = accountHex(kp.ss58Address, this.codec)
    const out: VerifiedMessage[] = []
    for (const raw of raws) {
      let opened: any = null
      try {
        opened = messagingCall('dm.open_message', { genesis, raw }, kp)
      } catch (err) {
        if (!(err instanceof MessagingError)) throw err
        for (const recip of outgoingRecipients) {
          try {
            const cand = messagingCall<any>('dm.open_message', { genesis, raw, recipient: recip }, kp)
            if (String(cand.signer) === mePub) {
              opened = cand
              break
            }
          } catch (e2) {
            if (!(e2 instanceof MessagingError)) throw e2
          }
        }
      }
      if (!opened) continue
      if (!(await this.checkSigner(String(opened.author), String(opened.signer), cache))) continue
      out.push(this.toMessage(opened))
    }
    return out
  }

  private async dmFilter(
    kp: MessagingKeypairLike,
    peer?: MessagingBytesLike,
    author?: MessagingBytesLike | null,
  ): Promise<{ genesis: string; scopes: MessagingScope[]; authors?: string[]; outgoingRecipients: string[] }> {
    const genesis = await this.genesisHash()
    const mePub = accountHex(kp.ss58Address, this.codec)
    const myTopic = messagingCall<{ topic: string }>('derive.dm_topic', { genesis, recipient: mePub }).topic
    if (peer == null) return { genesis, scopes: [scopePrivate(myTopic)], outgoingRecipients: [] }
    const meAuthor = author != null ? accountHex(author, this.codec) : mePub
    const peerHex = accountHex(peer, this.codec)
    const peerTarget = await this.resolveEncryptionKey(peerHex)
    const peerTopic = messagingCall<{ topic: string }>('derive.dm_topic', { genesis, recipient: peerTarget }).topic
    const scopes = [scopePrivate(myTopic)]
    if (peerTopic !== myTopic) scopes.push(scopePrivate(peerTopic))
    return {
      genesis,
      scopes,
      authors: [...new Set([meAuthor, peerHex])],
      outgoingRecipients: [peerTarget],
    }
  }

  async readInbox(
    signer: MessagingSigner,
    options: { since?: number; until?: number; cursor?: [number, MessagingBytesLike]; limit?: number; useHotkey?: boolean } = {},
  ): Promise<MessagePage> {
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const { genesis, scopes } = await this.dmFilter(kp)
    const page = await this.readStatements(this.filterScopes(scopes, options))
    const messages = await this.openDmBatch(page.statements, genesis, kp, new Map())
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *subscribeInbox(
    signer: MessagingSigner,
    options: { since?: number; limit?: number; useHotkey?: boolean; signal?: AbortSignal } = {},
  ): AsyncGenerator<LiveMessageEvent> {
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const { genesis, scopes } = await this.dmFilter(kp)
    yield* this.streamMessages(
      this.filterScopes(scopes, options),
      (raws, c) => this.openDmBatch(raws, genesis, kp, c),
      options.signal,
    )
  }

  async readDm(
    signer: MessagingSigner,
    peer: MessagingBytesLike,
    options: { author?: MessagingBytesLike | null; since?: number; until?: number; cursor?: [number, MessagingBytesLike]; limit?: number; useHotkey?: boolean } = {},
  ): Promise<MessagePage> {
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const { genesis, scopes, authors, outgoingRecipients } = await this.dmFilter(kp, peer, options.author)
    const page = await this.readStatements(this.filterScopes(scopes, { ...options, authors }))
    const messages = await this.openDmBatch(page.statements, genesis, kp, new Map(), outgoingRecipients)
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *subscribeDm(
    signer: MessagingSigner,
    peer: MessagingBytesLike,
    options: { author?: MessagingBytesLike | null; since?: number; limit?: number; useHotkey?: boolean; signal?: AbortSignal } = {},
  ): AsyncGenerator<LiveMessageEvent> {
    const kp = resolveKeypair(signer, options.useHotkey ?? false)
    const { genesis, scopes, authors, outgoingRecipients } = await this.dmFilter(kp, peer, options.author)
    yield* this.streamMessages(
      this.filterScopes(scopes, { ...options, authors }),
      (raws, c) => this.openDmBatch(raws, genesis, kp, c, outgoingRecipients),
      options.signal,
    )
  }

  // --- Symmetric-key encrypted private groups -------------------------------

  async createGroup(): Promise<GroupInfo> {
    return messagingCall<GroupInfo>('group.create', { genesis: await this.genesisHash() })
  }

  async groupTopic(groupKey: MessagingBytesLike): Promise<string> {
    return messagingCall<{ topic: string }>('group.topic', {
      genesis: await this.genesisHash(),
      groupKey: toHex(groupKey, 32, 'groupKey'),
    }).topic
  }

  async inviteGroup(
    signer: MessagingSigner,
    recipient: MessagingBytesLike,
    groupKey: MessagingBytesLike,
    options: { name?: string; author?: MessagingBytesLike | null; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const body: Record<string, string> = { type: 'group_invite', groupKey: toHex(groupKey, 32, 'groupKey') }
    if (options.name !== undefined) body.name = options.name
    return this.sendDm(signer, recipient, JSON.stringify(body), options)
  }

  async sendGroup(
    signer: MessagingSigner,
    groupKey: MessagingBytesLike,
    data: string | Uint8Array,
    options: { author?: MessagingBytesLike | null; timeMs?: number; useHotkey?: boolean; check?: boolean } = {},
  ): Promise<SentStatement> {
    const payload: Record<string, unknown> = {
      genesis: await this.genesisHash(),
      groupKey: toHex(groupKey, 32, 'groupKey'),
      timeMs: options.timeMs ?? Date.now(),
      data: payloadHex(data),
    }
    if (options.author != null) payload.author = accountHex(options.author, this.codec)
    const built = messagingCall<{ hash: string; raw: string }>('group.build_message', payload, signer, options.useHotkey ?? false)
    const result = await this.submitStatement(built.raw)
    checkSubmit(result, built.hash, options.check ?? true)
    return { id: built.hash, raw: built.raw, result }
  }

  private async openGroupBatch(
    raws: string[],
    genesis: string,
    keyHex: string,
    cache: Map<string, boolean>,
  ): Promise<VerifiedMessage[]> {
    const out: VerifiedMessage[] = []
    for (const raw of raws) {
      let opened: any
      try {
        opened = messagingCall('group.open_message', { genesis, groupKey: keyHex, raw })
      } catch (err) {
        if (err instanceof MessagingError) continue
        throw err
      }
      if (!(await this.checkSigner(String(opened.author), String(opened.signer), cache))) continue
      out.push(this.toMessage(opened))
    }
    return out
  }

  async readGroup(
    groupKey: MessagingBytesLike,
    options: {
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      until?: number
      cursor?: [number, MessagingBytesLike]
      limit?: number
    } = {},
  ): Promise<MessagePage> {
    const genesis = await this.genesisHash()
    const keyHex = toHex(groupKey, 32, 'groupKey')
    const topic = await this.groupTopic(keyHex)
    const page = await this.readStatements(this.filterScopes([scopePrivate(topic)], options))
    const messages = await this.openGroupBatch(page.statements, genesis, keyHex, new Map())
    return { messages, nextCursor: page.nextCursor, truncated: page.truncated }
  }

  async *subscribeGroup(
    groupKey: MessagingBytesLike,
    options: {
      authors?: MessagingBytesLike | MessagingBytesLike[]
      since?: number
      limit?: number
      signal?: AbortSignal
    } = {},
  ): AsyncGenerator<LiveMessageEvent> {
    const genesis = await this.genesisHash()
    const keyHex = toHex(groupKey, 32, 'groupKey')
    const topic = await this.groupTopic(keyHex)
    yield* this.streamMessages(
      this.filterScopes([scopePrivate(topic)], options),
      (raws, c) => this.openGroupBatch(raws, genesis, keyHex, c),
      options.signal,
    )
  }
}

export function createMessagingClient(
  client: MessagingHostClient,
  codec: MessagingCodecAdapter,
): MessagingClient {
  return new MessagingClient(client, codec)
}
