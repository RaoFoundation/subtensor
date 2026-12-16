import { createHttpAuth, HTTP_AUTH_HEADERS } from './http-auth'
import { bytesHex, type PortableCrypto, type PortableSigner } from './portable'

export const MAX_SERVICE_DOCUMENT_BYTES = 8 << 20
export const MAX_SERVICE_SPEC_BYTES = 16 << 20
export const MAX_SERVICE_RESPONSE_BYTES = 64 << 20
export const MAX_SERVICE_NAME_LENGTH = 200
export const MAX_SERVICE_SPECS = 8
export const SERVICE_TIMEOUT_MS = 60_000
export const SERVICE_FETCH_TIMEOUT_MS = 20_000
const RESOLVE_BUDGET = 200_000
const RESOLVE_DEPTH = 32
const MAX_TOOL_NODES = 2_000_000
const MAX_REDIRECTS = 5
const METHODS = ['get', 'put', 'post', 'delete', 'patch', 'head', 'options', 'trace'] as const
const FOREIGN_SCHEMES = new Set(['http', 'oauth2', 'openIdConnect', 'mutualTLS', 'apiKey'])
const BTAUTH_HEADERS = new Set(Object.values(HTTP_AUTH_HEADERS).map(value => value.toLowerCase()))
const encoder = new TextEncoder()
const decoder = new TextDecoder('utf-8', { fatal: false })

export type ServiceErrorCode =
  | 'invalid_argument'
  | 'not_found'
  | 'ambiguous'
  | 'unusable'
  | 'unreachable'
  | 'timeout'
  | 'limit_exceeded'
  | 'http'
  | 'invalid_response'

export class ServiceError extends Error {
  readonly code: ServiceErrorCode
  readonly status?: number
  constructor(message: string, code: ServiceErrorCode = 'unusable', status?: number) {
    super(message)
    this.name = 'ServiceError'
    this.code = code
    this.status = status
  }
}

export interface ServiceFetchInit {
  method: string
  headers: Record<string, string>
  body?: Uint8Array
  signal?: AbortSignal
  redirect?: 'error' | 'manual' | 'follow'
}

export type ServiceFetcher = (url: string, init: ServiceFetchInit) => Promise<{
  status: number
  headers: Headers | Record<string, string>
  url?: string
  arrayBuffer(): Promise<ArrayBuffer>
  body?: ReadableStream<Uint8Array> | null
}>

export interface ServiceReadClient {
  readonly endpoint?: string
  readonly network?: string
  at(block?: number | null): Promise<{
    read(name: any, params?: any): Promise<any>
    queryMap(item: readonly [string, string], params?: any[]): Promise<Array<[any, any]>>
  }>
}

export type ServiceHostLookup = (hostname: string) => Promise<readonly string[]>

export interface ServiceBalanceOptions {
  signer?: PortableSigner
  timeoutMs?: number
  fetch?: ServiceFetcher
  lookup?: ServiceHostLookup
}

export interface ServiceCallOptions {
  signer?: PortableSigner
  body?: unknown
  timeoutMs?: number
  fetch?: ServiceFetcher
  lookup?: ServiceHostLookup
}

export interface LoadServiceOptions {
  fetch?: ServiceFetcher
  /** Explicit opt-in to allow HTTP and loopback/private/link-local service URLs. Defaults to false. */
  allowPrivateUrls?: boolean
  lookup?: ServiceHostLookup
}

export interface LoadServiceUrlOptions {
  netuid?: number
  hotkeySs58?: string
  fetch?: ServiceFetcher
  /** Explicit opt-in to allow HTTP and loopback/private/link-local service URLs. Defaults to false. */
  allowPrivateUrls?: boolean
  lookup?: ServiceHostLookup
}

export interface DiscoverServicesOptions<T = PublishedService> {
  netuid?: number
  select?: (entry: PublishedService) => T
  concurrency?: number
  fetch?: ServiceFetcher
  /** Explicit opt-in to allow HTTP and loopback/private/link-local service URLs. Defaults to false. */
  allowPrivateUrls?: boolean
  lookup?: ServiceHostLookup
}

export interface ServiceInputInit {
  readonly name: string
  readonly location: 'path' | 'query' | 'header' | 'field' | 'body'
  readonly required: boolean
  readonly description: string
  readonly schema: Record<string, any>
  readonly explode?: boolean
  readonly requiredInBody?: boolean
  readonly binary?: boolean
}

export class ServiceInput {
  readonly name: string
  readonly location: 'path' | 'query' | 'header' | 'field' | 'body'
  readonly required: boolean
  readonly description: string
  readonly schema: Record<string, any>
  readonly explode: boolean
  readonly requiredInBody: boolean
  readonly binary: boolean

  constructor(init: ServiceInputInit) {
    this.name = init.name
    this.location = init.location
    this.required = init.required
    this.description = init.description
    this.schema = init.schema
    this.explode = init.explode ?? false
    this.requiredInBody = init.requiredInBody ?? false
    this.binary = init.binary ?? false
  }

  get mustSupply(): boolean {
    return this.required && (this.location === 'body' || !('const' in this.schema || 'default' in this.schema))
  }

  get command(): string {
    return toKebab(this.name)
  }
}

export class ServiceSkipped {
  constructor(
    readonly method: string,
    readonly path: string,
    readonly id: string,
    readonly reason: string,
  ) {}

  toString(): string {
    const head = `${this.method} ${this.path}`.trim()
    return this.id ? `${head} (${this.id}) ${this.reason}` : `${head} ${this.reason}`
  }
}

export class ServiceResponse {
  readonly headers: Readonly<Record<string, string>>
  constructor(
    readonly status: number,
    headers: Record<string, string>,
    readonly content: Uint8Array,
    readonly url = '',
  ) {
    const normalized: Record<string, string> = {}
    for (const [key, value] of Object.entries(headers)) normalized[key.toLowerCase()] = value
    this.headers = Object.freeze(normalized)
  }

  get ok(): boolean {
    return this.status >= 200 && this.status < 300
  }

  get contentType(): string {
    return baseMediaType(this.headers['content-type'] ?? '')
  }

  get isJson(): boolean {
    return isJsonMedia(this.contentType)
  }

  text(): string {
    return decoder.decode(this.content)
  }

  json<T = any>(): T {
    if (!this.content.length) throw new ServiceError(`empty response from ${this.url || 'service'}`, 'invalid_response')
    try {
      return JSON.parse(this.text()) as T
    } catch {
      throw new ServiceError(`invalid JSON from ${this.url || 'service'}`, 'invalid_response')
    }
  }
}

export interface PreparedServiceRequest {
  readonly method: string
  readonly url: string
  readonly target: string
  readonly headers: Record<string, string>
  readonly body: Uint8Array
}

export interface ServiceOperationInit {
  readonly id: string
  readonly operationId: string
  readonly method: string
  readonly path: string
  readonly auth: 'hotkey' | 'optional' | 'open'
  readonly summary: string
  readonly description: string
  readonly inputs: readonly ServiceInput[]
  readonly apiUrl: string
  readonly bodyType: string
  readonly bodyKind: 'json' | 'form' | 'multipart' | 'raw'
  readonly bodyInput?: ServiceInput
  readonly tags: readonly string[]
  readonly spec: Record<string, any>
  readonly toolName: string
}

export class ServiceOperation {
  readonly id: string
  readonly operationId: string
  readonly method: string
  readonly path: string
  readonly auth: 'hotkey' | 'optional' | 'open'
  readonly summary: string
  readonly description: string
  readonly inputs: readonly ServiceInput[]
  readonly apiUrl: string
  readonly bodyType: string
  readonly bodyKind: 'json' | 'form' | 'multipart' | 'raw'
  readonly bodyInput?: ServiceInput
  readonly tags: readonly string[]
  readonly spec: Record<string, any>
  readonly toolName: string
  private readonly resolvedSchemas: Map<string, any>

  constructor(init: ServiceOperationInit) {
    this.id = init.id
    this.operationId = init.operationId
    this.method = init.method
    this.path = init.path
    this.auth = init.auth
    this.summary = init.summary
    this.description = init.description
    this.inputs = Object.freeze([...init.inputs])
    this.apiUrl = init.apiUrl
    this.bodyType = init.bodyType
    this.bodyKind = init.bodyKind
    this.bodyInput = init.bodyInput
    this.tags = Object.freeze([...init.tags])
    this.spec = init.spec
    this.toolName = init.toolName
    this.resolvedSchemas = new Map()
  }

  get command(): string {
    return toKebab(this.id)
  }

  private schemaOf(name: string, schema: Record<string, any>): any {
    if (!this.resolvedSchemas.has(name)) {
      this.resolvedSchemas.set(name, resolveSchema(this.spec, schema, { remaining: RESOLVE_BUDGET }))
    }
    return this.resolvedSchemas.get(name)
  }

  prepare(inputs: Record<string, unknown> = {}, body?: unknown): PreparedServiceRequest {
    if (inputs == null || typeof inputs !== 'object' || Array.isArray(inputs)) {
      throw new ServiceError(`${this.id} takes its inputs as a mapping of names to values`, 'invalid_argument')
    }
    const known = new Map(this.inputs.map(item => [item.name, item]))
    const working: Record<string, unknown> = { ...inputs }
    for (const [name, value] of Object.entries(working)) {
      const item = known.get(name)
      if (!item || item.binary) continue
      if (value == null && item.location !== 'body' && item.location !== 'field') continue
      if (item.location === 'body' && this.bodyKind === 'raw') continue
      const schema = this.schemaOf(name, item.schema)
      if (!fitsSchema(schema, value)) {
        throw new ServiceError(`${this.id} takes ${JSON.stringify(name)} as ${placeholder(schema)}`, 'invalid_argument')
      }
    }
    let resolvedBody = body
    let hasExplicitBody = arguments.length >= 2 && body !== undefined
    if (this.bodyInput && known.has(this.bodyInput.name) && this.bodyInput.name in working) {
      if (hasExplicitBody) throw new ServiceError(`${this.id} received its body twice`, 'invalid_argument')
      resolvedBody = working[this.bodyInput.name]
      delete working[this.bodyInput.name]
      hasExplicitBody = true
    }
    const bodyInputNames = new Set(this.inputs.filter(i => i.location === 'body' || i.location === 'field').map(i => i.name))
    for (const name of Object.keys(working)) if (!known.has(name)) bodyInputNames.add(name)
    if (hasExplicitBody && (!this.bodyType || Object.keys(working).some(name => bodyInputNames.has(name)))) {
      throw new ServiceError(`${this.id} cannot take a separate body with these inputs`, 'invalid_argument')
    }
    if (hasExplicitBody && this.bodyInput && this.bodyKind !== 'raw' && !this.bodyInput.binary) {
      const bodySchema = this.schemaOf('__body__', this.bodyInput.schema)
      if (!fitsSchema(bodySchema, resolvedBody)) {
        throw new ServiceError(`${this.id} takes ${JSON.stringify(this.bodyInput.name)} as ${placeholder(bodySchema)}`, 'invalid_argument')
      }
      if (resolvedBody != null && typeof resolvedBody === 'object' && !Array.isArray(resolvedBody)) {
        for (const [name, value] of Object.entries(resolvedBody)) {
          const item = known.get(name)
          if (!item || item.location !== 'field' || item.binary) continue
          const schema = this.schemaOf(name, item.schema)
          if (!fitsSchema(schema, value)) {
            throw new ServiceError(`${this.id} takes ${JSON.stringify(name)} as ${placeholder(schema)}`, 'invalid_argument')
          }
        }
      } else if (this.inputs.some(i => i.location === 'field') && !(resolvedBody === null && isNullable(bodySchema))) {
        throw new ServiceError(`${this.id} takes ${JSON.stringify(this.bodyInput.name)} as OBJECT`, 'invalid_argument')
      }
    }
    const bodyRequired = this.bodyInput?.required ?? false
    const withBody = bodyRequired || Object.keys(working).some(name => bodyInputNames.has(name))
    const required = this.inputs.filter(i => (i.required || (withBody && i.requiredInBody)) && !(hasExplicitBody && bodyInputNames.has(i.name)))
    for (const item of required) {
      if (!(item.name in working)) {
        if ('const' in item.schema) working[item.name] = item.schema.const
        else if ('default' in item.schema) working[item.name] = item.schema.default
      }
    }
    const missing = required
      .filter(i => (i.location === 'field' ? !(i.name in working) : working[i.name] == null))
      .map(i => i.name)
    if (hasExplicitBody && resolvedBody != null && typeof resolvedBody === 'object' && !Array.isArray(resolvedBody)) {
      for (const item of this.inputs) {
        if (item.location === 'field' && item.requiredInBody && !(item.name in resolvedBody)) missing.push(item.name)
      }
    }
    if (missing.length) {
      throw new ServiceError(`${this.id} needs ${missing.map(name => JSON.stringify(name)).join(', ')}`, 'invalid_argument')
    }

    let path = this.path
    const query: string[] = []
    const headers: Record<string, string> = { Accept: 'application/json, */*' }
    const fields: Record<string, unknown> = {}
    for (const item of this.inputs) {
      if (!(item.name in working)) continue
      const value = working[item.name]
      if (item.location === 'field') fields[item.name] = value
      else if (item.location === 'body') { resolvedBody = value; hasExplicitBody = true }
      else if (value == null) continue
      else if (item.location === 'path') {
        const text = formatSimple(item, value, textValue).split('/').map(encodeURIComponent).join('%2F')
        if (text === '' || text === '.' || text === '..') {
          throw new ServiceError(`${this.id} cannot take ${JSON.stringify(text)} as ${item.name}`, 'invalid_argument')
        }
        path = path.replaceAll(`{${item.name}}`, text)
      } else if (item.location === 'query') {
        query.push(...encodeQueryPairs(item.name, item.explode, value))
      } else if (sendableHeader(item.name)) {
        const rawText = formatSimple(item, value, textValue)
        if (!headerSafe(rawText)) throw new ServiceError(`${this.id} header ${item.name} contains invalid characters`, 'invalid_argument')
        headers[item.name] = rawText
      }
    }
    for (const [name, value] of Object.entries(working)) if (!known.has(name)) fields[name] = value

    let data: Uint8Array = new Uint8Array()
    if (hasExplicitBody || Object.keys(fields).length > 0 || bodyRequired) {
      const encoded = encodeRequestBody(this, hasExplicitBody ? resolvedBody : fields)
      data = encoded.bytes
      if (encoded.contentType) headers['Content-Type'] = encoded.contentType
    }
    if (path.includes('{')) throw new ServiceError(`${this.id} has a path parameter it does not declare`)
    const base = new URL(this.apiUrl)
    const fullPath = `${base.pathname.replace(/\/$/, '')}${path}`
    const baseQuery = base.search.replace(/^\?/, '')
    const queryText = [baseQuery, query.join('&')].filter(Boolean).join('&')
    const target = queryText ? `${fullPath}?${queryText}` : fullPath
    const url = `${base.origin}${target}`
    return { method: this.method, url, target, headers, body: data }
  }
}

export interface ServiceDocumentInit {
  readonly netuid: number
  readonly hotkey: string
  readonly url: string
  readonly name: string
  readonly description: string
  readonly balanceUrl: string
  readonly documentUrl: string
  readonly document: Record<string, any>
  readonly local?: boolean
  readonly owner?: boolean
  readonly lookup?: ServiceHostLookup
}

export class ServiceDocument {
  readonly netuid: number
  readonly hotkey: string
  readonly url: string
  readonly name: string
  readonly description: string
  readonly balanceUrl: string
  readonly documentUrl: string
  readonly document: Readonly<Record<string, any>>
  readonly local: boolean
  readonly owner?: boolean
  protected readonly defaultLookup?: ServiceHostLookup
  protected readonly auth: ReturnType<PortableCrypto extends never ? never : typeof createHttpAuth>

  constructor(init: ServiceDocumentInit, crypto: PortableCrypto) {
    this.netuid = init.netuid
    this.hotkey = init.hotkey
    this.url = init.url
    this.name = init.name
    this.description = init.description
    this.balanceUrl = init.balanceUrl
    this.documentUrl = init.documentUrl
    this.document = init.document
    this.local = init.local ?? false
    this.owner = init.owner
    this.defaultLookup = init.lookup
    this.auth = createHttpAuth(crypto)
  }

  get signable(): boolean {
    return this.owner != null || (this.local && isLocalUrl(this.documentUrl))
  }

  protected checkSignable(targetUrl: string): void {
    if (this.owner == null && !(this.signable && isLocalUrl(targetUrl))) {
      throw new ServiceError(
        `${this.url} was read by its url, so nothing ties hotkey ${this.hotkey} to it; signed requests require a published service or a local document and endpoint`,
        'invalid_argument',
      )
    }
  }

  async balance(hotkeySs58?: string, options: ServiceBalanceOptions = {}): Promise<Record<string, any>> {
    const resolvedHotkey = hotkeySs58 ?? options.signer?.ss58Address
    if (!resolvedHotkey) throw new ServiceError('name the hotkey whose balance to read', 'invalid_argument')
    const urlObj = new URL(this.balanceUrl)
    urlObj.searchParams.delete('hotkey')
    urlObj.searchParams.append('hotkey', resolvedHotkey)
    const url = urlObj.toString()
    const target = `${urlObj.pathname || '/'}${urlObj.search}`
    const send = async (signer?: PortableSigner) => {
      const headers: Record<string, string> = { Accept: 'application/json' }
      if (signer) Object.assign(headers, await this.auth.sign(signer, { method: 'GET', path: target, receiverSs58: this.hotkey }))
      return sendHttp('GET', url, headers, new Uint8Array(), this.local, MAX_SERVICE_DOCUMENT_BYTES, options.timeoutMs ?? SERVICE_FETCH_TIMEOUT_MS, Boolean(signer), options.fetch, options.lookup ?? this.defaultLookup)
    }
    let response = await send()
    if ((response.status === 401 || response.status === 403) && options.signer) {
      if (options.signer.ss58Address !== resolvedHotkey) {
        throw new ServiceError('the balance must be signed by the requested hotkey', 'invalid_argument')
      }
      this.checkSignable(url)
      response = await send(options.signer)
    }
    const record = parseJsonObject(response, url, 'the balance')
    if ('hotkey' in record && record.hotkey !== resolvedHotkey) {
      throw new ServiceError(`the balance at ${url} is ${record.hotkey}'s, not ${resolvedHotkey}'s`)
    }
    return record
  }
}

export interface ServiceInit extends ServiceDocumentInit {
  readonly operations: Record<string, ServiceOperation>
  readonly tags?: Record<string, string>
  readonly skipped?: readonly ServiceSkipped[]
  readonly specUrls?: readonly string[]
}

export class Service extends ServiceDocument {
  readonly operations: Readonly<Record<string, ServiceOperation>>
  readonly tags: Readonly<Record<string, string>>
  readonly skipped: readonly ServiceSkipped[]
  readonly specUrls: readonly string[]

  constructor(init: ServiceInit, crypto: PortableCrypto) {
    super(init, crypto)
    this.operations = Object.freeze({ ...init.operations })
    this.tags = Object.freeze({ ...(init.tags ?? {}) })
    this.skipped = Object.freeze([...(init.skipped ?? [])])
    this.specUrls = Object.freeze([...(init.specUrls ?? [])])
  }

  operation(name: string): ServiceOperation {
    const direct = this.operations[name]
    if (direct) return direct
    for (const op of Object.values(this.operations)) {
      if (op.command === name || op.toolName === name) return op
    }
    const wanted = toKebab(name)
    for (const skip of this.skipped) {
      if (wanted && (wanted === toKebab(`${skip.method} ${skip.path}`) || (skip.id && wanted === toKebab(skip.id)))) {
        throw new ServiceError(`${JSON.stringify(name)} is not offered by ${this.name}: ${skip}`, 'invalid_argument')
      }
    }
    throw new ServiceError(`no operation ${JSON.stringify(name)} at ${this.name}`, 'invalid_argument')
  }

  tool(operation: string): Record<string, any> {
    return this.buildTools([this.operation(operation)])[0]!
  }

  tools(): Record<string, any>[] {
    return this.buildTools(Object.values(this.operations))
  }

  private buildTools(operations: readonly ServiceOperation[]): Record<string, any>[] {
    const budget = { remaining: MAX_TOOL_NODES }
    return operations.map(op => {
      const refs = new Set<string>()
      const properties: Record<string, any> = {}
      for (const item of op.inputs) {
        chargeBudget(budget, 2)
        const copied = copyToolSchema(item.schema, op.spec, refs, budget)
        if (copied && typeof copied === 'object' && item.description && !('description' in copied)) {
          copied.description = plainText(item.description)
        }
        properties[item.name] = copied
      }
      const inputSchema: Record<string, any> = {
        type: 'object',
        additionalProperties: op.bodyInput && !op.bodyInput.binary ? copyToolSchema(op.bodyInput.schema, op.spec, refs, budget) : false,
        properties,
        required: op.inputs.filter(item => item.mustSupply).map(item => item.name),
      }
      const defs: Record<string, any> = {}
      const queue = [...refs]
      const seen = new Set<string>()
      while (queue.length) {
        const ref = queue.pop()!
        if (seen.has(ref)) continue
        seen.add(ref)
        const nestedRefs = new Set<string>()
        const target = jsonPointer(op.spec, ref) ?? {}
        defs[definitionName(ref)] = copyToolSchema(target, op.spec, nestedRefs, budget)
        for (const next of nestedRefs) if (!seen.has(next)) queue.push(next)
      }
      if (Object.keys(defs).length) inputSchema.$defs = defs
      const desc = [op.summary, op.description !== op.summary ? op.description : ''].filter(Boolean).join('\n\n')
      return { name: op.toolName, description: plainText(desc), input_schema: inputSchema }
    })
  }

  async call(operation: string, inputs: Record<string, unknown> = {}, options: ServiceCallOptions = {}): Promise<ServiceResponse> {
    const op = this.operation(operation)
    const hasBody = Object.hasOwn(options, 'body')
    const req = hasBody ? op.prepare(inputs, options.body) : op.prepare(inputs)
    if (op.auth === 'hotkey' && !options.signer) {
      throw new ServiceError(`${op.id} is signed by a hotkey; pass a signer`, 'invalid_argument')
    }
    const headers = { ...req.headers }
    const signed = Boolean(options.signer && op.auth !== 'open')
    if (signed) {
      this.checkSignable(req.url)
      Object.assign(headers, await this.auth.sign(options.signer!, { method: req.method, path: req.target, body: req.body, receiverSs58: this.hotkey }))
    }
    return sendHttp(req.method, req.url, headers, req.body, this.local, MAX_SERVICE_RESPONSE_BYTES, options.timeoutMs ?? SERVICE_TIMEOUT_MS, signed, options.fetch, options.lookup ?? this.defaultLookup)
  }
}

export interface PublishedService {
  readonly netuid: number
  readonly hotkey: string
  readonly url: string
  readonly service: Service | null
  readonly problem: string
  readonly owner: boolean
}

export function createServices(crypto: PortableCrypto) {
  async function loadPublished<T extends ServiceDocument>(
    client: ServiceReadClient,
    netuid: number,
    hotkeySs58: string | undefined,
    fetcher: (netuid: number | undefined, hotkey: string | undefined, url: string, allowPrivate: boolean, owner?: boolean, customFetch?: ServiceFetcher, lookup?: ServiceHostLookup) => Promise<T>,
    options: LoadServiceOptions = {},
  ): Promise<T> {
    const snapshot = await client.at()
    // Never infer permission for private/HTTP on-chain URLs from the RPC node endpoint:
    // on-chain service listings are untrusted regardless of whether the chain node is local.
    const allowPrivate = options.allowPrivateUrls === true
    const published = await snapshot.read('services', { netuid }) as Record<string, { url: string; owner: boolean }>
    let targetHotkey = hotkeySs58
    if (targetHotkey == null) {
      const entries = Object.entries(published)
      if (!entries.length) throw new ServiceError(`netuid ${netuid} has no services`, 'not_found')
      targetHotkey = entries.find(([, entry]) => entry.owner)?.[0]
      if (!targetHotkey) {
        throw new ServiceError(`netuid ${netuid} has no service from its subnet owner; name a validator's hotkey: ${Object.keys(published).sort().join(', ')}`, 'ambiguous')
      }
    }
    const entry = published[targetHotkey]
    if (!entry) throw new ServiceError(`${targetHotkey} has published no service on netuid ${netuid}`, 'not_found')
    return fetcher(netuid, targetHotkey, entry.url, allowPrivate, entry.owner, options.fetch, options.lookup)
  }

  async function fetchDocument(
    netuid: number | undefined,
    hotkey: string | undefined,
    url: string,
    allowPrivate: boolean,
    owner?: boolean,
    customFetch?: ServiceFetcher,
    lookup?: ServiceHostLookup,
  ): Promise<ServiceDocument> {
    const response = await fetchValidated(url, 'the services document', allowPrivate, SERVICE_FETCH_TIMEOUT_MS, MAX_SERVICE_DOCUMENT_BYTES, customFetch, lookup)
    const document = parseJsonObject(response, url, 'the services document')
    const documentUrl = response.url || url
    const publisher = selectPublisher(document, url, netuid, hotkey, crypto)
    const balanceUrl = checkedUrl(gammaBalanceUrl(document, documentUrl), 'the balance', allowPrivate)
    return new ServiceDocument({
      netuid: publisher.netuid,
      hotkey: publisher.hotkey,
      url,
      name: plainText(document.name).slice(0, MAX_SERVICE_NAME_LENGTH) || url.slice(0, MAX_SERVICE_NAME_LENGTH),
      description: plainText(document.description),
      balanceUrl,
      documentUrl,
      document,
      local: allowPrivate,
      owner,
      lookup,
    }, crypto)
  }

  async function fetchService(
    netuid: number | undefined,
    hotkey: string | undefined,
    url: string,
    allowPrivate: boolean,
    owner?: boolean,
    customFetch?: ServiceFetcher,
    lookup?: ServiceHostLookup,
  ): Promise<Service> {
    const doc = await fetchDocument(netuid, hotkey, url, allowPrivate, owner, customFetch, lookup)
    const specUrls = extractSpecUrls(doc.document, doc.documentUrl)
    const operations: Record<string, ServiceOperation> = {}
    const skipped: ServiceSkipped[] = []
    const tags: Record<string, string> = {}
    const loaded: string[] = []
    let remainingBytes = MAX_SERVICE_SPEC_BYTES
    const deadline = Date.now() + SERVICE_TIMEOUT_MS
    let firstFailure: unknown
    for (const rawSpecUrl of specUrls) {
      try {
        if (remainingBytes <= 0) throw new ServiceError('the combined OpenAPI specs are too large', 'limit_exceeded')
        const timeoutMs = deadline - Date.now()
        if (timeoutMs <= 0) throw new ServiceError("timed out reading the service's OpenAPI specs", 'timeout')
        const response = await fetchValidated(rawSpecUrl, 'the OpenAPI spec', allowPrivate, timeoutMs, remainingBytes, customFetch, lookup)
        remainingBytes -= response.content.length
        const effectiveUrl = response.url || rawSpecUrl
        const spec = parseJsonObject(response, effectiveUrl, 'the OpenAPI spec')
        skipped.push(...await parseOperations(spec, effectiveUrl, allowPrivate, operations))
        loaded.push(effectiveUrl)
        if (Array.isArray(spec.tags)) {
          for (const tag of spec.tags) {
            if (tag && typeof tag === 'object' && typeof tag.name === 'string' && !(tag.name in tags)) {
              tags[tag.name] = plainText(tag.description)
            }
          }
        }
      } catch (error) {
        if (specUrls.length === 1) throw error
        firstFailure ??= error
        skipped.push(new ServiceSkipped('', rawSpecUrl.replace(/\s+/g, ' '), '', error instanceof Error ? error.message : String(error)))
      }
    }
    if (!loaded.length) {
      const status = firstFailure instanceof ServiceError ? firstFailure.status : undefined
      const code = firstFailure instanceof ServiceError ? firstFailure.code : 'unusable'
      throw new ServiceError(`none of the specs ${url} names can be read: ${skipped[0]?.reason ?? 'unusable'}`, code, status)
    }
    return new Service({
      netuid: doc.netuid,
      hotkey: doc.hotkey,
      url: doc.url,
      name: doc.name,
      description: doc.description,
      balanceUrl: doc.balanceUrl,
      documentUrl: doc.documentUrl,
      document: doc.document as Record<string, any>,
      local: doc.local,
      owner: doc.owner,
      lookup,
      operations,
      tags,
      skipped,
      specUrls: loaded,
    }, crypto)
  }

  return Object.freeze({
    async load(client: ServiceReadClient, netuid: number, hotkeySs58?: string, options: LoadServiceOptions = {}): Promise<Service> {
      return loadPublished(client, netuid, hotkeySs58, fetchService, options)
    },
    async loadDocument(client: ServiceReadClient, netuid: number, hotkeySs58?: string, options: LoadServiceOptions = {}): Promise<ServiceDocument> {
      return loadPublished(client, netuid, hotkeySs58, fetchDocument, options)
    },
    async loadUrl(url: string, options: LoadServiceUrlOptions = {}): Promise<Service> {
      const allowPrivate = options.allowPrivateUrls === true
      checkedUrl(url, 'the services document', allowPrivate)
      return fetchService(options.netuid, options.hotkeySs58, url, allowPrivate, undefined, options.fetch, options.lookup)
    },
    async discover<T = PublishedService>(client: ServiceReadClient, options: DiscoverServicesOptions<T> = {}): Promise<T[]> {
      const snapshot = await client.at()
      const allowPrivate = options.allowPrivateUrls === true
      let netuids: number[]
      if (options.netuid == null) {
        const rows = await snapshot.queryMap(['SubtensorModule', 'Services'], [])
        netuids = [...new Set(rows.map(([key]) => Number(Array.isArray(key) ? key[0] : key)))].sort((a, b) => a - b)
      } else {
        netuids = [options.netuid]
      }
      const listings = await Promise.all(netuids.map(n => snapshot.read('services', { netuid: n }) as Promise<Record<string, { url: string; owner: boolean }>>))
      const entries = netuids.flatMap((n, i) => Object.entries(listings[i]!).map(([hotkey, entry]) => ({ netuid: n, hotkey, url: entry.url, owner: entry.owner })))
      const concurrency = Math.max(1, options.concurrency ?? 8)
      const results: T[] = new Array(entries.length)
      let cursor = 0
      const workers = Array.from({ length: Math.min(concurrency, entries.length) }, async () => {
        for (;;) {
          const index = cursor++
          if (index >= entries.length) return
          const entry = entries[index]!
          let published: PublishedService
          try {
            const service = await fetchService(entry.netuid, entry.hotkey, entry.url, allowPrivate, entry.owner, options.fetch, options.lookup)
            const problem = Object.keys(service.operations).length ? '' : `offers no operation (${service.skipped.length} not offered)`
            published = { ...entry, service, problem }
          } catch (error) {
            published = { ...entry, service: null, problem: error instanceof Error ? error.message.replace(/\s+/g, ' ').trim() : String(error) }
          }
          results[index] = options.select ? options.select(published) : (published as unknown as T)
        }
      })
      await Promise.all(workers)
      return results
    },
  })
}

function isLocalUrl(rawUrl: string): boolean {
  try {
    const parsed = new URL(rawUrl)
    return isPrivateOrReservedHostname(parsed.hostname)
  } catch {
    return false
  }
}

function parseIpv4Part(part: string): number | null {
  if (!part) return null
  let value: number
  if (/^0[xX][0-9a-fA-F]+$/.test(part)) value = Number.parseInt(part.slice(2), 16)
  else if (/^0[0-7]+$/.test(part)) value = Number.parseInt(part, 8)
  else if (/^(?:0|[1-9]\d*)$/.test(part)) value = Number.parseInt(part, 10)
  else return null
  return Number.isSafeInteger(value) && value >= 0 && value <= 0xffffffff ? value : null
}

function parseIpv4(rawHost: string): [number, number, number, number] | null {
  const host = rawHost.replace(/\.+$/, '')
  if (!host) return null
  const parts = host.split('.')
  if (parts.length < 1 || parts.length > 4) return null
  const nums = parts.map(parseIpv4Part)
  if (nums.some(n => n == null)) return null
  const values = nums as number[]
  for (let i = 0; i < values.length - 1; i += 1) {
    if (values[i]! > 255) return null
  }
  const last = values[values.length - 1]!
  const limit = 256 ** (5 - values.length)
  if (last >= limit) return null
  let ip = last
  for (let i = 0; i < values.length - 1; i += 1) {
    ip += values[i]! * (256 ** (3 - i))
  }
  return [(ip >>> 24) & 255, (ip >>> 16) & 255, (ip >>> 8) & 255, ip & 255]
}

function isPrivateOrReservedIpv4([a, b, c]: [number, number, number, number]): boolean {
  if (a === 0 || a === 10 || a === 127) return true
  if (a === 100 && b >= 64 && b <= 127) return true
  if (a === 169 && b === 254) return true
  if (a === 172 && b >= 16 && b <= 31) return true
  if (a === 192 && b === 0 && (c === 0 || c === 2)) return true
  if (a === 192 && b === 88 && c === 99) return true
  if (a === 192 && b === 168) return true
  if (a === 198 && (b === 18 || b === 19)) return true
  if (a === 198 && b === 51 && c === 100) return true
  if (a === 203 && b === 0 && c === 113) return true
  if (a >= 224) return true
  return false
}

function parseIpv6(rawHost: string): number[] | null {
  const host = rawHost.replace(/^\[|\]$/g, '').split('%')[0]!.toLowerCase()
  if (!host.includes(':')) return null
  const halves = host.split('::')
  if (halves.length > 2) return null
  const parseSide = (side: string): number[] | null => {
    if (!side) return []
    const tokens = side.split(':')
    const out: number[] = []
    for (let i = 0; i < tokens.length; i += 1) {
      const tok = tokens[i]!
      if (tok.includes('.')) {
        if (i !== tokens.length - 1) return null
        const v4 = parseIpv4(tok)
        if (!v4) return null
        out.push((v4[0] << 8) | v4[1], (v4[2] << 8) | v4[3])
      } else {
        if (!/^[0-9a-f]{1,4}$/.test(tok)) return null
        out.push(Number.parseInt(tok, 16))
      }
    }
    return out
  }
  const left = parseSide(halves[0]!)
  const right = halves.length === 2 ? parseSide(halves[1]!) : []
  if (!left || !right) return null
  if (halves.length === 1) return left.length === 8 ? left : null
  const missing = 8 - left.length - right.length
  if (missing < 1) return null
  return [...left, ...new Array<number>(missing).fill(0), ...right]
}

function isPrivateOrReservedIpv6(words: number[]): boolean {
  const [w0, w1, w2, w3, w4, w5, w6, w7] = words as [number, number, number, number, number, number, number, number]
  const allZeroPrefix6 = w0 === 0 && w1 === 0 && w2 === 0 && w3 === 0 && w4 === 0 && w5 === 0
  if (allZeroPrefix6) {
    // :: (unspecified), ::1 (loopback), or IPv4-compatible ::a.b.c.d
    return true
  }
  // IPv4-mapped ::ffff:0:0/96 (both dotted and hex forms)
  if (w0 === 0 && w1 === 0 && w2 === 0 && w3 === 0 && w4 === 0 && w5 === 0xffff) {
    return isPrivateOrReservedIpv4([(w6 >>> 8) & 255, w6 & 255, (w7 >>> 8) & 255, w7 & 255])
  }
  // IPv4-translated ::ffff:0:0:0/96
  if (w0 === 0 && w1 === 0 && w2 === 0 && w3 === 0 && w4 === 0xffff && w5 === 0) return true
  // NAT64 well-known 64:ff9b::/96 and local-use 64:ff9b:1::/48
  if (w0 === 0x0064 && w1 === 0xff9b && ((w2 === 0 && w3 === 0 && w4 === 0 && w5 === 0) || w2 === 1)) return true
  // Discard 100::/64
  if (w0 === 0x0100 && w1 === 0 && w2 === 0 && w3 === 0) return true
  // Teredo 2001:0::/32 and Documentation 2001:db8::/32
  if (w0 === 0x2001 && (w1 === 0 || w1 === 0x0db8)) return true
  // 6to4 2002::/16 — check embedded IPv4
  if (w0 === 0x2002) {
    return isPrivateOrReservedIpv4([(w1 >>> 8) & 255, w1 & 255, (w2 >>> 8) & 255, w2 & 255])
  }
  // Unique local fc00::/7
  if ((w0 & 0xfe00) === 0xfc00) return true
  // Link-local fe80::/10 and deprecated site-local fec0::/10
  if ((w0 & 0xffc0) === 0xfe80 || (w0 & 0xffc0) === 0xfec0) return true
  // Multicast ff00::/8
  if ((w0 & 0xff00) === 0xff00) return true
  return false
}

function isIpLiteral(hostname: string): boolean {
  const host = hostname.replace(/^\[|\]$/g, '').split('%')[0]!.replace(/\.+$/, '').toLowerCase()
  return host.includes(':') || parseIpv4(host) != null
}

function isPrivateOrReservedHostname(hostname: string): boolean {
  const stripped = hostname.replace(/^\[|\]$/g, '').trim().toLowerCase()
  const host = stripped.replace(/\.+$/, '')
  if (!host) return true
  if (host === 'localhost' || host.endsWith('.localhost')) return true
  if (host.endsWith('.local') || host.endsWith('.internal') || host.endsWith('.home.arpa')) return true
  if (host.includes(':')) {
    const v6 = parseIpv6(host)
    return v6 == null || isPrivateOrReservedIpv6(v6)
  }
  const v4 = parseIpv4(host)
  if (v4 != null) return isPrivateOrReservedIpv4(v4)
  if (!host.includes('.')) return true
  return false
}

function checkedUrl(rawUrl: string, what: string, allowPrivate: boolean): string {
  let parsed: URL
  try {
    parsed = new URL(rawUrl)
  } catch {
    throw new ServiceError(`${what} URL ${JSON.stringify(rawUrl)} is invalid`, 'invalid_argument')
  }
  if (parsed.username || parsed.password) throw new ServiceError(`${what} URL must not include credentials`)
  const allowedSchemes = allowPrivate ? ['http:', 'https:'] : ['https:']
  if (!allowedSchemes.includes(parsed.protocol)) {
    throw new ServiceError(`${what} URL ${JSON.stringify(rawUrl)} must use https`)
  }
  if (!parsed.hostname) throw new ServiceError(`${what} URL ${JSON.stringify(rawUrl)} has no host`)
  if (!allowPrivate && isPrivateOrReservedHostname(parsed.hostname)) {
    throw new ServiceError(`${what} URL ${JSON.stringify(rawUrl)} must use a public host`)
  }
  return parsed.toString()
}

async function resolveDnsHost(hostname: string): Promise<readonly string[] | null> {
  const proc = (globalThis as { process?: { versions?: { node?: string }; getBuiltinModule?: (id: string) => any } }).process
  if (!proc?.versions?.node) return null
  try {
    const dnsId = 'node:' + 'dns'
    const dns = typeof proc.getBuiltinModule === 'function' ? proc.getBuiltinModule(dnsId) : await import(dnsId)
    const records = await dns.promises.lookup(hostname, { all: true, verbatim: true }) as Array<{ address: string }>
    return records.map(r => r.address)
  } catch {
    return null
  }
}

async function assertPublicResolvedHost(
  rawUrl: string,
  what: string,
  allowPrivate: boolean,
  customFetch: ServiceFetcher,
  lookup?: ServiceHostLookup,
): Promise<void> {
  if (allowPrivate) return
  const host = new URL(rawUrl).hostname.replace(/^\[|\]$/g, '').replace(/\.+$/, '')
  if (isIpLiteral(host)) return
  let addresses: readonly string[] | null = null
  if (lookup) addresses = await lookup(host)
  else if (customFetch === defaultFetch) addresses = await resolveDnsHost(host)
  if (!addresses) return
  for (const address of addresses) {
    if (isPrivateOrReservedHostname(address)) {
      throw new ServiceError(`${what} URL ${JSON.stringify(rawUrl)} resolves to a non-public host`)
    }
  }
}

async function fetchValidated(
  rawUrl: string,
  what: string,
  allowPrivate: boolean,
  timeoutMs: number,
  maxBytes: number,
  customFetch?: ServiceFetcher,
  lookup?: ServiceHostLookup,
): Promise<ServiceResponse> {
  checkedUrl(rawUrl, what, allowPrivate)
  return sendHttp('GET', rawUrl, { Accept: 'application/json' }, new Uint8Array(), allowPrivate, maxBytes, timeoutMs, false, customFetch, lookup)
}

async function readResponseBytesWithLimit(
  response: Awaited<ReturnType<ServiceFetcher>>,
  url: string,
  maxBytes: number,
  headers: Record<string, string>,
): Promise<Uint8Array> {
  const declared = headers['content-length']
  if (declared != null && /^\d+$/.test(declared.trim()) && Number(declared.trim()) > maxBytes) {
    await response.body?.cancel?.().catch(() => {})
    throw new ServiceError(`response from ${url} exceeds ${maxBytes} bytes`, 'limit_exceeded')
  }
  if (response.body && typeof response.body.getReader === 'function') {
    const reader = response.body.getReader()
    const chunks: Uint8Array[] = []
    let total = 0
    try {
      for (;;) {
        const { done, value } = await reader.read()
        if (done) break
        if (!value || !value.byteLength) continue
        total += value.byteLength
        if (total > maxBytes) {
          await reader.cancel().catch(() => {})
          throw new ServiceError(`response from ${url} exceeds ${maxBytes} bytes`, 'limit_exceeded')
        }
        chunks.push(value)
      }
    } finally {
      reader.releaseLock()
    }
    const out = new Uint8Array(total)
    let offset = 0
    for (const chunk of chunks) {
      out.set(chunk, offset)
      offset += chunk.byteLength
    }
    return out
  }
  const bytes = new Uint8Array(await response.arrayBuffer())
  if (bytes.length > maxBytes) throw new ServiceError(`response from ${url} exceeds ${maxBytes} bytes`, 'limit_exceeded')
  return bytes
}

async function sendHttp(
  method: string,
  rawUrl: string,
  headers: Record<string, string>,
  body: Uint8Array,
  allowPrivate: boolean,
  maxBytes: number,
  timeoutMs: number,
  signed: boolean,
  customFetch: ServiceFetcher = defaultFetch,
  lookup?: ServiceHostLookup,
): Promise<ServiceResponse> {
  let currentUrl = checkedUrl(rawUrl, 'the request', allowPrivate)
  for (let hop = 0; hop <= MAX_REDIRECTS; hop += 1) {
    await assertPublicResolvedHost(currentUrl, 'the request', allowPrivate, customFetch, lookup)
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(new ServiceError(`request to ${currentUrl} timed out`, 'timeout')), timeoutMs)
    try {
      const response = await customFetch(currentUrl, {
        method,
        headers,
        body: body.length && method !== 'GET' && method !== 'HEAD' ? body : undefined,
        signal: controller.signal,
        redirect: signed ? 'error' : 'manual',
      })
      const hdrs = normalizeHeaders(response.headers)
      if (response.status >= 300 && response.status < 400) {
        await response.body?.cancel?.().catch(() => {})
        if (signed) throw new ServiceError(`signed request to ${currentUrl} cannot follow redirects`, 'unreachable')
        const location = hdrs.location
        if (!location || hop >= MAX_REDIRECTS) throw new ServiceError(`too many redirects reading ${currentUrl}`, 'unreachable')
        currentUrl = checkedUrl(new URL(location, currentUrl).toString(), 'the redirect target', allowPrivate)
        continue
      }
      const bytes = await readResponseBytesWithLimit(response, currentUrl, maxBytes, hdrs)
      return new ServiceResponse(response.status, hdrs, bytes, response.url || currentUrl)
    } catch (error) {
      if (error instanceof ServiceError) throw error
      if (controller.signal.aborted && controller.signal.reason instanceof ServiceError) throw controller.signal.reason
      throw new ServiceError(`cannot reach ${currentUrl}: ${error instanceof Error ? error.message : String(error)}`, 'unreachable')
    } finally {
      clearTimeout(timer)
    }
  }
  throw new ServiceError(`too many redirects reading ${rawUrl}`, 'unreachable')
}

const defaultFetch: ServiceFetcher = (url, init) => {
  const bytes = init.body ? new Uint8Array(init.body) : undefined
  return globalThis.fetch(url, {
    method: init.method,
    headers: init.headers,
    body: bytes as any,
    signal: init.signal,
    redirect: init.redirect,
  })
}

function normalizeHeaders(raw: Headers | Record<string, string>): Record<string, string> {
  const out: Record<string, string> = {}
  if (raw instanceof Headers) {
    raw.forEach((value, key) => { out[key.toLowerCase()] = value })
  } else if (raw && typeof raw === 'object') {
    for (const [key, value] of Object.entries(raw)) out[key.toLowerCase()] = String(value)
  }
  return out
}

function parseJsonObject(response: ServiceResponse, url: string, what: string): Record<string, any> {
  if (!response.ok) throw new ServiceError(`${what} at ${url} answered HTTP ${response.status}`, 'http', response.status)
  const parsed = response.json()
  if (parsed == null || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new ServiceError(`${what} at ${url} must be a JSON object`, 'invalid_response')
  }
  return parsed as Record<string, any>
}

function selectPublisher(document: Record<string, any>, url: string, netuid: number | undefined, hotkey: string | undefined, crypto: PortableCrypto): { netuid: number; hotkey: string } {
  const listed = new Map<string, { netuid: number; hotkey: string }>()
  if (Array.isArray(document.publishers)) {
    for (const p of document.publishers) {
      if (!p || typeof p !== 'object') continue
      if (typeof p.netuid !== 'number' || !Number.isInteger(p.netuid) || p.netuid < 0 || p.netuid > 65535) continue
      if (typeof p.hotkey !== 'string' || p.hotkey.length > 48) continue
      try { crypto.publicKeyFromSs58(p.hotkey) } catch { continue }
      if (netuid != null && p.netuid !== netuid) continue
      if (hotkey != null && p.hotkey !== hotkey) continue
      listed.set(`${p.netuid}:${p.hotkey}`, { netuid: p.netuid, hotkey: p.hotkey })
    }
  }
  if (listed.size === 1) return [...listed.values()][0]!
  if (listed.size > 1) {
    const names = [...listed.values()].map(x => `${x.netuid} ${x.hotkey}`).join(', ')
    throw new ServiceError(`the document at ${url} lists ${listed.size} publishers; name one by its netuid and hotkey: ${names}`, 'ambiguous')
  }
  const parts = [netuid != null ? `netuid ${netuid}` : '', hotkey ? `hotkey ${hotkey}` : ''].filter(Boolean).join(' ')
  throw new ServiceError(`the document at ${url} does not list ${parts || 'a publisher'} in publishers`, parts ? 'invalid_argument' : 'unusable')
}

function gammaBalanceUrl(document: Record<string, any>, baseUrl: string): string {
  const payments = Array.isArray(document.payments) ? document.payments : []
  for (const payment of payments) {
    if (payment && typeof payment === 'object' && payment.type === 'gamma' && payment.signature === 'btauth/1') {
      if (typeof payment.balance !== 'string' || !payment.balance) {
        throw new ServiceError(`the gamma payment in ${baseUrl} has no balance url`)
      }
      return new URL(payment.balance, baseUrl).toString()
    }
  }
  throw new ServiceError(`the document at ${baseUrl} has no gamma payment signed with btauth/1`)
}

function extractSpecUrls(document: Record<string, any>, baseUrl: string): string[] {
  const urls = new Set<string>()
  const services = Array.isArray(document.services) ? document.services : []
  for (const service of services) {
    if (!service || typeof service !== 'object') continue
    if (service.type !== 'openapi' && service.type !== 'http') continue
    const spec = typeof service.spec === 'string' ? service.spec : service.type === 'openapi' && typeof service.endpoint === 'string' ? service.endpoint : undefined
    if (spec) {
      urls.add(new URL(spec, baseUrl).toString())
      if (urls.size > MAX_SERVICE_SPECS) throw new ServiceError(`the document at ${baseUrl} names more than ${MAX_SERVICE_SPECS} OpenAPI specs`, 'limit_exceeded')
    }
  }
  if (!urls.size) throw new ServiceError(`the document at ${baseUrl} names no OpenAPI spec`)
  return [...urls]
}

async function parseOperations(spec: Record<string, any>, specUrl: string, local: boolean, operations: Record<string, ServiceOperation>): Promise<ServiceSkipped[]> {
  const rawVersion = typeof spec.openapi === 'number' ? String(spec.openapi) : spec.openapi
  if (typeof rawVersion !== 'string' || !rawVersion.startsWith('3.')) {
    throw new ServiceError(`${specUrl} is not an OpenAPI 3 spec (found ${String(spec.swagger ?? rawVersion ?? 'none')})`)
  }
  const budget = { remaining: RESOLVE_BUDGET }
  checkedUrl(resolveServer(specUrl, spec), 'the API', local)
  const rawSchemes = spec.components?.securitySchemes
  const schemeHeaders: Record<string, string> = {}
  const otherSchemes = new Set<string>()
  if (rawSchemes && typeof rawSchemes === 'object') {
    for (const [name, raw] of Object.entries(rawSchemes)) {
      const scheme = resolveSchema(spec, raw, budget)
      const hdr = btauthHeader(scheme)
      schemeHeaders[name] = hdr
      if (!hdr && typeof scheme?.type === 'string' && FOREIGN_SCHEMES.has(scheme.type)) otherSchemes.add(name)
    }
  }
  const isBtauth = (req: unknown): boolean => {
    if (!req || typeof req !== 'object' || Array.isArray(req)) return false
    const names = Object.keys(req).map(key => schemeHeaders[key] ?? '')
    return names.includes(HTTP_AUTH_HEADERS.signature.toLowerCase()) && names.every(Boolean)
  }
  const isForeign = (req: unknown): boolean => {
    if (!req || typeof req !== 'object' || Array.isArray(req)) return false
    return Object.keys(req).some(key => otherSchemes.has(key))
  }
  const declared = Object.values(schemeHeaders).includes(HTTP_AUTH_HEADERS.signature.toLowerCase())
  const rootSecurity = Array.isArray(spec.security) ? spec.security : undefined
  const commands = new Set<string>(Object.values(operations).flatMap(op => [op.command, op.toolName]))
  const skipped: ServiceSkipped[] = []
  const paths = spec.paths && typeof spec.paths === 'object' ? spec.paths : {}

  for (const [pathKey, ownItem] of Object.entries(paths)) {
    const item = ownItem && typeof ownItem === 'object' && !Array.isArray(ownItem) ? resolveSchema(spec, ownItem, budget) : null
    if (!item || typeof item !== 'object') continue
    const mergedItem = item !== ownItem ? { ...item, ...(ownItem as Record<string, any>) } : item
    for (const method of METHODS) {
      const opObj = mergedItem[method]
      if (!opObj || typeof opObj !== 'object' || Array.isArray(opObj)) continue
      const publishedId = typeof opObj.operationId === 'string' ? opObj.operationId : ''
      const fallbackName = `${method.toUpperCase()} ${pathKey}`
      let opId = publishedId.trim() && toKebab(publishedId) ? publishedId.trim() : fallbackName
      const skip = (reason: string) => { skipped.push(new ServiceSkipped(method.toUpperCase(), pathKey, publishedId, reason)) }
      try {
        if (!pathKey.startsWith('/') || pathKey.includes('?') || pathKey.includes('#')) throw new ServiceError('has a path that does not start with / or holds ? or #')
        const apiUrl = checkedUrl(resolveServer(specUrl, opObj, mergedItem, spec), 'the API', local)
        const rawSec = Array.isArray(opObj.security) ? opObj.security : rootSecurity
        const reqs = rawSec ?? []
        const anonymous = !reqs.length || reqs.some((r: unknown) => r != null && typeof r === 'object' && Object.keys(r).length === 0)
        let auth: 'hotkey' | 'optional' | 'open'
        if (reqs.some(isBtauth)) auth = anonymous ? 'optional' : 'hotkey'
        else if (!declared) {
          if (Array.isArray(opObj.security) && opObj.security.length === 0) auth = 'open'
          else if (reqs.some(isForeign) && reqs.every((r: unknown) => (r != null && typeof r === 'object' && Object.keys(r).length === 0) || isForeign(r))) {
            if (!anonymous) { skip('needs credentials other than btauth/1'); continue }
            auth = 'open'
          } else {
            auth = anonymous && reqs.length > 0 ? 'optional' : 'hotkey'
          }
        } else if (anonymous) auth = 'open'
        else { skip('needs credentials other than btauth/1'); continue }

        const params = [...(Array.isArray(mergedItem.parameters) ? mergedItem.parameters : []), ...(Array.isArray(opObj.parameters) ? opObj.parameters : [])]
        const parsed = extractInputs(spec, params, opObj, budget, pathKey)
        let command = toKebab(opId)
        if (commands.has(command)) {
          opId = fallbackName
          command = toKebab(opId)
          if (commands.has(command)) { skip('has a name another operation goes by'); continue }
        }
        const toolName = await computeToolName(command)
        if (commands.has(toolName)) { skip('has a tool name another operation goes by'); continue }
        commands.add(command)
        commands.add(toolName)
        operations[opId] = new ServiceOperation({
          id: opId,
          operationId: publishedId,
          method: method.toUpperCase(),
          path: pathKey,
          auth,
          summary: plainText(opObj.summary),
          description: plainText(opObj.description),
          inputs: parsed.inputs,
          apiUrl,
          bodyType: parsed.bodyType,
          bodyKind: parsed.bodyKind,
          bodyInput: parsed.bodyInput,
          tags: Array.isArray(opObj.tags) ? opObj.tags.filter((t: unknown): t is string => typeof t === 'string') : [],
          spec,
          toolName,
        })
      } catch (error) {
        skip(error instanceof Error ? error.message : String(error))
      }
    }
  }
  return skipped
}

function btauthHeader(scheme: any): string {
  if (scheme && typeof scheme === 'object' && scheme.type === 'apiKey' && scheme.in === 'header') {
    const name = String(scheme.name ?? '').toLowerCase()
    return BTAUTH_HEADERS.has(name) ? name : ''
  }
  return ''
}

function resolveServer(specUrl: string, ...nodes: any[]): string {
  for (const node of nodes) {
    if (node && typeof node === 'object' && Array.isArray(node.servers) && node.servers.length) {
      const server = node.servers[0]
      if (server && typeof server === 'object' && typeof server.url === 'string') {
        let url = server.url
        if (server.variables && typeof server.variables === 'object') {
          for (const [k, v] of Object.entries<any>(server.variables)) {
            if (v && typeof v === 'object' && typeof v.default === 'string') url = url.replaceAll(`{${k}}`, v.default)
          }
        }
        return new URL(url, specUrl).toString()
      }
    }
  }
  return new URL('/', specUrl).toString()
}

function extractInputs(spec: Record<string, any>, params: any[], opObj: Record<string, any>, budget: { remaining: number }, pathKey: string): {
  inputs: ServiceInput[]
  bodyType: string
  bodyKind: 'json' | 'form' | 'multipart' | 'raw'
  bodyInput?: ServiceInput
} {
  const inputs: ServiceInput[] = []
  const byName = new Map<string, ServiceInput>()
  for (const rawParam of params) {
    const param = resolveSchema(spec, rawParam, budget)
    if (!param || typeof param !== 'object') continue
    const location = param.in
    const name = String(param.name ?? '')
    if (!name) continue
    if (!['path', 'query', 'header'].includes(location)) throw new ServiceError(`uses unsupported parameter in ${location}`)
    if (param.content != null) throw new ServiceError('uses content parameter')
    const defaultStyle = location === 'query' ? 'form' : 'simple'
    if (param.style && param.style !== defaultStyle) throw new ServiceError(`uses unsupported style ${param.style}`)
    if (location === 'path' && !pathKey.includes(`{${name}}`)) continue
    const schema = param.schema && typeof param.schema === 'object' ? param.schema : {}
    const entry = new ServiceInput({
      name,
      location,
      required: location === 'path' || Boolean(param.required),
      description: plainText(param.description),
      schema,
      explode: param.explode ?? (location === 'query'),
    })
    if (!byName.has(name)) {
      byName.set(name, entry)
      inputs.push(entry)
    }
  }
  let bodyType = '', bodyKind: 'json' | 'form' | 'multipart' | 'raw' = 'json', bodyInput: ServiceInput | undefined
  if (opObj.requestBody != null) {
    const reqBody = resolveSchema(spec, opObj.requestBody, budget)
    const content = reqBody?.content
    if (content && typeof content === 'object') {
      const preferred = Object.keys(content).find(k => isJsonMedia(baseMediaType(k)))
        ?? Object.keys(content).find(k => baseMediaType(k) === 'application/x-www-form-urlencoded')
        ?? Object.keys(content).find(k => baseMediaType(k) === 'multipart/form-data')
        ?? Object.keys(content)[0]
      if (preferred) {
        bodyType = preferred
        const media = baseMediaType(preferred)
        bodyKind = isJsonMedia(media) ? 'json' : media === 'application/x-www-form-urlencoded' ? 'form' : media === 'multipart/form-data' ? 'multipart' : 'raw'
        const mediaObj = content[preferred]
        if (mediaObj?.encoding != null) throw new ServiceError('uses multipart field encoding')
        const rawBodySchema = mediaObj?.schema && typeof mediaObj.schema === 'object' ? mediaObj.schema : {}
        const resolvedBodySchema = resolveSchema(spec, rawBodySchema, budget)
        const isBinary = bodyKind === 'raw' || resolvedBodySchema?.format === 'binary'
        bodyInput = new ServiceInput({
          name: 'body',
          location: 'body',
          required: Boolean(reqBody.required),
          description: plainText(reqBody.description),
          schema: rawBodySchema,
          binary: isBinary,
        })
        if (bodyKind !== 'raw' && resolvedBodySchema?.type === 'object' && resolvedBodySchema.properties && typeof resolvedBodySchema.properties === 'object') {
          const reqSet = new Set<string>(Array.isArray(resolvedBodySchema.required) ? resolvedBodySchema.required : [])
          for (const [propName, propSchema] of Object.entries<any>(resolvedBodySchema.properties)) {
            if (byName.has(propName)) continue
            const resolvedProp = resolveSchema(spec, propSchema, budget)
            if (resolvedProp?.readOnly === true) continue
            const fieldInput = new ServiceInput({
              name: propName,
              location: 'field',
              required: Boolean(reqBody.required) && reqSet.has(propName),
              requiredInBody: reqSet.has(propName),
              description: plainText(propSchema?.description ?? resolvedProp?.description),
              schema: propSchema,
              binary: resolvedProp?.format === 'binary' || 'contentMediaType' in (resolvedProp ?? {}),
            })
            byName.set(propName, fieldInput)
            inputs.push(fieldInput)
          }
        } else {
          if (!byName.has(bodyInput.name)) inputs.push(bodyInput)
        }
      }
    }
  }
  return { inputs, bodyType, bodyKind, bodyInput }
}

function resolveSchema(spec: Record<string, any>, node: any, budget: { remaining: number }, depth = 0, seen = new Set<string>()): any {
  chargeBudget(budget, 1)
  if (depth > RESOLVE_DEPTH) return node
  if (!node || typeof node !== 'object' || Array.isArray(node)) return node
  const ref = typeof node.$ref === 'string' ? node.$ref : undefined
  if (ref?.startsWith('#/') && !seen.has(ref)) {
    const target = jsonPointer(spec, ref)
    if (target != null) {
      const nextSeen = new Set(seen)
      nextSeen.add(ref)
      const resolved = resolveSchema(spec, target, budget, depth + 1, nextSeen)
      if (Object.keys(node).length > 1 && resolved && typeof resolved === 'object' && !Array.isArray(resolved)) {
        const overlay = { ...node }
        delete overlay.$ref
        return { ...resolved, ...overlay }
      }
      return resolved
    }
  }
  return node
}

function jsonPointer(spec: Record<string, any>, ref: string): any {
  const parts = ref.slice(2).split('/').map(p => p.replaceAll('~1', '/').replaceAll('~0', '~'))
  let cur: any = spec
  for (const part of parts) {
    if (cur == null || typeof cur !== 'object') return undefined
    cur = cur[part]
  }
  return cur
}

function definitionName(ref: string): string {
  return ref.slice(2).replaceAll('/', '_')
}

function copyToolSchema(node: any, spec: Record<string, any>, refs: Set<string>, budget: { remaining: number }, depth = 0): any {
  chargeBudget(budget, 1)
  if (depth > 128 || node == null) return node
  if (Array.isArray(node)) return node.map(item => copyToolSchema(item, spec, refs, budget, depth + 1))
  if (typeof node !== 'object') return node
  const out: Record<string, any> = {}
  for (const [k, v] of Object.entries(node)) {
    if (['$schema', '$id', '$anchor', '$dynamicAnchor', '$dynamicRef', '$recursiveAnchor', '$recursiveRef'].includes(k)) continue
    if (k === '$ref' && typeof v === 'string' && v.startsWith('#/')) {
      refs.add(v)
      out.$ref = `#/$defs/${definitionName(v)}`
      continue
    }
    if (k === 'format' && v === 'binary') { out.contentEncoding = 'base64'; continue }
    out[k] = k === 'description' || k === 'title' ? plainText(v) : copyToolSchema(v, spec, refs, budget, depth + 1)
  }
  if (node.nullable === true) {
    delete out.nullable
    if (typeof out.type === 'string') out.type = [out.type, 'null']
  }
  return out
}

function chargeBudget(budget: { remaining: number }, cost: number): void {
  budget.remaining -= cost
  if (budget.remaining < 0) throw new ServiceError('specification exceeds size budget', 'limit_exceeded')
}

async function computeToolName(command: string): Promise<string> {
  if (command.length <= 64) return command
  const digest = new Uint8Array(await globalThis.crypto.subtle.digest('SHA-256', encoder.encode(command)))
  const hex = bytesHex(digest).replace(/^0x/, '').slice(0, 8)
  return `${command.slice(0, 55).replace(/-+$/, '')}-${hex}`
}

function fitsSchema(schema: any, value: unknown, depth = 0): boolean {
  if (depth > 32 || !schema || typeof schema !== 'object') return true
  if (Array.isArray(schema.enum) && !schema.enum.some((e: unknown) => e === value)) return false
  if ('const' in schema && schema.const !== value) return false
  if (Array.isArray(schema.anyOf) && !schema.anyOf.some((s: any) => fitsSchema(s, value, depth + 1))) return false
  if (Array.isArray(schema.oneOf) && schema.oneOf.filter((s: any) => fitsSchema(s, value, depth + 1)).length !== 1) return false
  if (Array.isArray(schema.allOf) && !schema.allOf.every((s: any) => fitsSchema(s, value, depth + 1))) return false
  if (value === null) return isNullable(schema)
  const types = schemaTypes(schema)
  if (!types.size) return true
  if (typeof value === 'boolean') return types.has('boolean')
  if (typeof value === 'number') return Number.isFinite(value) && (types.has('number') || (Number.isInteger(value) && types.has('integer')))
  if (typeof value === 'bigint') return types.has('integer') || types.has('number')
  if (typeof value === 'string') return types.has('string')
  if (Array.isArray(value)) return types.has('array') && (!schema.items || value.every(v => fitsSchema(schema.items, v, depth + 1)))
  if (typeof value === 'object') return types.has('object')
  return false
}

function schemaTypes(schema: any): Set<string> {
  const out = new Set<string>()
  if (typeof schema?.type === 'string') out.add(schema.type)
  else if (Array.isArray(schema?.type)) for (const t of schema.type) if (typeof t === 'string') out.add(t)
  return out
}

function isNullable(schema: any): boolean {
  return schema?.nullable === true || schemaTypes(schema).has('null') || (Array.isArray(schema?.anyOf) && schema.anyOf.some(isNullable))
}

function placeholder(schema: any): string {
  const types = [...schemaTypes(schema)]
  return types.length ? types.join('|').toUpperCase() : 'VALUE'
}

function textValue(value: unknown): string {
  if (typeof value === 'boolean') return value ? 'true' : 'false'
  if (value == null) return ''
  return String(value)
}

function formatSimple(item: ServiceInput, value: unknown, toText: (v: unknown) => string): string {
  if (Array.isArray(value)) return value.map(toText).join(',')
  if (value && typeof value === 'object' && !(value instanceof Uint8Array)) {
    const entries = Object.entries(value)
    return item.explode ? entries.map(([k, v]) => `${k}=${toText(v)}`).join(',') : entries.map(([k, v]) => `${k},${toText(v)}`).join(',')
  }
  return toText(value)
}

function encodeQueryPairs(name: string, explode: boolean, value: unknown): string[] {
  if (Array.isArray(value)) {
    return explode ? value.map(v => `${encodeURIComponent(name)}=${encodeURIComponent(textValue(v))}`) : [`${encodeURIComponent(name)}=${value.map(v => encodeURIComponent(textValue(v))).join(',')}`]
  }
  if (value && typeof value === 'object' && !(value instanceof Uint8Array)) {
    return Object.entries(value).map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(textValue(v))}`)
  }
  return [`${encodeURIComponent(name)}=${encodeURIComponent(textValue(value))}`]
}

function escapeMultipartParam(text: string): string {
  return text.replace(/\r/g, '%0D').replace(/\n/g, '%0A').replace(/"/g, '%22')
}

function concatUint8Arrays(parts: readonly Uint8Array[]): Uint8Array {
  let total = 0
  for (const part of parts) total += part.byteLength
  const out = new Uint8Array(total)
  let offset = 0
  for (const part of parts) {
    out.set(part, offset)
    offset += part.byteLength
  }
  return out
}

function randomMultipartBoundary(): string {
  const bytes = new Uint8Array(16)
  globalThis.crypto.getRandomValues(bytes)
  return `----bittensor-${bytesHex(bytes).replace(/^0x/, '')}`
}

function encodeMultipartBody(op: ServiceOperation, value: unknown): { bytes: Uint8Array; contentType: string } {
  if (value == null || typeof value !== 'object' || Array.isArray(value)) {
    throw new ServiceError(`${op.id} multipart body must be an object`, 'invalid_argument')
  }
  const binaryFields = new Set(op.inputs.filter(i => i.binary).map(i => i.name))
  const boundary = randomMultipartBoundary()
  const chunks: Uint8Array[] = []
  const appendPart = (name: string, item: unknown): void => {
    const safeName = escapeMultipartParam(name)
    if (item instanceof Uint8Array) {
      chunks.push(encoder.encode(`--${boundary}\r\nContent-Disposition: form-data; name="${safeName}"; filename="${safeName}"\r\nContent-Type: application/octet-stream\r\n\r\n`))
      chunks.push(item)
      chunks.push(encoder.encode('\r\n'))
      return
    }
    if (item && typeof item === 'object' && ('data' in item) && ((item as any).data instanceof Uint8Array || typeof (item as any).data === 'string')) {
      const partObj = item as { data: Uint8Array | string; filename?: string; contentType?: string }
      const rawBytes = partObj.data instanceof Uint8Array ? partObj.data : encoder.encode(partObj.data)
      const filename = partObj.filename != null ? `; filename="${escapeMultipartParam(String(partObj.filename))}"` : binaryFields.has(name) ? `; filename="${safeName}"` : ''
      const contentType = partObj.contentType && headerSafe(partObj.contentType)
        ? partObj.contentType
        : partObj.data instanceof Uint8Array || binaryFields.has(name)
          ? 'application/octet-stream'
          : 'text/plain; charset=utf-8'
      chunks.push(encoder.encode(`--${boundary}\r\nContent-Disposition: form-data; name="${safeName}"${filename}\r\nContent-Type: ${contentType}\r\n\r\n`))
      chunks.push(rawBytes)
      chunks.push(encoder.encode('\r\n'))
      return
    }
    if (item && typeof item === 'object') {
      chunks.push(encoder.encode(`--${boundary}\r\nContent-Disposition: form-data; name="${safeName}"\r\nContent-Type: application/json\r\n\r\n${JSON.stringify(item)}\r\n`))
      return
    }
    const text = textValue(item)
    if (binaryFields.has(name)) {
      chunks.push(encoder.encode(`--${boundary}\r\nContent-Disposition: form-data; name="${safeName}"; filename="${safeName}"\r\nContent-Type: application/octet-stream\r\n\r\n${text}\r\n`))
      return
    }
    chunks.push(encoder.encode(`--${boundary}\r\nContent-Disposition: form-data; name="${safeName}"\r\n\r\n${text}\r\n`))
  }
  for (const [k, v] of Object.entries(value)) {
    if (v === undefined) continue
    if (Array.isArray(v)) {
      for (const element of v) if (element !== undefined) appendPart(k, element)
    } else {
      appendPart(k, v)
    }
  }
  chunks.push(encoder.encode(`--${boundary}--\r\n`))
  return { bytes: concatUint8Arrays(chunks), contentType: `multipart/form-data; boundary=${boundary}` }
}

function encodeRequestBody(op: ServiceOperation, value: unknown): { bytes: Uint8Array; contentType: string } {
  if (op.bodyKind === 'raw') {
    if (value instanceof Uint8Array) return { bytes: value, contentType: op.bodyType || 'application/octet-stream' }
    return { bytes: encoder.encode(String(value ?? '')), contentType: op.bodyType || 'text/plain; charset=utf-8' }
  }
  if (op.bodyKind === 'form') {
    const params = new URLSearchParams()
    if (value && typeof value === 'object') {
      for (const [k, v] of Object.entries(value)) if (v !== undefined) params.append(k, textValue(v))
    }
    return { bytes: encoder.encode(params.toString()), contentType: 'application/x-www-form-urlencoded' }
  }
  if (op.bodyKind === 'multipart') {
    return encodeMultipartBody(op, value)
  }
  return { bytes: encoder.encode(JSON.stringify(value)), contentType: op.bodyType || 'application/json' }
}

function sendableHeader(name: string): boolean {
  const lower = name.toLowerCase()
  return !['accept', 'authorization', 'content-type', 'content-length', 'host'].includes(lower) && !BTAUTH_HEADERS.has(lower)
}

function headerSafe(text: string): boolean {
  return !/[\r\n\0]/.test(text)
}

function baseMediaType(raw: string): string {
  return raw.split(';')[0]?.trim().toLowerCase() ?? ''
}

function isJsonMedia(media: string): boolean {
  return media === 'application/json' || media.endsWith('+json')
}

function plainText(value: unknown): string {
  return typeof value === 'string' ? value.replace(/\s+/g, ' ').trim() : ''
}

function toKebab(raw: string): string {
  return raw
    .trim()
    .replace(/([a-z0-9])([A-Z])/g, '$1-$2')
    .replace(/[^a-zA-Z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .toLowerCase()
}
