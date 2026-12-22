/**
 * Persisted order history. Mock mode writes rich records; live mode stores nonce and
 * tx hash per account and rebuilds status from chain events when possible.
 */

import type {Address} from '../config';
import type {OrderStatus} from './client';

const KEY = 'rails-live-history-v1';

export type StoredOrder = {
  nonce: string;
  hash: string;
  block: number;
  account: Address;
  startedAt: number;
  finishedAt: number | null;
  status: OrderStatus;
  amountOut: string | null;
  stays: string | null;
  payLabel: string;
  receiveLabel: string;
  messageId?: string | null;
  supportId: string;
  /** The canonical token the order buys, for the wallet to watch. */
  receiveToken?: WatchedToken;
};

/** An ERC-20 of the bridge that a wallet can be asked to show (EIP-747). */
export type WatchedToken = {address: string; symbol: string};

export function loadOrders(account: string | null): StoredOrder[] {
  if (typeof window === 'undefined' || !account) return [];
  try {
    const raw = localStorage.getItem(KEY);
    if (!raw) return [];
    const all = JSON.parse(raw) as StoredOrder[];
    return all.filter((o) => o.account.toLowerCase() === account.toLowerCase());
  } catch {
    return [];
  }
}

export function saveOrder(order: StoredOrder) {
  if (typeof window === 'undefined') return;
  try {
    const raw = localStorage.getItem(KEY);
    const all = (raw ? (JSON.parse(raw) as StoredOrder[]) : []).filter(
      (o) => !(o.account === order.account && o.nonce === order.nonce),
    );
    all.unshift(order);
    localStorage.setItem(KEY, JSON.stringify(all.slice(0, 50)));
  } catch {
    // Quota or private mode: ignore.
  }
}

export function updateOrder(
  account: string,
  nonce: string,
  patch: Partial<StoredOrder>,
) {
  if (typeof window === 'undefined') return;
  try {
    const raw = localStorage.getItem(KEY);
    if (!raw) return;
    const all = JSON.parse(raw) as StoredOrder[];
    const next = all.map((o) =>
      o.account.toLowerCase() === account.toLowerCase() && o.nonce === nonce
        ? {...o, ...patch}
        : o,
    );
    localStorage.setItem(KEY, JSON.stringify(next));
  } catch {
    // ignore
  }
}
