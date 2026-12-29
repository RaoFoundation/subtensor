/**
 * The hub's JSON-RPC endpoint, for reads. The endpoint is HTTP or a WebSocket: a page
 * that is served over TLS reaches a node only through a `wss://` proxy in front of it.
 */

import {JsonRpcProvider, type AddressLike} from 'ethers';

type Call = {to?: AddressLike | null; data?: string | null};

/**
 * What the page asks the hub: a contract call, or a method of the node. A contract of
 * ethers reads through it (`provider` is what ethers asks a runner for).
 */
export type Hub = {
  provider: null;
  call: (transaction: Call) => Promise<string>;
  send: (method: string, params: unknown[]) => Promise<unknown>;
};

type Waiting = {resolve: (value: unknown) => void; reject: (reason: Error) => void};

/** How long a request waits for its answer. */
const TIMEOUT_MS = 20_000;

/**
 * A WebSocket to the hub. It opens when a request needs it, and again after it closed:
 * a proxy closes a quiet socket, and the page stays open for a long time.
 */
class SocketHub implements Hub {
  readonly provider = null;
  private socket: WebSocket | null = null;
  private opening: Promise<WebSocket> | null = null;
  private waiting = new Map<number, Waiting>();
  private nextId = 1;

  constructor(private readonly url: string) {}

  private open(): Promise<WebSocket> {
    if (this.socket && this.socket.readyState === WebSocket.OPEN) {
      return Promise.resolve(this.socket);
    }
    if (this.opening) return this.opening;
    this.opening = new Promise<WebSocket>((resolve, reject) => {
      const socket = new WebSocket(this.url);
      const closed = () => {
        if (this.socket === socket) this.socket = null;
        this.opening = null;
        const lost = new Error('The connection to Bittensor closed.');
        for (const request of this.waiting.values()) request.reject(lost);
        this.waiting.clear();
        reject(lost);
      };
      socket.onopen = () => {
        this.socket = socket;
        this.opening = null;
        resolve(socket);
      };
      socket.onclose = closed;
      socket.onerror = closed;
      socket.onmessage = (event) => {
        const answer = JSON.parse(String(event.data)) as {
          id?: number;
          result?: unknown;
          error?: {message?: string};
        };
        const request = answer.id === undefined ? undefined : this.waiting.get(answer.id);
        if (!request || answer.id === undefined) return;
        this.waiting.delete(answer.id);
        if (answer.error) request.reject(new Error(answer.error.message ?? 'The hub refused.'));
        else request.resolve(answer.result);
      };
    });
    return this.opening;
  }

  async send(method: string, params: unknown[]): Promise<unknown> {
    const socket = await this.open();
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.waiting.delete(id);
        reject(new Error('Bittensor did not answer in time.'));
      }, TIMEOUT_MS);
      this.waiting.set(id, {
        resolve: (value) => {
          clearTimeout(timer);
          resolve(value);
        },
        reject: (reason) => {
          clearTimeout(timer);
          reject(reason);
        },
      });
      socket.send(JSON.stringify({jsonrpc: '2.0', id, method, params}));
    });
  }

  async call(transaction: Call): Promise<string> {
    const request = {to: transaction.to, data: transaction.data};
    return (await this.send('eth_call', [request, 'latest'])) as string;
  }
}

export function openHub(url: string): Hub {
  if (/^wss?:/.test(url)) return new SocketHub(url);
  const provider = new JsonRpcProvider(url, undefined, {staticNetwork: true});
  return {
    provider: null,
    call: (transaction) => provider.call({to: transaction.to, data: transaction.data}),
    send: (method, params) => provider.send(method, params),
  };
}
