/**
 * Fully mocked rails backend. Mirrors the high-level client API the page uses, with
 * realistic timings and scripted failures driven by the active scenario.
 */

import type {RailsConfig} from '../../config';
import type {Answer, DepositBounds, Holding, Quote, Sent, Token} from '../client';
import type {Source, Target} from '../orders';
import {STABLE_DECIMALS, STABLE_SCALE, ZERO} from '../units';
import {scenarioTimings, type MockScenarioId} from './scenarios';
import {
  applyScenario,
  clearActive,
  createInitialState,
  persistActive,
  saveHistory,
  type MockCaps,
  type MockOrderRecord,
  type MockState,
  type PipelineStep,
} from './store';

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

const MOCK_ACCOUNT = '0xMockUser00000000000000000000000000000001' as const;

const TOKENS: Token[] = [
  {
    kind: 'tao',
    netuid: 0,
    address: '0xTao0000000000000000000000000000000000001',
    symbol: 'TEST-TAO',
    name: 'TEST unofficial Bittensor',
  },
  {
    kind: 'alpha',
    netuid: 64,
    address: '0xAlpha640000000000000000000000000000000001',
    symbol: 'TEST-CHUTES',
    name: 'TEST unofficial Chutes',
  },
  {
    kind: 'alpha',
    netuid: 51,
    address: '0xAlpha510000000000000000000000000000000001',
    symbol: 'TEST-LIUM',
    name: 'TEST unofficial Lium',
  },
  {
    kind: 'basket',
    netuid: 1,
    address: '0xBasket10000000000000000000000000000000001',
    symbol: 'TEST-BETA',
    name: 'TEST unofficial Bittensor Validator Basket',
  },
];

export type MockBackend = {
  config: RailsConfig;
  getState: () => MockState;
  setScenario: (id: MockScenarioId) => void;
  subscribe: (listener: () => void) => () => void;
  connectWallet: () => Promise<string>;
  rejectConnect: () => Promise<never>;
  setWrongNetwork: () => void;
  switchToSpoke: () => void;
  disconnect: () => void;
  ensureRpc: () => Promise<void>;
  loadTokens: () => Promise<Token[]>;
  stableBalance: (account: string) => Promise<bigint>;
  ethBalance: (account: string) => Promise<bigint>;
  loadHolding: (token: Token, account: string) => Promise<Holding>;
  tusdBalance: (account: string) => Promise<bigint>;
  creditsOf: (netuid: number, service: string, account: string) => Promise<bigint>;
  depositBounds: (target: Target) => Promise<DepositBounds>;
  loadCaps: () => Promise<MockCaps>;
  quote: (source: Source, amount: bigint, target: Target) => Promise<Quote>;
  approve: (amount: bigint) => Promise<boolean>;
  deposit: (
    amount: bigint,
    target: Target,
    minOut: bigint,
    meta: {payLabel: string; receiveLabel: string; stays: string | null},
  ) => Promise<Sent>;
  sell: (
    token: Token,
    amount: bigint,
    target: Target,
    minOut: bigint,
    meta: {payLabel: string; receiveLabel: string; stays: string | null},
  ) => Promise<Sent>;
  orderStatus: (nonce: bigint) => Promise<{status: Sent extends never ? never : import('../client').OrderStatus; amountOut: bigint}>;
  findAnswer: (nonce: bigint) => Promise<Answer | null>;
  getActiveOrder: () => MockOrderRecord | null;
  getHistory: () => MockOrderRecord[];
  clearActiveOrder: () => void;
  tickOrder: () => void;
  faucet: (amount: bigint) => Promise<void>;
  claim: () => Promise<void>;
  stableOwed: () => Promise<bigint>;
};

export function createMockBackend(
  config: RailsConfig,
  initialScenario: MockScenarioId,
): MockBackend {
  let state = createInitialState(config, initialScenario);
  const listeners = new Set<() => void>();

  const emit = () => {
    for (const listener of listeners) listener();
  };

  const setState = (next: MockState | ((prev: MockState) => MockState)) => {
    state = typeof next === 'function' ? next(state) : next;
    if (state.activeOrder) persistActive(state.activeOrder);
    saveHistory(state.history);
    emit();
  };

  const requireAccount = () => {
    if (!state.account || state.walletPhase !== 'connected') {
      throw Object.assign(new Error('Connect a wallet first.'), {code: 'NO_WALLET'});
    }
    if (state.chainId !== config.spoke.chainId) {
      throw Object.assign(new Error('Wrong network.'), {code: 'WRONG_NETWORK'});
    }
    return state.account;
  };

  const ensureRpc = async () => {
    if (state.rpcHealth === 'down') {
      if (Date.now() >= state.rpcDownUntil) {
        setState({...state, rpcHealth: 'recovering'});
        await sleep(800);
        setState({...state, rpcHealth: 'ok'});
        return;
      }
      throw Object.assign(new Error('RPC unavailable'), {code: 'RPC_DOWN'});
    }
    if (state.rpcHealth === 'recovering') {
      await sleep(400);
      setState({...state, rpcHealth: 'ok'});
    }
  };

  const startOrder = async (
    amountWallet: bigint,
    meta: {payLabel: string; receiveLabel: string; stays: string | null},
    amountOut: bigint,
  ): Promise<Sent> => {
    const account = requireAccount();
    const scenario = state.scenarioId;
    const timings = scenarioTimings(scenario);

    if (scenario === 'reject-signature') {
      await sleep(400);
      throw Object.assign(new Error('User rejected the request'), {code: 4001});
    }
    if (scenario === 'insufficient-gas' || state.balances.ethWei < BigInt(10) ** BigInt(14)) {
      throw Object.assign(new Error('insufficient funds for gas'), {
        code: 'INSUFFICIENT_FUNDS',
      });
    }
    if (scenario === 'insufficient-usdc' || state.balances.usdc < amountWallet) {
      throw Object.assign(new Error('insufficient USDC'), {code: 'INSUFFICIENT_USDC'});
    }

    // Cap pre-check is also done in the UI; defend here too.
    const amountUsd = Number(amountWallet) / 10 ** STABLE_DECIMALS;
    if (amountUsd > state.caps.messageCapUsd || state.caps.orderSlots === 0) {
      throw Object.assign(new Error('DepositLimit'), {code: 'CAP', reason: 'DepositLimit'});
    }

    await sleep(timings.approveMs);
    setState({
      ...state,
      balances: {
        ...state.balances,
        allowance: amountWallet,
        usdc: state.balances.usdc - amountWallet,
        ethWei: state.balances.ethWei - BigInt(10) ** BigInt(14),
      },
    });
    await sleep(timings.depositMs);

    const nonce = state.nextNonce;
    const hash = `0xdead${nonce.toString(16).padStart(60, '0')}`;
    const messageId = `0xbeef${nonce.toString(16).padStart(60, 'b')}` as `0x${string}`;
    const explorer = config.spoke.explorer;
    const order: MockOrderRecord = {
      nonce: String(nonce),
      hash,
      block: 12_345_000 + nonce,
      messageId,
      account,
      startedAt: Date.now(),
      finishedAt: null,
      status: 'pending',
      amountOut: amountOut,
      amountOutRaw: amountOut.toString(),
      stays: meta.stays,
      payLabel: meta.payLabel,
      receiveLabel: meta.receiveLabel,
      steps: {
        baseTx: 'done',
        confirmations: 'active',
        messageId: 'waiting',
        signerQuorum: 'waiting',
        hubSettlement: 'waiting',
        returnMessage: 'waiting',
        payoutTx: meta.stays ? 'skipped' : 'waiting',
      },
      proofs: {
        baseTx: {
          hash,
          url: explorer ? `${explorer}/tx/${hash}` : null,
          label: 'Deposit on Base',
        },
        messageId: null,
        signerQuorum: {
          collected: 0,
          threshold: config.signers.threshold,
          stuck: false,
        },
        hubSettlement: null,
        returnMessage: null,
        payoutTx: null,
      },
      supportId: `mock-${nonce}-${Date.now().toString(36)}`,
    };

    setState({
      ...state,
      nextNonce: nonce + 1,
      activeOrder: order,
      balances: {...state.balances, allowance: ZERO},
      caps: {
        ...state.caps,
        escrowUsedUsd: state.caps.escrowUsedUsd + amountUsd,
        hourlyUsedUsd: state.caps.hourlyUsedUsd + amountUsd,
        orderSlots: Math.max(0, state.caps.orderSlots - 1),
      },
    });
    persistActive(order);

    // Drive the pipeline asynchronously.
    void runPipeline(order.nonce, amountOut);
    return {nonce: BigInt(nonce), hash, block: order.block};
  };

  const advance = (nonce: string, patch: (order: MockOrderRecord) => MockOrderRecord) => {
    setState((prev) => {
      if (!prev.activeOrder || prev.activeOrder.nonce !== nonce) return prev;
      const updated = patch(prev.activeOrder);
      return {...prev, activeOrder: updated};
    });
  };

  const finish = (nonce: string, order: MockOrderRecord) => {
    setState((prev) => {
      if (!prev.activeOrder || prev.activeOrder.nonce !== nonce) return prev;
      const done = {...order, finishedAt: Date.now()};
      const history = [done, ...prev.history.filter((h) => h.nonce !== nonce)].slice(0, 40);
      clearActive();
      return {...prev, activeOrder: done.status === 'pending' ? done : null, history};
    });
    // Keep finished order visible until cleared: store as active with finishedAt set.
    setState((prev) => {
      const found = prev.history.find((h) => h.nonce === nonce) ?? order;
      return {...prev, activeOrder: {...found, finishedAt: found.finishedAt ?? Date.now()}};
    });
  };

  const runPipeline = async (nonce: string, amountOut: bigint) => {
    const timings = scenarioTimings(state.scenarioId);
    const explorer = config.spoke.explorer;

    const wait = async (ms: number) => sleep(ms);

    await wait(timings.confirmationsMs);
    advance(nonce, (o) => ({
      ...o,
      steps: {...o.steps, confirmations: 'done', messageId: 'active'},
    }));

    await wait(timings.messageMs);
    advance(nonce, (o) => ({
      ...o,
      steps: {...o.steps, messageId: 'done', signerQuorum: 'active'},
      proofs: {...o.proofs, messageId: o.messageId},
    }));

    // Quorum: collect signatures one by one.
    const threshold = config.signers.threshold;
    for (let collected = 1; collected <= threshold; collected++) {
      await wait(timings.quorumMs / threshold);
      const stuck = Boolean(timings.stuckAfterQuorum) && collected === threshold - 1;
      advance(nonce, (o) => ({
        ...o,
        proofs: {
          ...o.proofs,
          signerQuorum: {collected, threshold, stuck},
        },
        steps: {
          ...o.steps,
          signerQuorum: stuck ? 'active' : collected >= threshold ? 'done' : 'active',
          hubSettlement: collected >= threshold && !stuck ? 'active' : o.steps.hubSettlement,
        },
      }));
      if (stuck) return; // leave the order hanging
    }

    await wait(timings.settleMs);
    const refunded = timings.outcome === 'refunded';
    advance(nonce, (o) => ({
      ...o,
      status: refunded ? 'refunded' : 'settled',
      amountOut: refunded ? ZERO : amountOut,
      amountOutRaw: refunded ? '0' : amountOut.toString(),
      steps: {
        ...o.steps,
        hubSettlement: refunded ? 'failed' : 'done',
        returnMessage: 'active',
        payoutTx: o.stays && !refunded ? 'skipped' : 'waiting',
      },
      proofs: {
        ...o.proofs,
        hubSettlement: {
          status: refunded ? 'refunded' : 'settled',
          detail: refunded
            ? timings.refundReason ?? 'Refunded'
            : `Delivered ${o.receiveLabel}`,
        },
      },
    }));

    await wait(timings.returnMs);
    const returnHash = `0xret${nonce.padStart(60, 'c')}`;
    advance(nonce, (o) => ({
      ...o,
      steps: {
        ...o.steps,
        returnMessage: 'done',
        payoutTx: o.stays && o.status === 'settled' ? 'skipped' : 'active',
      },
      proofs: {
        ...o.proofs,
        returnMessage: {
          hash: returnHash,
          url: explorer ? `${explorer}/tx/${returnHash}` : null,
          label: 'Return message',
        },
      },
    }));

    const current = state.activeOrder;
    if (!current || current.nonce !== nonce) return;

    if (current.stays && current.status === 'settled') {
      finish(nonce, {
        ...current,
        finishedAt: Date.now(),
        steps: {...current.steps, returnMessage: 'done', payoutTx: 'skipped'},
      });
      return;
    }

    await wait(timings.payoutMs);
    const payoutHash = `0xpay${nonce.padStart(60, 'd')}`;
    const finalOrder: MockOrderRecord = {
      ...current,
      finishedAt: Date.now(),
      steps: {
        ...current.steps,
        returnMessage: 'done',
        payoutTx: 'done',
      },
      proofs: {
        ...current.proofs,
        payoutTx: {
          hash: payoutHash,
          url: explorer ? `${explorer}/tx/${payoutHash}` : null,
          label: current.status === 'refunded' ? 'Refund on Base' : 'Payout on Base',
        },
      },
    };
    // Restore USDC on refund.
    if (finalOrder.status === 'refunded') {
      setState((prev) => ({
        ...prev,
        balances: {
          ...prev.balances,
          usdc: prev.balances.usdc + BigInt(Math.round(2 * 10 ** STABLE_DECIMALS)),
        },
      }));
    }
    finish(nonce, finalOrder);
  };

  // Quote rate: ~0.077 TEST-TAO per USDC, ~0.15 alpha per USDC (toy numbers).
  const quoteOut = (source: Source, amount: bigint, target: Target): bigint => {
    if (source.kind === 'stable') {
      const usd = amount; // already hub 9 decimals
      switch (target.kind) {
        case 'tao':
          return (usd * BigInt(77)) / BigInt(1000);
        case 'alpha':
          return (usd * BigInt(154)) / BigInt(1000);
        case 'basket':
          return (usd * BigInt(70)) / BigInt(1000);
        case 'credits':
          return usd; // 1 credit ≈ $1
        case 'tusd':
          // Less the hub's fee, 10 basis points by default (`Rails.TusdFee`), rounded up.
          return usd - (usd * BigInt(10) + BigInt(9_999)) / BigInt(10_000);
        case 'stable':
          return usd;
        default:
          return usd;
      }
    }
    // Selling tokens → USDC (hub 9 decimals).
    return (amount * BigInt(12)) / BigInt(1);
  };

  return {
    config,
    getState: () => state,
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    setScenario: (id) => {
      setState(applyScenario(state, config, id));
    },
    connectWallet: async () => {
      setState({...state, walletPhase: 'connecting'});
      await sleep(500);
      setState({
        ...state,
        account: MOCK_ACCOUNT,
        walletPhase: 'connected',
        chainId: config.spoke.chainId,
      });
      return MOCK_ACCOUNT;
    },
    rejectConnect: async () => {
      setState({...state, walletPhase: 'rejected', account: null});
      await sleep(200);
      setState({...state, walletPhase: 'disconnected'});
      throw Object.assign(new Error('User rejected the request'), {code: 4001});
    },
    setWrongNetwork: () => {
      setState({
        ...state,
        walletPhase: state.account ? 'wrong-network' : 'disconnected',
        chainId: 1,
        account: state.account ?? MOCK_ACCOUNT,
      });
    },
    switchToSpoke: () => {
      setState({
        ...state,
        chainId: config.spoke.chainId,
        walletPhase: 'connected',
        account: state.account ?? MOCK_ACCOUNT,
      });
    },
    disconnect: () => {
      setState({
        ...state,
        account: null,
        walletPhase: 'disconnected',
        chainId: config.spoke.chainId,
      });
    },
    ensureRpc,
    loadTokens: async () => {
      await ensureRpc();
      await sleep(200);
      return TOKENS.filter((token) => {
        if (token.kind === 'tao') return true;
        if (token.kind === 'alpha') return config.markets.includes(token.netuid);
        if (token.kind === 'basket') return true;
        return false;
      });
    },
    stableBalance: async () => {
      await ensureRpc();
      return state.balances.usdc;
    },
    ethBalance: async () => {
      await ensureRpc();
      return state.balances.ethWei;
    },
    loadHolding: async (token) => {
      await ensureRpc();
      const balance = state.balances.tokens[token.address] ?? ZERO;
      return {balance, worth: balance > ZERO ? balance : null, principal: balance};
    },
    tusdBalance: async (account) => {
      await ensureRpc();
      return state.balances.tusd[account.toLowerCase()] ?? ZERO;
    },
    creditsOf: async (_netuid, service) => {
      await ensureRpc();
      return state.balances.credits[service.toLowerCase()] ?? ZERO;
    },
    depositBounds: async () => {
      await ensureRpc();
      const most = BigInt(Math.floor(state.caps.messageCapUsd * 10 ** STABLE_DECIMALS));
      const least = BigInt(Math.floor(state.caps.minDepositUsd * 10 ** STABLE_DECIMALS));
      const hourlyRoom = BigInt(
        Math.max(0, Math.floor((state.caps.hourlyCapUsd - state.caps.hourlyUsedUsd) * 1e6)),
      );
      const escrowRoom = BigInt(
        Math.max(0, Math.floor((state.caps.escrowCapUsd - state.caps.escrowUsedUsd) * 1e6)),
      );
      let capped = most;
      if (hourlyRoom < capped) capped = hourlyRoom;
      if (escrowRoom < capped) capped = escrowRoom;
      if (state.caps.paused || state.caps.orderSlots === 0) return {least, most: ZERO};
      return {least, most: capped};
    },
    loadCaps: async () => {
      await ensureRpc();
      return state.caps;
    },
    quote: async (source, amount, target) => {
      await ensureRpc();
      await sleep(280);
      if (state.scenarioId === 'cap-exceeded-before-send' && source.kind === 'stable') {
        const usd = Number(amount / STABLE_SCALE) / 1e6;
        // amount is hub units (9 dec); convert roughly
        const dollars = Number(amount) / 1e9;
        if (dollars > state.caps.messageCapUsd) {
          return {ok: false, reason: 'AboveMessageLimit'};
        }
        void usd;
      }
      if (state.caps.orderSlots === 0) return {ok: false, reason: 'NoOrderSlot'};
      return {ok: true, amountOut: quoteOut(source, amount, target)};
    },
    approve: async (amount) => {
      requireAccount();
      if (state.scenarioId === 'reject-signature') {
        await sleep(300);
        throw Object.assign(new Error('User rejected the request'), {code: 4001});
      }
      await sleep(scenarioTimings(state.scenarioId).approveMs);
      setState({
        ...state,
        balances: {...state.balances, allowance: amount},
      });
      return true;
    },
    deposit: async (amount, _target, minOut, meta) => {
      const out = quoteOut({kind: 'stable'}, amount * STABLE_SCALE, {
        kind: 'tao',
        to: state.account ?? MOCK_ACCOUNT,
      });
      // Prefer meta-driven receive; minOut only checked for refund scenario.
      void minOut;
      return startOrder(amount, meta, out > ZERO ? out : BigInt(154000000));
    },
    sell: async (token, amount, _target, _minOut, meta) => {
      const out = quoteOut(
        token.kind === 'tao'
          ? {kind: 'tao'}
          : token.kind === 'alpha'
            ? {kind: 'alpha', netuid: token.netuid}
            : {kind: 'basket', basket: token.netuid},
        amount,
        {kind: 'stable', to: state.account ?? MOCK_ACCOUNT},
      );
      return startOrder(BigInt(0), meta, out); // sell path: no USDC debit in startOrder amount
    },
    orderStatus: async (nonce) => {
      await ensureRpc();
      const order =
        state.activeOrder?.nonce === String(nonce)
          ? state.activeOrder
          : state.history.find((h) => h.nonce === String(nonce));
      if (!order) return {status: 'pending', amountOut: ZERO};
      return {status: order.status, amountOut: order.amountOut ?? ZERO};
    },
    findAnswer: async (nonce) => {
      const order =
        state.activeOrder?.nonce === String(nonce)
          ? state.activeOrder
          : state.history.find((h) => h.nonce === String(nonce));
      if (!order?.proofs.payoutTx) return null;
      return {
        amount: order.amountOut ?? ZERO,
        refund: order.status === 'refunded',
        hash: order.proofs.payoutTx.hash,
        to: order.account,
        // Mock payouts are USDC credits (or refunds); token stays skip Base payout.
        asset: 0,
        frozen: false,
        deferred: ZERO,
      };
    },
    getActiveOrder: () => state.activeOrder,
    getHistory: () => state.history,
    clearActiveOrder: () => {
      clearActive();
      setState({...state, activeOrder: null});
    },
    tickOrder: () => {
      // Pipeline is self-driving; this exists for the scenario panel "nudge".
      emit();
    },
    faucet: async (amount) => {
      requireAccount();
      await sleep(400);
      setState({
        ...state,
        balances: {...state.balances, usdc: state.balances.usdc + amount},
      });
    },
    claim: async () => {
      requireAccount();
      await sleep(400);
      const owed = state.balances.owed;
      setState({
        ...state,
        balances: {
          ...state.balances,
          usdc: state.balances.usdc + owed,
          owed: ZERO,
        },
      });
    },
    stableOwed: async () => state.balances.owed,
  };
}

export type {PipelineStep};
