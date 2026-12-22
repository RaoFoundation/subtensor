/**
 * In-memory (and localStorage) state for the mock backend. Survives a reload when the
 * scenario is `reload-mid-order` or when the user has an active tracked order.
 */

import type {Address, RailsConfig} from '../../config';
import type {OrderStatus} from '../client';
import type {MockScenarioId} from './scenarios';
import {scenarioById} from './scenarios';

const STORAGE_KEY = 'rails-mock-v1';
const HISTORY_KEY = 'rails-order-history-v1';

export type PipelineStep =
  | 'baseTx'
  | 'confirmations'
  | 'messageId'
  | 'signerQuorum'
  | 'hubSettlement'
  | 'returnMessage'
  | 'payoutTx';

export type StepState = 'waiting' | 'active' | 'done' | 'failed' | 'skipped';

export type ExplorerLink = {
  hash: string;
  url: string | null;
  label: string;
};

export type MockOrderRecord = {
  nonce: string;
  hash: string;
  block: number;
  messageId: `0x${string}`;
  account: Address;
  startedAt: number;
  finishedAt: number | null;
  status: OrderStatus;
  amountOut: bigint | null;
  amountOutRaw: string | null;
  stays: string | null;
  payLabel: string;
  receiveLabel: string;
  steps: Record<PipelineStep, StepState>;
  proofs: {
    baseTx: ExplorerLink | null;
    messageId: `0x${string}` | null;
    signerQuorum: {collected: number; threshold: number; stuck: boolean};
    hubSettlement: {status: OrderStatus; detail: string} | null;
    returnMessage: ExplorerLink | null;
    payoutTx: ExplorerLink | null;
  };
  supportId: string;
  /** The canonical token the order buys, for the wallet to watch. */
  receiveToken?: {address: string; symbol: string};
};

export type MockBalances = {
  usdc: bigint;
  ethWei: bigint;
  tokens: Record<string, bigint>;
  credits: Record<string, bigint>;
  tusd: Record<string, bigint>;
  owed: bigint;
  allowance: bigint;
};

export type MockCaps = {
  escrowUsedUsd: number;
  escrowCapUsd: number;
  hourlyUsedUsd: number;
  hourlyCapUsd: number;
  messageCapUsd: number;
  minDepositUsd: number;
  paused: boolean;
  orderSlots: number;
};

export type MockWalletPhase =
  | 'disconnected'
  | 'connecting'
  | 'connected'
  | 'wrong-network'
  | 'rejected';

export type MockState = {
  scenarioId: MockScenarioId;
  account: Address | null;
  walletPhase: MockWalletPhase;
  chainId: number;
  rpcHealth: 'ok' | 'down' | 'recovering';
  rpcDownUntil: number;
  balances: MockBalances;
  caps: MockCaps;
  activeOrder: MockOrderRecord | null;
  history: MockOrderRecord[];
  nextNonce: number;
};

const USDC = BigInt(1000000); // 1 USDC in 6 decimals
const ETH = BigInt(10) ** BigInt(18);

function defaultBalances(scenarioId: MockScenarioId): MockBalances {
  const rich = {
    usdc: BigInt(250) * USDC,
    ethWei: ETH / BigInt(10), // 0.1 ETH
    tokens: {} as Record<string, bigint>,
    credits: {} as Record<string, bigint>,
    tusd: {} as Record<string, bigint>,
    owed: BigInt(0),
    allowance: BigInt(0),
  };
  if (scenarioId === 'insufficient-usdc') {
    return {...rich, usdc: USDC / BigInt(2)}; // $0.50
  }
  if (scenarioId === 'insufficient-gas') {
    return {...rich, ethWei: ETH / BigInt(100000)}; // dust
  }
  return rich;
}

function defaultCaps(config: RailsConfig, scenarioId: MockScenarioId): MockCaps {
  const base = {
    escrowUsedUsd: 12,
    escrowCapUsd: config.caps.escrow,
    hourlyUsedUsd: 8,
    hourlyCapUsd: config.caps.hourly,
    messageCapUsd: config.caps.message,
    minDepositUsd: config.caps.minDeposit,
    paused: false,
    orderSlots: 12,
  };
  if (scenarioId === 'cap-exceeded-before-send') {
    // Per-message room is tiny so any normal amount fails pre-flight.
    return {...base, messageCapUsd: 1, hourlyUsedUsd: 49, hourlyCapUsd: 50};
  }
  return base;
}

export function createInitialState(
  config: RailsConfig,
  scenarioId: MockScenarioId,
): MockState {
  return {
    scenarioId,
    account: null,
    walletPhase: 'disconnected',
    chainId: config.spoke.chainId,
    rpcHealth: scenarioId === 'rpc-down-recovering' ? 'down' : 'ok',
    rpcDownUntil: scenarioId === 'rpc-down-recovering' ? Date.now() + 4_000 : 0,
    balances: defaultBalances(scenarioId),
    caps: defaultCaps(config, scenarioId),
    activeOrder: null,
    history: loadHistory(),
    nextNonce: 1,
  };
}

export function applyScenario(
  state: MockState,
  config: RailsConfig,
  scenarioId: MockScenarioId,
): MockState {
  const next = createInitialState(config, scenarioId);
  // Keep history across scenario switches; reset wallet and live order.
  next.history = state.history;
  next.nextNonce = state.nextNonce;
  if (scenarioId === 'reload-mid-order') {
    const mid = fabricateMidOrder(config, next.nextNonce);
    next.activeOrder = mid;
    next.account = mid.account;
    next.walletPhase = 'connected';
    next.nextNonce = Number(mid.nonce) + 1;
    persistActive(mid);
  } else {
    clearActive();
  }
  return next;
}

function fabricateMidOrder(config: RailsConfig, nonce: number): MockOrderRecord {
  const hash = `0xmock${nonce.toString(16).padStart(60, '0')}` as `0x${string}`;
  const messageId = `0xmsg${nonce.toString(16).padStart(60, 'a')}` as `0x${string}`;
  const account = '0xMockUser00000000000000000000000000000001' as Address;
  const explorer = config.spoke.explorer;
  return {
    nonce: String(nonce),
    hash,
    block: 10_000_000 + nonce,
    messageId,
    account,
    startedAt: Date.now() - 15_000,
    finishedAt: null,
    status: 'pending',
    amountOut: null,
    amountOutRaw: null,
    stays: null,
    payLabel: '2.00 USDC',
    receiveLabel: 'about 0.15 TEST-CHUTES',
    steps: {
      baseTx: 'done',
      confirmations: 'done',
      messageId: 'done',
      signerQuorum: 'active',
      hubSettlement: 'waiting',
      returnMessage: 'waiting',
      payoutTx: 'waiting',
    },
    proofs: {
      baseTx: {
        hash,
        url: explorer ? `${explorer}/tx/${hash}` : null,
        label: 'Base deposit',
      },
      messageId,
      signerQuorum: {collected: 2, threshold: config.signers.threshold, stuck: false},
      hubSettlement: null,
      returnMessage: null,
      payoutTx: null,
    },
    supportId: `mock-${nonce}-${Date.now().toString(36)}`,
  };
}

type Persisted = {
  active: Omit<MockOrderRecord, 'amountOut'> & {amountOutRaw: string | null};
};

function loadHistory(): MockOrderRecord[] {
  if (typeof window === 'undefined') return [];
  try {
    const raw = localStorage.getItem(HISTORY_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as MockOrderRecord[];
    return parsed.map(reviveOrder);
  } catch {
    return [];
  }
}

export function saveHistory(history: MockOrderRecord[]) {
  if (typeof window === 'undefined') return;
  const slim = history.slice(0, 40).map(serializeOrder);
  localStorage.setItem(HISTORY_KEY, JSON.stringify(slim));
}

export function persistActive(order: MockOrderRecord | null) {
  if (typeof window === 'undefined') return;
  if (!order) {
    localStorage.removeItem(STORAGE_KEY);
    return;
  }
  const payload: Persisted = {active: serializeOrder(order)};
  localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
}

export function loadActive(): MockOrderRecord | null {
  if (typeof window === 'undefined') return null;
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Persisted;
    return reviveOrder(parsed.active as MockOrderRecord);
  } catch {
    return null;
  }
}

export function clearActive() {
  if (typeof window === 'undefined') return;
  localStorage.removeItem(STORAGE_KEY);
}

function serializeOrder(order: MockOrderRecord) {
  return {
    ...order,
    amountOutRaw: order.amountOut !== null ? order.amountOut.toString() : null,
    amountOut: undefined,
  };
}

function reviveOrder(order: MockOrderRecord): MockOrderRecord {
  return {
    ...order,
    amountOut: order.amountOutRaw ? BigInt(order.amountOutRaw) : null,
  };
}

/** Resolve scenario from the URL on first paint. */
export function scenarioFromSearch(search: string | null): MockScenarioId {
  if (!search) return 'happy-alpha';
  const params = new URLSearchParams(search.startsWith('?') ? search : `?${search}`);
  return scenarioById(params.get('scenario')).id;
}
