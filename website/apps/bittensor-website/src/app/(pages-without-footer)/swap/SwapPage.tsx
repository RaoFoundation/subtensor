'use client';

import clsx from 'clsx';
import {useCallback, useEffect, useMemo, useRef, useState, type ReactNode} from 'react';
import {LiveConnectBar, MockConnectBar} from './components/ConnectBar';
import {ErrorBanner} from './components/ErrorBanner';
import {OrderHistoryList, OrderStepper} from './components/OrderStepper';
import {WatchToken} from './components/WatchToken';
import {ReviewScreen, buildReview} from './components/ReviewScreen';
import {ScenarioPanel} from './components/ScenarioPanel';
import {CapsMeter, TrustPanel} from './components/TrustPanel';
import {
  DEFAULT_SLIPPAGE_BPS,
  ORDER_TTL_SECONDS,
  type Address,
  serviceKey,
  stablesOf,
  type RailsConfig,
  type Service,
  type Stablecoin,
} from './config';
import {accountOf} from './rails/accounts';
import {
  approve,
  betaAllowed,
  payoutOf,
  claim,
  creditsOf,
  deposit,
  loadHoldings,
  subnetSpot,
  ASSET_STABLE,
  findAnswer,
  loadServices,
  loadTokens,
  orderStatus,
  sell,
  stableBalance,
  stableOwed,
  tusdBalance,
  toHubUnits,
  type Holding,
  type Token,
} from './rails/client';
import {loadLiveCaps, loadMockCaps, type CapsSnapshot} from './rails/caps';
import {toAppError, type AppError, type ErrorAction} from './rails/errors';
import {loadOrders, saveOrder, updateOrder, type StoredOrder} from './rails/history';
import {useElapsed, useQuote, type QuoteState} from './rails/hooks';
import type {MockOrderRecord, PipelineStep, StepState} from './rails/mock/store';
import {scenarioById} from './rails/mock/scenarios';
import {bridgeFee, explainRefusal, type Source, type Target} from './rails/orders';
import {
  exactAmount,
  formatAmount,
  formatUnits9,
  lessBps,
  parseAmount,
  percentChange,
  STABLE_DECIMALS,
  ZERO,
} from './rails/units';
import {useSwapBackend} from './rails/useBackend';
import {
  assertReviewedSession,
  assertSignerSession,
  useLiveSigner,
  type WalletSession,
} from './rails/useLiveSigner';
import {SwapProviders} from './Providers';
import styles from './page.module.css';

const STABLE = 'USDC';
const FAUCET_AMOUNT = BigInt(1_000) * (BigInt(10) ** BigInt(STABLE_DECIMALS));
const PLACEHOLDER = '0x0000000000000000000000000000000000000001';
const EMPTY_MESSAGE = '0x0000000000000000000000000000000000000000000000000000000000000000' as const;
/** No service yet: one list, so that effects that depend on the services do not rerun. */
const NO_SERVICES: Service[] = [];

type Mode = 'token' | 'tao' | 'basket' | 'credits' | 'tusd';
type Side = 'buy' | 'sell';
type Screen = 'form' | 'review';

type Trade = {
  source: Source;
  target: Target;
  amountHub: bigint;
  amountWallet: bigint;
  payUnit: string;
  receiveUnit: string;
  receiveDigits: number;
  route: string;
  stays: string | null;
};

const short = (address: string) => `${address.slice(0, 6)}…${address.slice(-4)}`;

export default function SwapPage() {
  const backend = useSwapBackend();
  return (
    <SwapProviders config={backend.config}>
      <SwapPageInner backend={backend} />
    </SwapProviders>
  );
}

function SwapPageInner({backend}: {backend: ReturnType<typeof useSwapBackend>}) {
  const {
    kind,
    config,
    mock,
    rails,
    scenarioId,
    setScenario,
    setBackend,
    pilotEnabled,
    scenarios,
  } = backend;
  const live = useLiveSigner();
  const liveRef = useRef(live);
  liveRef.current = live;

  const account =
    kind === 'mock' ? (mock?.getState().account ?? null) : live.account;
  const connected = Boolean(account);
  const mockPhase = mock?.getState().walletPhase ?? 'disconnected';
  const mockChainId = mock?.getState().chainId ?? config.spoke.chainId;

  const [mode, setMode] = useState<Mode>('tao');
  const [side, setSide] = useState<Side>('buy');
  const [netuid, setNetuid] = useState<number | null>(null);
  const [basketId, setBasketId] = useState<number | null>(null);
  const [serviceId, setServiceId] = useState<string | null>(null);
  const [tusdAddress, setTusdAddress] = useState('');
  const [amountText, setAmountText] = useState('');
  const [minimumText, setMinimumText] = useState('');
  const [busy, setBusy] = useState<string | null>(null);
  const [screen, setScreen] = useState<Screen>('form');
  /** Session that was bound when the user opened Review — must still match at every write. */
  const [reviewedSession, setReviewedSession] = useState<WalletSession | null>(null);
  const [appError, setAppError] = useState<AppError | null>(null);
  const [tokens, setTokens] = useState<Token[] | null>(null);
  const [stable, setStable] = useState<bigint | null>(null);
  const [ethLabel, setEthLabel] = useState<string | null>(null);
  const [owed, setOwed] = useState<bigint>(ZERO);
  const [holdings, setHoldings] = useState<Record<string, Holding>>({});
  const [credits, setCredits] = useState<Record<string, bigint>>({});
  const [tusdHeld, setTusdHeld] = useState<bigint | null>(null);
  const [caps, setCaps] = useState<CapsSnapshot | null>(null);
  const [quoteAt, setQuoteAt] = useState<number>(Date.now());
  const [mockQuote, setMockQuote] = useState<QuoteState>({state: 'idle'});
  const [activeOrder, setActiveOrder] = useState<MockOrderRecord | null>(null);
  const [history, setHistory] = useState<MockOrderRecord[]>([]);
  const [rpcPill, setRpcPill] = useState<string | null>(null);

  // The services that sell credits: the hub's, live; the settings' in the mock.
  const [hubServices, setHubServices] = useState<Service[] | null>(null);
  const services = kind === 'live' ? (hubServices ?? NO_SERVICES) : config.services;
  const alphaTokens = useMemo(() => (tokens ?? []).filter((t) => t.kind === 'alpha'), [tokens]);
  const basketTokens = useMemo(() => (tokens ?? []).filter((t) => t.kind === 'basket'), [tokens]);
  const taoToken = useMemo(() => (tokens ?? []).find((t) => t.kind === 'tao') ?? null, [tokens]);

  useEffect(() => {
    if (kind !== 'mock') return;
    setMode(scenarioById(scenarioId).suggestedMode);
  }, [kind, scenarioId]);

  useEffect(() => {
    if (netuid === null && alphaTokens.length > 0) setNetuid(alphaTokens[0].netuid);
  }, [alphaTokens, netuid]);
  useEffect(() => {
    if (basketId === null && basketTokens.length > 0) setBasketId(basketTokens[0].netuid);
  }, [basketTokens, basketId]);
  useEffect(() => {
    if (serviceId === null && services.length > 0) setServiceId(serviceKey(services[0]));
  }, [services, serviceId]);

  const token = chosenToken(mode, taoToken, alphaTokens, basketTokens, netuid, basketId);
  // The stablecoin that a purchase pays with. The page counts all of them as dollars.
  const coins = useMemo(() => stablesOf(config), [config]);
  const [coinAddress, setCoinAddress] = useState<string | null>(null);
  const coin: Stablecoin | null =
    coins.find((c) => c.address === coinAddress) ?? coins[0] ?? null;
  const stableSymbol = coin?.symbol ?? STABLE;
  // The stablecoin that a sale pays in. It travels in the order; the page starts from the
  // coin that the vault keeps for this account, if it keeps one.
  const [payout, setPayoutState] = useState<string | null>(null);
  // Whether the hub serves this wallet now: while its beta allowlist is on, only the
  // wallets on it. The page does not let another wallet send an order.
  const [beta, setBeta] = useState<{account: string; allowed: boolean} | null>(null);
  // Once the person picks a coin, a refresh no longer puts back the vault's.
  const payoutPicked = useRef(false);
  const payoutCoin = Math.max(
    0,
    coins.findIndex((c) => c.address.toLowerCase() === payout?.toLowerCase()) + 1,
  );
  const notInBeta =
    kind !== 'mock' && account !== null && beta?.account === account && !beta.allowed;
  const service: Service | null = services.find((s) => serviceKey(s) === serviceId) ?? null;
  const holding: Holding | null = token ? (holdings[token.address] ?? null) : null;
  // The tracker of a new order, or of one picked from the history, comes into view: it
  // is below the form, out of sight on a small screen.
  const trackerRef = useRef<HTMLDivElement | null>(null);
  const showTracker = useRef(false);
  const trackedNonce = activeOrder?.nonce ?? null;
  useEffect(() => {
    if (trackedNonce === null || !showTracker.current) return;
    showTracker.current = false;
    trackerRef.current?.scrollIntoView({behavior: 'smooth', block: 'start'});
  }, [trackedNonce]);
  // A token that the wallet does not hold cannot be sold: show its purchase instead.
  const holdsNone = holding !== null && holding.balance === ZERO;
  // A token of a dissolved subnet can only be sold.
  const closedHeld = Boolean(token?.closed) && holding !== null && holding.balance > ZERO;
  useEffect(() => {
    if (holdsNone) setSide('buy');
    else if (closedHeld) setSide('sell');
  }, [holdsNone, closedHeld, token?.address]);
  const effectiveSide: Side = mode === 'credits' || mode === 'tusd' ? 'buy' : side;
  // A sale lists only what is worth at least 0.01 TAO at the spot price, if asked: a rough
  // bound, without slippage or fees.
  const [hideSmall, setHideSmall] = useState(true);
  const [spot, setSpot] = useState<Record<number, {tao: bigint; alpha: bigint}>>({});
  const hiding = hideSmall && effectiveSide === 'sell';
  const shownAlpha = useMemo(
    () => (hiding ? alphaTokens.filter((t) => notSmall(t, holdings, spot)) : alphaTokens),
    [hiding, alphaTokens, holdings, spot],
  );
  const shownBaskets = useMemo(
    () => (hiding ? basketTokens.filter((t) => notSmall(t, holdings, spot)) : basketTokens),
    [hiding, basketTokens, holdings, spot],
  );
  useEffect(() => {
    if (shownAlpha.length > 0 && !shownAlpha.some((t) => t.netuid === netuid))
      setNetuid(shownAlpha[0].netuid);
  }, [shownAlpha, netuid]);
  useEffect(() => {
    if (shownBaskets.length > 0 && !shownBaskets.some((t) => t.netuid === basketId))
      setBasketId(shownBaskets[0].netuid);
  }, [shownBaskets, basketId]);
  const tusdAccount = useMemo(() => accountOf(tusdAddress), [tusdAddress]);
  // A purchase pays with the chosen coin; a sale pays out in the coin the vault pays this
  // account in.
  const payoutSymbol =
    coins.find((c) => c.address.toLowerCase() === payout?.toLowerCase())?.symbol ??
    coins[0]?.symbol ??
    STABLE;
  const tradeSymbol = effectiveSide === 'sell' ? payoutSymbol : stableSymbol;
  const tradeAccount = account ?? PLACEHOLDER;

  const trade = useMemo(
    () =>
      describeTrade(
        mode,
        effectiveSide,
        token,
        service,
        tusdAccount,
        tradeAccount,
        amountText,
        tradeSymbol,
        // Zero is the coin that the wallet chose at the vault, or the vault's first:
        // a sale names no other coin unless the person picked one.
        payoutCoin,
      ),
    [
      mode,
      effectiveSide,
      token,
      service,
      tusdAccount,
      tradeAccount,
      amountText,
      tradeSymbol,
      payoutCoin,
    ],
  );

  useEffect(() => {
    if (kind !== 'mock' || !mock || !trade) {
      if (kind === 'mock') setMockQuote({state: 'idle'});
      return;
    }
    let cancelled = false;
    setMockQuote({state: 'loading'});
    const timer = setTimeout(() => {
      mock
        .quote(trade.source, trade.amountHub, trade.target)
        .then((result) => {
          if (cancelled) return;
          setQuoteAt(Date.now());
          setMockQuote(
            result.ok
              ? {state: 'ready', amountOut: result.amountOut}
              : {state: 'refused', reason: result.reason},
          );
        })
        .catch((cause) => {
          if (!cancelled) setMockQuote({state: 'error', message: toAppError(cause).detail});
        });
    }, 350);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [kind, mock, trade]);

  const liveQuoteState = useQuote(
    kind === 'live' ? rails : null,
    trade?.source ?? null,
    trade?.amountHub ?? null,
    trade?.target ?? null,
  );
  const quote: QuoteState = kind === 'mock' ? mockQuote : liveQuoteState;

  useEffect(() => {
    if (quote.state === 'ready') setQuoteAt(Date.now());
  }, [quote]);

  const quoteAge = useElapsed(quoteAt, null);

  const refresh = useCallback(async () => {
    try {
      if (kind === 'mock' && mock) {
        const health = mock.getState().rpcHealth;
        setRpcPill(
          health === 'ok'
            ? null
            : health === 'down'
              ? 'RPC reconnecting…'
              : 'RPC recovering…',
        );
        const loaded = await mock.loadTokens();
        setTokens(loaded);
        if (account) {
          const [bal, eth, owedBal, ...held] = await Promise.all([
            mock.stableBalance(account),
            mock.ethBalance(account),
            mock.stableOwed(),
            ...loaded.map((t) => mock.loadHolding(t, account)),
            ...services.map((s) => mock.creditsOf(s.netuid, s.account, account)),
          ]);
          setStable(bal);
          setEthLabel(formatAmount(eth, 18, 4));
          setOwed(owedBal);
          setHoldings(Object.fromEntries(loaded.map((t, i) => [t.address, held[i] as Holding])));
          const creditStart = loaded.length;
          setCredits(
            Object.fromEntries(
              services.map((s, i) => [serviceKey(s), held[creditStart + i] as bigint]),
            ),
          );
        } else {
          setStable(null);
          setEthLabel(null);
          setOwed(ZERO);
          setHoldings({});
          setCredits({});
        }
        if (tusdAccount) {
          setTusdHeld(await mock.tusdBalance(tusdAccount));
        } else {
          setTusdHeld(null);
        }
        const amount = trade?.amountWallet ?? null;
        setCaps(await loadMockCaps(mock, amount));
        setActiveOrder(mock.getActiveOrder());
        setHistory(mock.getHistory());
        return;
      }

      if (kind === 'live' && rails) {
        setRpcPill(null);
        const [loaded, sellers] = await Promise.all([
          loadTokens(rails),
          loadServices(rails).catch(() => null),
        ]);
        setTokens(loaded);
        if (sellers) setHubServices(sellers);
        if (account) {
          const [bal, stillOwed, heldByToken, ...spent] = await Promise.all([
            stableBalance(rails, account, coin ?? undefined),
            stableOwed(rails, account).catch(() => ZERO),
            loadHoldings(rails, loaded, account),
            ...services.map((s) =>
              creditsOf(rails, s.netuid, s.account, account).catch(() => ZERO),
            ),
          ]);
          setStable(bal);
          setOwed(stillOwed);
          const allowed = await betaAllowed(rails.hub, account).catch(() => true);
          setBeta({account, allowed});
          if (coins.length > 1 && !payoutPicked.current) {
            const kept = await payoutOf(rails, account).catch(() => null);
            if (!payoutPicked.current) setPayoutState(kept);
          }
          setHoldings(heldByToken);
          const heldAlpha = loaded.filter(
            (t) => t.kind === 'alpha' && (heldByToken[t.address]?.balance ?? ZERO) > ZERO,
          );
          const pools = await Promise.all(
            heldAlpha.map((t) => subnetSpot(rails.hub, t.subnet ?? t.netuid).catch(() => null)),
          );
          setSpot(
            Object.fromEntries(
              heldAlpha.flatMap((t, i) => (pools[i] ? [[t.netuid, pools[i]]] : [])),
            ),
          );
          setCredits(Object.fromEntries(services.map((s, i) => [serviceKey(s), spent[i]])));
          setHistory(loadOrders(account).map((o) => storedToMockRecord(o, config)));
        } else {
          setStable(null);
          setOwed(ZERO);
          setHoldings({});
          setCredits({});
          setHistory([]);
        }
        if (tusdAccount) {
          setTusdHeld(await tusdBalance(rails, tusdAccount).catch(() => null));
        } else {
          setTusdHeld(null);
        }
        if (trade) {
          // The deposit bounds are in dollars: they limit what a purchase pays, not the
          // tokens that a sale burns.
          const paid = trade.source.kind === 'stable' ? trade.amountWallet : null;
          setCaps(await loadLiveCaps(rails, trade.target, paid, config.caps));
        }
      }
    } catch (cause) {
      const err = toAppError(cause);
      if (err.code === 'RPC_DOWN') setRpcPill('RPC reconnecting…');
      else setAppError(err);
    }
  }, [kind, mock, rails, account, trade, config, services, tusdAccount, coin, coins]);

  useEffect(() => {
    void refresh();
    const timer = setInterval(() => void refresh(), 4_000);
    return () => clearInterval(timer);
  }, [refresh]);

  useEffect(() => {
    if (kind !== 'mock' || !mock) return;
    const timer = setInterval(() => {
      setActiveOrder(mock.getActiveOrder());
      setHistory(mock.getHistory());
    }, 500);
    return () => clearInterval(timer);
  }, [kind, mock]);

  const liveTrackingKey =
    kind === 'live' && activeOrder && activeOrder.hash && activeOrder.finishedAt === null
      ? `${activeOrder.nonce}:${activeOrder.block}:${activeOrder.stays ?? ''}:${activeOrder.account}`
      : null;

  useEffect(() => {
    if (!liveTrackingKey || !rails || !activeOrder) return;
    const nonce = BigInt(activeOrder.nonce);
    const fromBlock = activeOrder.block;
    const stays = activeOrder.stays;
    const orderOwner = activeOrder.account;
    let cancelled = false;
    const poll = async () => {
      try {
        const current = await orderStatus(rails, nonce);
        if (cancelled) return;

        // Hub is still working: keep the middle steps active.
        if (current.status === 'pending') {
          setActiveOrder((prev) =>
            prev && prev.nonce === String(nonce)
              ? {
                  ...prev,
                  status: 'pending',
                  steps: {
                    ...prev.steps,
                    confirmations: 'done',
                    messageId: 'done',
                    signerQuorum: 'active',
                    hubSettlement: 'waiting',
                  },
                  proofs: {
                    ...prev.proofs,
                    signerQuorum: {
                      collected: Math.min(
                        prev.proofs.signerQuorum?.collected ?? 0,
                        config.signers.threshold,
                      ),
                      threshold: config.signers.threshold,
                      stuck: false,
                    },
                  },
                }
              : prev,
          );
          return;
        }

        // The hub rejected or passed over the order: it sends nothing back, and what the
        // payer locked stays in the portal until governance returns it.
        if (current.status === 'rejected' || current.status === 'skipped') {
          const finishedAt = Date.now();
          setActiveOrder((prev) => {
            if (!prev || prev.nonce !== String(nonce)) return prev;
            return {
              ...prev,
              status: current.status,
              amountOut: ZERO,
              amountOutRaw: '0',
              finishedAt,
              steps: {
                ...prev.steps,
                confirmations: 'done',
                messageId: 'done',
                signerQuorum: 'done',
                hubSettlement: 'failed',
                returnMessage: 'skipped',
                payoutTx: 'skipped',
              },
              proofs: {
                ...prev.proofs,
                hubSettlement: {
                  status: current.status,
                  detail:
                    current.status === 'rejected'
                      ? 'Rejected on hub — nothing is sent back; the locked funds stay in the portal for governance to return'
                      : 'Passed over on hub — nothing is sent back; the locked funds stay in the portal for governance to return',
                },
              },
            };
          });
          updateOrder(orderOwner, String(nonce), {status: current.status, amountOut: '0', finishedAt});
          void refresh();
          return;
        }

        // Hub settled or refunded — still wait for Base delivery unless the asset stays
        // on Bittensor (credits / tUSD) and this is not a refund.
        const awaitsBase = current.status === 'refunded' || !stays;
        if (!awaitsBase) {
          const finishedAt = Date.now();
          setActiveOrder((prev) => {
            if (!prev || prev.nonce !== String(nonce)) return prev;
            return {
              ...prev,
              status: current.status,
              amountOut: current.amountOut,
              amountOutRaw: current.amountOut.toString(),
              finishedAt,
              steps: {
                ...prev.steps,
                confirmations: 'done',
                messageId: 'done',
                signerQuorum: 'done',
                hubSettlement: 'done',
                // What stays on Bittensor sends nothing back.
                returnMessage: 'skipped',
                payoutTx: 'skipped',
              },
              proofs: {
                ...prev.proofs,
                signerQuorum: {
                  collected: config.signers.threshold,
                  threshold: config.signers.threshold,
                  stuck: false,
                },
                hubSettlement: {status: current.status, detail: 'Settled on hub'},
              },
            };
          });
          updateOrder(orderOwner, String(nonce), {
            status: current.status,
            amountOut: current.amountOut.toString(),
            finishedAt,
          });
          void refresh();
          return;
        }

        const answer = await findAnswer(rails, nonce, fromBlock);
        if (cancelled) return;
        if (!answer) {
          setActiveOrder((prev) =>
            prev && prev.nonce === String(nonce)
              ? {
                  ...prev,
                  status: current.status,
                  amountOut: current.amountOut,
                  amountOutRaw: current.amountOut.toString(),
                  steps: {
                    ...prev.steps,
                    confirmations: 'done',
                    messageId: 'done',
                    signerQuorum: 'done',
                    hubSettlement: current.status === 'refunded' ? 'failed' : 'done',
                    returnMessage: 'active',
                    payoutTx: 'waiting',
                  },
                  proofs: {
                    ...prev.proofs,
                    // The hub acted on the order: its message had the signers' quorum.
                    signerQuorum: {
                      collected: config.signers.threshold,
                      threshold: config.signers.threshold,
                      stuck: false,
                    },
                    hubSettlement: {
                      status: current.status,
                      detail:
                        current.status === 'refunded'
                          ? 'Hub refunded — waiting for Base'
                          : 'Settled on hub — waiting for Base credit',
                    },
                  },
                }
              : prev,
          );
          return;
        }

        const explorer = config.spoke.explorer;
        const creditLink = {
          hash: answer.hash,
          url: explorer ? `${explorer}/tx/${answer.hash}` : null,
          label:
            answer.asset === ASSET_STABLE
              ? answer.refund
                ? 'Refund credit on Base'
                : 'Stablecoin credit on Base'
              : answer.refund
                ? 'Refund token mint on Base'
                : 'Token mint on Base',
        };

        // An AML oracle lists the recipient: the portal froze the credit and paid nothing.
        if (answer.frozen) {
          const finishedAt = Date.now();
          setActiveOrder((prev) => {
            if (!prev || prev.nonce !== String(nonce)) return prev;
            return {
              ...prev,
              status: current.status,
              frozen: true,
              amountOut: current.amountOut,
              amountOutRaw: current.amountOut.toString(),
              finishedAt,
              steps: {
                ...prev.steps,
                confirmations: 'done',
                messageId: 'done',
                signerQuorum: 'done',
                hubSettlement: current.status === 'refunded' ? 'failed' : 'done',
                returnMessage: 'done',
                payoutTx: 'failed',
              },
              proofs: {
                ...prev.proofs,
                payoutTx: {
                  ...creditLink,
                  label: `Frozen on Base, not paid: an AML oracle lists ${answer.to.slice(0, 6)}…${answer.to.slice(-4)}`,
                },
              },
            };
          });
          updateOrder(orderOwner, String(nonce), {
            status: current.status,
            frozen: true,
            amountOut: current.amountOut.toString(),
            finishedAt,
          });
          void refresh();
          return;
        }

        // Only USDC credits can leave vault debt. Token assets mint directly. What this
        // order still waits for is what its own payment deferred, while the recipient is
        // owed that much: other debts of the recipient are not this order's.
        // Always check owed for the Credited recipient — never the currently connected wallet.
        const owedNow =
          answer.asset === ASSET_STABLE && answer.deferred > ZERO
            ? await stableOwed(rails, answer.to)
            : ZERO;
        const remaining = owedNow < answer.deferred ? owedNow : answer.deferred;
        if (cancelled) return;

        if (answer.asset === ASSET_STABLE && remaining > ZERO) {
          setActiveOrder((prev) => {
            if (!prev || prev.nonce !== String(nonce)) return prev;
            return {
              ...prev,
              status: current.status,
              amountOut: current.amountOut,
              amountOutRaw: current.amountOut.toString(),
              finishedAt: null,
              steps: {
                ...prev.steps,
                confirmations: 'done',
                messageId: 'done',
                signerQuorum: 'done',
                hubSettlement: current.status === 'refunded' ? 'failed' : 'done',
                returnMessage: 'done',
                payoutTx: 'active',
              },
              proofs: {
                ...prev.proofs,
                hubSettlement: {
                  status: current.status,
                  detail: current.status === 'refunded' ? 'Refunded on hub' : 'Settled on hub',
                },
                payoutTx: {
                  ...creditLink,
                  label: `${creditLink.label} to ${answer.to.slice(0, 6)}…${answer.to.slice(-4)} — $${formatAmount(remaining, STABLE_DECIMALS, 2)} still claimable, in the coin you chose`,
                },
              },
            };
          });
          updateOrder(orderOwner, String(nonce), {
            status: current.status,
            amountOut: current.amountOut.toString(),
            finishedAt: null,
          });
          void refresh();
          return;
        }

        const finishedAt = Date.now();
        setActiveOrder((prev) => {
          if (!prev || prev.nonce !== String(nonce)) return prev;
          return {
            ...prev,
            status: current.status,
            amountOut: current.amountOut,
            amountOutRaw: current.amountOut.toString(),
            finishedAt,
            steps: {
              ...prev.steps,
              confirmations: 'done',
              messageId: 'done',
              signerQuorum: 'done',
              hubSettlement: current.status === 'refunded' ? 'failed' : 'done',
              returnMessage: 'done',
              payoutTx: 'done',
            },
            proofs: {
              ...prev.proofs,
              hubSettlement: {
                status: current.status,
                detail: current.status === 'refunded' ? 'Refunded on hub' : 'Settled on hub',
              },
              payoutTx: {
                ...creditLink,
                label:
                  answer.asset === ASSET_STABLE
                    ? `${creditLink.label} to ${answer.to.slice(0, 6)}…${answer.to.slice(-4)} — nothing left to claim`
                    : `${creditLink.label} to ${answer.to.slice(0, 6)}…${answer.to.slice(-4)}`,
              },
            },
          };
        });
        updateOrder(orderOwner, String(nonce), {
          status: current.status,
          amountOut: current.amountOut.toString(),
          finishedAt,
        });
        void refresh();
      } catch {
        // Keep polling.
      }
    };
    void poll();
    const timer = setInterval(() => void poll(), 2_500);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
    // Track by nonce/block/stays/owner — step updates must not restart the poller.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [liveTrackingKey, rails, refresh, config.spoke.explorer, config.signers.threshold]);

  // Invalidate an open review if the live wallet session drifts from the reviewed one.
  useEffect(() => {
    if (kind !== 'live' || screen !== 'review' || !reviewedSession) return;
    const now = live.session;
    if (
      !live.sessionReady ||
      !now ||
      now.account.toLowerCase() !== reviewedSession.account.toLowerCase() ||
      now.chainId !== reviewedSession.chainId ||
      now.connectorId !== reviewedSession.connectorId
    ) {
      setScreen('form');
      setReviewedSession(null);
    }
  }, [
    kind,
    screen,
    reviewedSession,
    live.sessionReady,
    live.session?.account,
    live.session?.chainId,
    live.session?.connectorId,
  ]);

  const available = effectiveSide === 'buy' ? stable : holding ? holding.balance : null;
  const exceeds = trade !== null && available !== null && trade.amountWallet > available;
  // A least amount is in what the order receives: a switch of side, kind or asset makes
  // it a number of something else, and it is cleared.
  const receiving = `${effectiveSide}:${mode}:${trade?.receiveUnit ?? ''}`;
  const lastReceiving = useRef(receiving);
  useEffect(() => {
    if (lastReceiving.current === receiving) return;
    lastReceiving.current = receiving;
    setMinimumText('');
  }, [receiving]);
  const typedMinimum = minimumText.trim() === '' ? null : parseAmount(minimumText, 9);
  // The minimum that the review showed: a quote refreshed on the review screen does not
  // change what the transaction carries without the person seeing it.
  const [reviewedMinimum, setReviewedMinimum] = useState<bigint | null>(null);
  const liveMinimum =
    quote.state === 'ready'
      ? (typedMinimum ?? lessBps(quote.amountOut, DEFAULT_SLIPPAGE_BPS))
      : null;
  useEffect(() => {
    if (screen !== 'review') setReviewedMinimum(null);
    else if (reviewedMinimum === null && liveMinimum !== null) setReviewedMinimum(liveMinimum);
  }, [screen, liveMinimum, reviewedMinimum]);
  const badMinimum = minimumText.trim() !== '' && typedMinimum === null;
  const ready = Boolean(mode === 'credits' ? service : mode === 'tusd' ? tusdAccount : token);
  // A market that takes sales only can still be sold, not bought.
  const salesOnly =
    (mode === 'token' || mode === 'basket') && side === 'buy' && Boolean(token?.salesOnly);
  const capBlocked = Boolean(caps?.blockReason && trade);

  const useMax = () => {
    if (available === null) return;
    const capMax = caps?.maxNow;
    let max = available;
    if (effectiveSide === 'buy' && capMax !== undefined && capMax < max) max = capMax;
    setAmountText(exactAmount(max, effectiveSide === 'buy' ? STABLE_DECIMALS : 9));
  };

  const openReview = () => {
    setAppError(null);
    if (!connected) {
      setAppError(
        toAppError(Object.assign(new Error('Connect a wallet first.'), {code: 'NO_WALLET'})),
      );
      return;
    }
    if (kind === 'live') {
      if (!live.sessionReady || !live.session) {
        setAppError(
          toAppError(
            Object.assign(new Error('Wallet account changed. Review the order again.'), {
              code: 'SESSION_CHANGED',
            }),
          ),
        );
        return;
      }
      setReviewedSession(live.session);
    } else {
      setReviewedSession(null);
    }
    if (!trade || quote.state !== 'ready' || exceeds || badMinimum || capBlocked) return;
    setScreen('review');
  };

  const connectWallet = () => {
    if (kind === 'mock' && mock) {
      mock.connectWallet().catch((c) => setAppError(toAppError(c)));
      return;
    }
    setAppError(
      toAppError(Object.assign(new Error('Connect a wallet first.'), {code: 'NO_WALLET'})),
    );
  };

  const submit = async () => {
    if (!trade || quote.state !== 'ready') return;
    const minOut =
      reviewedMinimum ?? typedMinimum ?? lessBps(quote.amountOut, DEFAULT_SLIPPAGE_BPS);
    // A minimum of nothing protects nothing: the person sets one, or the quote gives one.
    if (minOut <= BigInt(0)) {
      setAppError(
        toAppError(
          Object.assign(new Error('The minimum to receive is zero: set a minimum first.'), {
            code: 'ZERO_MINIMUM',
          }),
        ),
      );
      setScreen('form');
      return;
    }
    const payLabel = `${formatAmount(trade.amountWallet, effectiveSide === 'buy' ? STABLE_DECIMALS : 9)} ${trade.payUnit}`;
    const receiveLabel = `about ${formatUnits9(quote.amountOut, trade.receiveDigits)} ${trade.receiveUnit}`;

    try {
      if (kind === 'mock' && mock && account) {
        setBusy('Approve in your wallet');
        if (trade.source.kind === 'stable') {
          await mock.approve(trade.amountWallet);
        }
        setBusy('Confirm in your wallet');
        const sent =
          trade.source.kind === 'stable'
            ? await mock.deposit(trade.amountWallet, trade.target, minOut, {
                payLabel,
                receiveLabel,
                stays: trade.stays,
              })
            : token
              ? await mock.sell(token, trade.amountWallet, trade.target, minOut, {
                  payLabel,
                  receiveLabel,
                  stays: trade.stays,
                })
              : null;
        if (!sent) return;
        setScreen('form');
        setAmountText('');
        setMinimumText('');
        showTracker.current = true;
        setActiveOrder(mock.getActiveOrder());
        await refresh();
        return;
      }

      if (kind === 'live' && rails && account && reviewedSession) {
        // The tracker shows this order from its first wallet transaction: what it showed
        // of an earlier order goes.
        showTracker.current = true;
        setActiveOrder(
          liveSigningRecord({
            account: account as Address,
            stays: trade.stays,
            payLabel,
            receiveLabel,
            config,
          }),
        );
        const requireLiveWrite = async () => {
          const now = liveRef.current;
          const session = assertReviewedSession(
            now.session,
            reviewedSession,
            now.sessionReady,
          );
          if (!now.signer) {
            throw Object.assign(new Error('Wallet account changed. Review the order again.'), {
              code: 'SESSION_CHANGED',
            });
          }
          await assertSignerSession(now.signer, session);
          return {signer: now.signer, session};
        };

        let sent;
        if (trade.source.kind === 'stable') {
          setBusy('Approve in your wallet');
          const beforeApprove = await requireLiveWrite();
          await approve(rails, beforeApprove.signer, trade.amountWallet, coin ?? undefined);
          setBusy('Confirm in your wallet');
          // Re-read the *current* wagmi session after the await — not the captured one.
          const beforeDeposit = await requireLiveWrite();
          const target = retargetForSession(trade.target, beforeDeposit.session.account);
          sent = await deposit(
            rails,
            beforeDeposit.signer,
            trade.amountWallet,
            target,
            minOut,
            ORDER_TTL_SECONDS,
            coin ?? undefined,
          );
        } else if (token) {
          setBusy('Confirm in your wallet');
          const beforeSell = await requireLiveWrite();
          const target = retargetForSession(trade.target, beforeSell.session.account);
          sent = await sell(
            rails,
            beforeSell.signer,
            token,
            trade.amountWallet,
            target,
            minOut,
            ORDER_TTL_SECONDS,
          );
        } else return;

        saveOrder({
          nonce: String(sent.nonce),
          hash: sent.hash,
          block: sent.block,
          account: account as Address,
          startedAt: Date.now(),
          finishedAt: null,
          status: 'pending',
          amountOut: null,
          stays: trade.stays,
          payLabel,
          receiveLabel,
          supportId: `live-${sent.nonce}`,
        });
        setScreen('form');
        setAmountText('');
        setMinimumText('');
        showTracker.current = true;
        setActiveOrder(
          livePendingOrderRecord({
            sent,
            account: account as Address,
            quoteOut: quote.amountOut,
            stays: trade.stays,
            payLabel,
            receiveLabel,
            config,
          }),
        );
        await refresh();
      }
    } catch (cause) {
      setAppError(toAppError(cause));
      setScreen('form');
    } finally {
      setBusy(null);
    }
  };

  const onErrorAction = (action: ErrorAction) => {
    if (action.kind === 'retry') {
      setAppError(null);
      if (screen === 'review') void submit();
      else openReview();
    } else if (action.kind === 'switch-network') {
      mock?.switchToSpoke();
      setAppError(null);
    } else if (action.kind === 'connect') {
      setAppError(null);
      void mock?.connectWallet();
    } else {
      setAppError(null);
    }
  };

  const reviewedDestination = trade
    ? destinationForReview(trade.target, tusdAddress)
    : null;

  const review =
    trade && quote.state === 'ready' && reviewedDestination
      ? buildReview({
          payAmount: formatAmount(
            trade.amountWallet,
            effectiveSide === 'buy' ? STABLE_DECIMALS : 9,
          ),
          payUnit: trade.payUnit,
          receiveOut: quote.amountOut,
          receiveMin:
            reviewedMinimum ?? typedMinimum ?? lessBps(quote.amountOut, DEFAULT_SLIPPAGE_BPS),
          receiveUnit: trade.receiveUnit,
          receiveDigits: trade.receiveDigits,
          route: trade.route,
          bridgeFee: bridgeFee(trade.source, trade.target, trade.amountHub, quote.amountOut),
          recipient: reviewedDestination.full,
          recipientKind: reviewedDestination.kind,
          quoteAgeSeconds: quoteAge,
          config,
        })
      : null;

  // A refreshed quote that the hub refuses leaves nothing to review: back to the form,
  // which shows why, rather than an empty page.
  const reviewGone = screen === 'review' && review === null && busy === null;
  useEffect(() => {
    if (reviewGone) setScreen('form');
  }, [reviewGone]);

  return (
    <div className={styles.page}>
      {config.notice && (
        <p className={styles.notice} role='note'>
          {config.notice}
        </p>
      )}
      {rpcPill && (
        <p className={styles.rpcPill} role='status'>
          {rpcPill}
        </p>
      )}

      <header className={styles.intro}>
        <p className={styles.eyebrow}>
          Canonical rails · {config.spoke.name}
          {config.mode !== 'mainnet' && <span className={styles.testPill}>TEST</span>}
        </p>
        <h1 className={styles.title}>Bittensor, in the wallet you already have</h1>
        <p className={styles.lede}>
          Pay with {coins.map((c) => c.symbol).join(' or ') || STABLE} on {config.spoke.name}. Get TAO, a subnet&rsquo;s alpha token, a share of
          a validator basket or service credits. Browse markets without connecting — you only need a
          wallet to sign.
        </p>
        <div className={styles.headerWallet}>
          {kind === 'mock' && mock ? (
            <MockConnectBar
              config={config}
              account={account}
              phase={mockPhase}
              chainId={mockChainId}
              usdcLabel={stable === null ? null : formatAmount(stable, STABLE_DECIMALS, 2)}
              ethLabel={ethLabel}
              onConnect={() => mock.connectWallet().catch((c) => setAppError(toAppError(c)))}
              onReject={() => mock.rejectConnect().catch((c) => setAppError(toAppError(c)))}
              onWrongNetwork={() => mock.setWrongNetwork()}
              onSwitch={() => mock.switchToSpoke()}
              onDisconnect={() => mock.disconnect()}
              faucet={config.local.faucet}
              onFaucet={() =>
                mock.faucet(FAUCET_AMOUNT).then(refresh).catch((c) => setAppError(toAppError(c)))
              }
            />
          ) : (
            <LiveConnectBar config={config} />
          )}
        </div>
      </header>

      {appError && (
        <ErrorBanner
          error={appError}
          onAction={onErrorAction}
          onDismiss={() => setAppError(null)}
        />
      )}

      {!config.contracts && kind === 'live' && (
        <Panel label='Not live yet'>
          <p className={styles.note}>
            The rails are not on {config.spoke.name} yet. Switch to Mock to explore the UI.
          </p>
        </Panel>
      )}

      {(kind === 'mock' || config.contracts) && screen === 'form' && (
        <>
          <Panel label='1 · Choose' lit={ready}>
            <Segmented
              value={mode}
              onChange={(next) => {
                setMode(next);
                setAmountText('');
                setMinimumText('');
              }}
              options={[
                {value: 'tao', label: 'TAO'},
                {value: 'token', label: 'Subnet'},
                {value: 'basket', label: 'Basket'},
                {value: 'credits', label: 'Credits'},
                {value: 'tusd', label: 'tUSD'},
              ]}
            />
            <ModeFields
              mode={mode}
              tokens={tokens}
              alphaTokens={shownAlpha}
              basketTokens={shownBaskets}
              selling={effectiveSide === 'sell'}
              hideSmall={hideSmall}
              setHideSmall={setHideSmall}
              netuid={netuid}
              setNetuid={setNetuid}
              basketId={basketId}
              setBasketId={setBasketId}
              services={services}
              serviceId={serviceId}
              setServiceId={setServiceId}
              tusdAddress={tusdAddress}
              setTusdAddress={setTusdAddress}
              tusdAccount={tusdAccount}
              config={config}
              account={account}
            />
            {kind === 'live' && token && (mode === 'tao' || mode === 'token' || mode === 'basket') && (
              <WatchToken token={token} label='Add token to wallet' />
            )}
          </Panel>

          {ready && (
            <Panel label={`2 · ${panelLabel(mode)}`} lit={quote.state === 'ready' && !exceeds}>
              <Holdings
                mode={mode}
                token={token}
                holding={holding}
                service={service}
                credits={service ? (credits[serviceKey(service)] ?? null) : null}
                tusd={tusdHeld}
              />
              <CapsMeter caps={caps} />
              <hr className={styles.rule} />
              {mode !== 'credits' && mode !== 'tusd' && (
                <Segmented
                  value={side}
                  onChange={(next) => {
                    setSide(next);
                    setAmountText('');
                  }}
                  options={[
                    {value: 'buy', label: 'Buy'},
                    {value: 'sell', label: 'Sell'},
                  ]}
                />
              )}
              {side === 'sell' &&
                mode !== 'credits' &&
                mode !== 'tusd' &&
                kind === 'live' && rails && account && coins.length > 1 && (
                <div className={styles.field}>
                  <span className={styles.label}>You receive</span>
                  <Segmented
                    value={
                      coins.find((c) => c.address.toLowerCase() === payout?.toLowerCase())
                        ?.address ?? coins[0].address
                    }
                    onChange={(next) => {
                      payoutPicked.current = true;
                      setPayoutState(next);
                    }}
                    options={coins.map((c) => ({value: c.address, label: c.symbol}))}
                  />
                  <span className={styles.note}>
                    Named in the sale itself: no extra transaction.
                  </span>
                </div>
              )}
              <label className={styles.field}>
                <span className={styles.label}>
                  You pay
                  {available !== null && (
                    <button type='button' className={styles.max} onClick={useMax}>
                      Max{' '}
                      {formatAmount(available, effectiveSide === 'buy' ? STABLE_DECIMALS : 9, 4)}
                    </button>
                  )}
                </span>
                <span className={styles.amount}>
                  <input
                    className={styles.input}
                    inputMode='decimal'
                    placeholder='0.00'
                    value={amountText}
                    onChange={(event) => setAmountText(event.target.value)}
                    aria-invalid={exceeds || Boolean(capBlocked)}
                    aria-describedby={capBlocked ? 'cap-reason' : undefined}
                  />
                  <span className={styles.unit}>
                    {effectiveSide === 'buy' ? stableSymbol : (token?.symbol ?? '')}
                  </span>
                </span>
              </label>
              {kind === 'live' && effectiveSide === 'buy' && coins.length > 1 && (
                <Segmented
                  value={coin?.address ?? ''}
                  onChange={(next) => {
                    setCoinAddress(next);
                    setAmountText('');
                  }}
                  options={coins.map((c) => ({value: c.address, label: `Pay with ${c.symbol}`}))}
                />
              )}
              <QuoteBox
                trade={trade}
                quote={quote}
                exceeds={exceeds}
                amountText={amountText}
                least={typedMinimum}
                quoteAge={quoteAge}
              />
              {caps?.blockReason && trade && (
                <p id='cap-reason' className={styles.problem}>
                  {caps.blockReason}
                </p>
              )}
              {trade && quote.state === 'ready' && !exceeds && !capBlocked && (
                <Minimum
                  text={minimumText}
                  onChange={setMinimumText}
                  unit={trade.receiveUnit}
                  usual={lessBps(quote.amountOut, DEFAULT_SLIPPAGE_BPS)}
                  digits={trade.receiveDigits}
                  tooMuch={typedMinimum !== null && typedMinimum > quote.amountOut}
                  bad={badMinimum}
                />
              )}
              <button
                className={styles.primary}
                onClick={connected ? openReview : connectWallet}
                disabled={
                  busy !== null ||
                  !trade ||
                  exceeds ||
                  quote.state !== 'ready' ||
                  badMinimum ||
                  salesOnly ||
                  notInBeta ||
                  Boolean(capBlocked)
                }
              >
                {busy ??
                  (connected
                    ? `Review ${actionLabel(mode, effectiveSide, token)}`
                    : 'Connect wallet to continue')}
              </button>
              {notInBeta && (
                <p className={styles.problem}>
                  This wallet is not in the beta yet. While the bridge is in beta, Bittensor
                  serves only the wallets on its allowlist, and refunds the orders of others.
                </p>
              )}
              {salesOnly && (
                <p className={styles.problem}>
                  {token?.kind === 'basket'
                    ? `${token.name} takes sales only now: its validator left the root network or is kept out of the bridge. You can still sell what you hold.`
                    : token?.closed
                      ? `${token.name}: its subnet was dissolved on Bittensor. You can still sell what you hold.`
                      : `${token?.name} takes sales only now: its pool on Bittensor is too thin. You can still sell what you hold.`}
                </p>
              )}
              {!connected && (
                <p className={styles.note}>
                  Quotes and caps work without a wallet. Connect only when you are ready to sign.
                </p>
              )}
              {owed > ZERO && connected && kind === 'mock' && mock && (
                <button
                  className={styles.ghost}
                  onClick={() =>
                    mock.claim().then(refresh).catch((c) => setAppError(toAppError(c)))
                  }
                >
                  Collect {formatAmount(owed, STABLE_DECIMALS, 2)} {STABLE} from the vault
                </button>
              )}
              {owed > ZERO && connected && kind === 'live' && live.signer && rails && (
                <button
                  className={styles.ghost}
                  onClick={() =>
                    claim(rails, live.signer!)
                      .then(refresh)
                      .catch((c) => setAppError(toAppError(c)))
                  }
                >
                  Collect {formatAmount(owed, STABLE_DECIMALS, 2)} {STABLE} from the vault
                </button>
              )}
            </Panel>
          )}
        </>
      )}

      {screen === 'review' && review && (
        <ReviewScreen
          review={review}
          onBack={() => setScreen('form')}
          onConfirm={() => void submit()}
          busy={busy}
        />
      )}

      {activeOrder && (
        <div ref={trackerRef}>
        <OrderStepper
          order={activeOrder}
          onClose={() => {
            mock?.clearActiveOrder();
            setActiveOrder(null);
          }}
        />
        </div>
      )}

      <OrderHistoryList
        orders={history}
        onSelect={(order) => {
          showTracker.current = true;
          setActiveOrder(order);
        }}
      />

      <TrustPanel config={config} caps={caps} />

      <footer className={styles.buildInfo}>
        <span>
          {config.mode} · bridge {config.hub.bridge} · portal{' '}
          {config.contracts ? short(config.contracts.portal) : '—'}
        </span>
        <a
          className={styles.link}
          href='https://github.com/RaoFoundation/subtensor'
          target='_blank'
          rel='noreferrer'
        >
          Source
        </a>
      </footer>

      <ScenarioPanel
        kind={kind}
        scenarioId={scenarioId}
        scenarios={scenarios}
        onScenario={setScenario}
        onBackend={setBackend}
        pilotEnabled={pilotEnabled}
      />
    </div>
  );
}

function livePendingSteps(stays: string | null): Record<PipelineStep, StepState> {
  return {
    baseTx: 'done',
    confirmations: 'active',
    messageId: 'waiting',
    signerQuorum: 'waiting',
    hubSettlement: 'waiting',
    returnMessage: 'waiting',
    payoutTx: stays ? 'skipped' : 'waiting',
  };
}

/** An order that the wallet has not sent yet: its first transaction waits for the user. */
function liveSigningRecord({
  account,
  stays,
  payLabel,
  receiveLabel,
  config,
}: {
  account: Address;
  stays: string | null;
  payLabel: string;
  receiveLabel: string;
  config: RailsConfig;
}): MockOrderRecord {
  return {
    nonce: '',
    hash: '',
    block: 0,
    messageId: EMPTY_MESSAGE,
    account,
    startedAt: Date.now(),
    finishedAt: null,
    status: 'pending',
    amountOut: null,
    amountOutRaw: null,
    stays,
    payLabel,
    receiveLabel,
    steps: {...livePendingSteps(stays), baseTx: 'active', confirmations: 'waiting'},
    proofs: {
      baseTx: null,
      messageId: null,
      signerQuorum: {collected: 0, threshold: config.signers.threshold, stuck: false},
      hubSettlement: null,
      returnMessage: null,
      payoutTx: null,
    },
    supportId: '',
  };
}

function livePendingOrderRecord({
  sent,
  account,
  quoteOut,
  stays,
  payLabel,
  receiveLabel,
  config,
}: {
  sent: {nonce: bigint; hash: string; block: number};
  account: Address;
  quoteOut: bigint;
  stays: string | null;
  payLabel: string;
  receiveLabel: string;
  config: RailsConfig;
}): MockOrderRecord {
  return {
    nonce: String(sent.nonce),
    hash: sent.hash,
    block: sent.block,
    messageId: EMPTY_MESSAGE,
    account,
    startedAt: Date.now(),
    finishedAt: null,
    status: 'pending',
    amountOut: quoteOut,
    amountOutRaw: quoteOut.toString(),
    stays,
    payLabel,
    receiveLabel,
    steps: livePendingSteps(stays),
    proofs: {
      baseTx: {
        hash: sent.hash,
        url: config.spoke.explorer ? `${config.spoke.explorer}/tx/${sent.hash}` : null,
        label: 'Base tx',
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
    supportId: `live-${sent.nonce}`,
  };
}

function storedToMockRecord(order: StoredOrder, config: RailsConfig): MockOrderRecord {
  const pending = order.status === 'pending';
  const amountOut = order.amountOut ? BigInt(order.amountOut) : null;
  return {
    nonce: order.nonce,
    hash: order.hash,
    block: order.block,
    messageId: (order.messageId as `0x${string}` | undefined) ?? EMPTY_MESSAGE,
    account: order.account,
    startedAt: order.startedAt,
    finishedAt: order.finishedAt,
    status: order.status,
    amountOut,
    amountOutRaw: order.amountOut,
    stays: order.stays,
    payLabel: order.payLabel,
    receiveLabel: order.receiveLabel,
    frozen: order.frozen,
    steps: pending ? livePendingSteps(order.stays) : settledSteps(order.stays, order.status),
    proofs: {
      baseTx: {
        hash: order.hash,
        url: config.spoke.explorer ? `${config.spoke.explorer}/tx/${order.hash}` : null,
        label: 'Base tx',
      },
      messageId: null,
      signerQuorum: {
        collected: config.signers.threshold,
        threshold: config.signers.threshold,
        stuck: false,
      },
      hubSettlement:
        order.status === 'settled' || order.status === 'refunded'
          ? {status: order.status, detail: order.status}
          : null,
      returnMessage: null,
      payoutTx: null,
    },
    supportId: order.supportId,
  };
}

function settledSteps(stays: string | null, status: StoredOrder['status']): Record<PipelineStep, StepState> {
  // History without a Base payout proof only claims hub settlement — not Base delivery.
  const hubDone: StepState =
    status === 'pending' ? 'waiting' : status === 'rejected' || status === 'skipped' ? 'failed' : 'done';
  const awaitsBase = status === 'refunded' || (status === 'settled' && !stays);
  return {
    baseTx: status === 'pending' ? 'waiting' : 'done',
    confirmations: status === 'pending' ? 'waiting' : 'done',
    messageId: status === 'pending' ? 'waiting' : 'done',
    signerQuorum: status === 'pending' ? 'waiting' : 'done',
    hubSettlement: hubDone,
    returnMessage: awaitsBase ? 'waiting' : stays && status === 'settled' ? 'done' : 'waiting',
    payoutTx: stays && status === 'settled' ? 'skipped' : 'waiting',
  };
}

/** Exact destination shown on the review screen (native format). */
function destinationForReview(
  target: Target,
  tusdSs58: string,
): {full: string; kind: string} {
  switch (target.kind) {
    case 'tusd':
      return {
        full: tusdSs58.trim() || target.account,
        kind: 'Bittensor account',
      };
    case 'credits':
      return {full: target.beneficiary, kind: 'Credits beneficiary (your wallet)'};
    case 'stable':
      return {full: target.to, kind: 'USDC recipient'};
    case 'tao':
      return {full: target.to, kind: 'Token recipient'};
    case 'alpha':
      return {full: target.to, kind: 'Token recipient'};
    case 'basket':
      return {full: target.to, kind: 'Token recipient'};
    default: {
      const unknown: never = target;
      return unknown;
    }
  }
}

/** Rebind wallet destinations to the signer session that will pay. */
function retargetForSession(target: Target, account: string): Target {
  switch (target.kind) {
    case 'tusd':
      return target; // destination is a Bittensor account, not the EVM payer
    case 'credits':
      return {...target, beneficiary: account};
    case 'stable':
    case 'tao':
    case 'alpha':
    case 'basket':
      return {...target, to: account};
    default: {
      const unknown: never = target;
      return unknown;
    }
  }
}

function ModeFields(props: {
  mode: Mode;
  tokens: Token[] | null;
  alphaTokens: Token[];
  basketTokens: Token[];
  selling: boolean;
  hideSmall: boolean;
  setHideSmall: (hide: boolean) => void;
  netuid: number | null;
  setNetuid: (n: number) => void;
  basketId: number | null;
  setBasketId: (n: number) => void;
  services: Service[];
  serviceId: string | null;
  setServiceId: (s: string) => void;
  tusdAddress: string;
  setTusdAddress: (s: string) => void;
  tusdAccount: string | null;
  config: RailsConfig;
  account: string | null;
}) {
  const {
    mode,
    tokens,
    alphaTokens,
    basketTokens,
    selling,
    hideSmall,
    setHideSmall,
    netuid,
    setNetuid,
    basketId,
    setBasketId,
    services,
    serviceId,
    setServiceId,
    tusdAddress,
    setTusdAddress,
    tusdAccount,
    config,
    account,
  } = props;

  const smallToggle = selling && (
    <label className={styles.check}>
      <input
        type='checkbox'
        checked={hideSmall}
        onChange={(event) => setHideSmall(event.target.checked)}
      />
      Hide small balances (under 0.01 TAO at the spot price)
    </label>
  );
  const nothingToSell = selling && hideSmall && (
    <>
      <p className={styles.note}>You hold nothing here worth 0.01 TAO or more.</p>
      {smallToggle}
    </>
  );

  if (mode === 'token') {
    if (tokens === null) return <p className={styles.note}>Loading markets…</p>;
    if (alphaTokens.length === 0)
      return nothingToSell || <p className={styles.note}>No subnet has a token on this chain yet.</p>;
    return (
      <>
      {smallToggle}
      <label className={styles.field}>
        <span className={styles.label}>Subnet</span>
        <select
          className={styles.select}
          value={netuid ?? ''}
          onChange={(event) => setNetuid(Number(event.target.value))}
        >
          {alphaTokens.map((option) => (
            <option key={option.netuid} value={option.netuid}>
              {option.symbol} · {option.name} · subnet {option.subnet ?? option.netuid}
              {option.closed ? ' · subnet closed, sales only' : option.salesOnly ? ' · sales only' : ''}
            </option>
          ))}
        </select>
      </label>
      </>
    );
  }
  if (mode === 'tao') {
    return (
      <p className={styles.note}>
        TAO here is a share of TAO staked on Bittensor&rsquo;s root network, lent to the
        leading validators of the subnets. A share is worth more TAO as the stake earns; your
        balance stays the same.
      </p>
    );
  }
  if (mode === 'basket') {
    if (tokens === null) return <p className={styles.note}>Loading baskets…</p>;
    if (basketTokens.length === 0)
      return (
        nothingToSell || (
          <p className={styles.note}>No validator basket has a token on this chain yet.</p>
        )
      );
    const chosen = basketTokens.find((t) => t.netuid === basketId)?.basket ?? null;
    return (
      <>
        {smallToggle}
        <label className={styles.field}>
          <span className={styles.label}>Basket</span>
          <select
            className={styles.select}
            value={basketId ?? ''}
            onChange={(event) => setBasketId(Number(event.target.value))}
          >
            {basketTokens.map((option) => (
              <option key={option.netuid} value={option.netuid}>
                {option.symbol} · {option.name}
              </option>
            ))}
          </select>
        </label>
        <p className={styles.note}>
          A basket is TAO staked with one validator of Bittensor&rsquo;s root network: its
          share of that validator&rsquo;s beta, the alpha that its root dividends buy.
        </p>
        {chosen && (
          <ul className={styles.validators}>
            {chosen.validators.map((validator) => (
              <li key={validator.hotkey}>
                <span>{validator.name || short(validator.hotkey)}</span>
                <span>{(validator.weight * 100).toFixed(0)}%</span>
                <span>{formatAmount(validator.staked, 9, 2)} TAO</span>
              </li>
            ))}
            <li className={styles.validatorsTotal}>
              <span>Holds</span>
              <span />
              <span>
                {formatAmount(chosen.held, 9, 2)} of {formatAmount(chosen.cap, 9, 0)} TAO
              </span>
            </li>
          </ul>
        )}
      </>
    );
  }
  if (mode === 'tusd') {
    return (
      <>
        <label className={styles.field}>
          <span className={styles.label}>Account on Bittensor that receives</span>
          <input
            className={styles.address}
            placeholder='5…'
            spellCheck={false}
            value={tusdAddress}
            onChange={(event) => setTusdAddress(event.target.value)}
            aria-invalid={tusdAddress.trim() !== '' && !tusdAccount}
          />
        </label>
        {tusdAddress.trim() !== '' && !tusdAccount && (
          <p className={styles.problem}>That is not an address of an account on Bittensor.</p>
        )}
        <p className={styles.note}>
          tUSD stays on Bittensor. To bring it back, the account that holds it signs{' '}
          <code>
            rails.bridgeOut({config.hub.bridge}, Tusd, amount, Stable{'{'} to:{' '}
            {account ? short(account) : '0x…'} {'}'}, minOut)
          </code>{' '}
          on Bittensor, for example in Polkadot.js. The way back has a bridge fee too.
        </p>
      </>
    );
  }
  if (services.length === 0) return <p className={styles.note}>No service takes credits here yet.</p>;
  return (
    <label className={styles.field}>
      <span className={styles.label}>Service</span>
      <select
        className={styles.select}
        value={serviceId ?? ''}
        onChange={(event) => setServiceId(event.target.value)}
      >
        {services.map((option) => (
          <option key={serviceKey(option)} value={serviceKey(option)}>
            {option.name} credits · subnet {option.netuid}
          </option>
        ))}
      </select>
    </label>
  );
}

function chosenToken(
  mode: Mode,
  tao: Token | null,
  alphas: Token[],
  baskets: Token[],
  netuid: number | null,
  basket: number | null,
): Token | null {
  switch (mode) {
    case 'tao':
      return tao;
    case 'token':
      return alphas.find((t) => t.netuid === netuid) ?? null;
    case 'basket':
      return baskets.find((t) => t.netuid === basket) ?? null;
    case 'credits':
    case 'tusd':
      return null;
    default: {
      const unknown: never = mode;
      return unknown;
    }
  }
}

function routeTo(token: Token, STABLE: string): string {
  switch (token.kind) {
    case 'tao':
      return `${STABLE} → tUSD → TAO`;
    case 'alpha':
      return `${STABLE} → tUSD → TAO → alpha`;
    case 'basket':
      return `${STABLE} → tUSD → TAO → stake with the basket's validators`;
    default: {
      const unknown: never = token.kind;
      return unknown;
    }
  }
}

function routeFrom(token: Token, STABLE: string): string {
  switch (token.kind) {
    case 'tao':
      return `TAO → tUSD → ${STABLE}`;
    case 'alpha':
      return `alpha → TAO → tUSD → ${STABLE}`;
    case 'basket':
      return `stake → TAO → tUSD → ${STABLE}`;
    default: {
      const unknown: never = token.kind;
      return unknown;
    }
  }
}

/** 0.01 TAO, in rao: below it, a holding is small. */
const SMALL_TAO = BigInt(10_000_000);

/**
 * Whether `token`'s holding is worth at least [`SMALL_TAO`] at the spot price: alpha at
 * its subnet pool's price, the rest at what a share is worth in TAO.
 */
function notSmall(
  token: Token,
  holdings: Record<string, Holding>,
  spot: Record<number, {tao: bigint; alpha: bigint}>,
): boolean {
  const holding = holdings[token.address];
  if (!holding || holding.balance === ZERO) return false;
  const worth = holding.worth ?? holding.balance;
  if (token.kind !== 'alpha') return worth >= SMALL_TAO;
  const pool = spot[token.netuid];
  // Without a price the page cannot tell: it shows the token.
  if (!pool || pool.alpha === ZERO) return true;
  return (worth * pool.tao) / pool.alpha >= SMALL_TAO;
}

function describeTrade(
  mode: Mode,
  side: Side,
  token: Token | null,
  service: Service | null,
  tusdAccount: string | null,
  account: string,
  amountText: string,
  STABLE: string,
  payoutCoin: number,
): Trade | null {
  const paysStable = side === 'buy';
  const amount = parseAmount(amountText, paysStable ? STABLE_DECIMALS : 9);
  if (amount === null || amount === ZERO) return null;
  const amountHub = paysStable ? toHubUnits(amount) : amount;
  const paid = {amountHub, amountWallet: amount};

  if (mode === 'credits') {
    if (!service) return null;
    return {
      ...paid,
      source: {kind: 'stable'},
      target: {
        kind: 'credits',
        netuid: service.netuid,
        service: service.account,
        beneficiary: account,
      },
      payUnit: STABLE,
      receiveUnit: 'credits',
      receiveDigits: 2,
      route: `${STABLE} → tUSD → TAO → alpha → credits`,
      stays: 'credits',
    };
  }
  if (mode === 'tusd') {
    if (!tusdAccount) return null;
    return {
      ...paid,
      source: {kind: 'stable'},
      target: {kind: 'tusd', account: tusdAccount},
      payUnit: STABLE,
      receiveUnit: 'tUSD',
      receiveDigits: 2,
      route: `${STABLE} → tUSD`,
      stays: 'tUSD',
    };
  }
  if (!token) return null;
  if (!paysStable) {
    return {
      ...paid,
      source: sourceOf(token),
      target: {kind: 'stable', to: account, coin: payoutCoin},
      payUnit: token.symbol,
      receiveUnit: STABLE,
      receiveDigits: 2,
      route: routeFrom(token, STABLE),
      stays: null,
    };
  }
  return {
    ...paid,
    source: {kind: 'stable'},
    target: targetOf(token, account),
    payUnit: STABLE,
    receiveUnit: token.symbol,
    receiveDigits: 4,
    route: routeTo(token, STABLE),
    stays: null,
  };
}

function sourceOf(token: Token): Source {
  switch (token.kind) {
    case 'tao':
      return {kind: 'tao'};
    case 'alpha':
      return {kind: 'alpha', netuid: token.netuid};
    case 'basket':
      return {kind: 'basket', basket: token.netuid};
    default: {
      const unknown: never = token.kind;
      return unknown;
    }
  }
}

function targetOf(token: Token, to: string): Target {
  switch (token.kind) {
    case 'tao':
      return {kind: 'tao', to};
    case 'alpha':
      return {kind: 'alpha', netuid: token.netuid, to};
    case 'basket':
      return {kind: 'basket', basket: token.netuid, to};
    default: {
      const unknown: never = token.kind;
      return unknown;
    }
  }
}

function panelLabel(mode: Mode): string {
  switch (mode) {
    case 'credits':
      return 'Buy credits';
    case 'tusd':
      return 'Mint tUSD';
    case 'tao':
    case 'token':
    case 'basket':
      return 'Trade';
    default: {
      const unknown: never = mode;
      return unknown;
    }
  }
}

function actionLabel(mode: Mode, side: Side, token: Token | null): string {
  switch (mode) {
    case 'credits':
      return 'credits';
    case 'tusd':
      return 'tUSD';
    case 'tao':
    case 'token':
    case 'basket':
      return `${side === 'buy' ? 'buy' : 'sell'} ${token?.symbol ?? ''}`.trim();
    default: {
      const unknown: never = mode;
      return unknown;
    }
  }
}

function Panel({label, lit, children}: {label: string; lit?: boolean; children: ReactNode}) {
  return (
    <section className={styles.panel}>
      <div className={styles.bar}>
        <span>{label}</span>
        <span className={clsx(styles.dot, lit && styles.dotLit)} aria-hidden='true' />
      </div>
      <div className={styles.body}>{children}</div>
    </section>
  );
}

function Segmented<T extends string>({
  value,
  options,
  onChange,
}: {
  value: T;
  options: {value: T; label: string}[];
  onChange: (value: T) => void;
}) {
  return (
    <div className={styles.segmented} role='tablist'>
      {options.map((option) => (
        <button
          key={option.value}
          type='button'
          role='tab'
          aria-selected={option.value === value}
          className={clsx(styles.segment, option.value === value && styles.segmentOn)}
          onClick={() => onChange(option.value)}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

function Holdings({
  mode,
  token,
  holding,
  service,
  credits,
  tusd,
}: {
  mode: Mode;
  token: Token | null;
  holding: Holding | null;
  service: Service | null;
  credits: bigint | null;
  tusd: bigint | null;
}) {
  if (mode === 'credits') {
    return (
      <div className={styles.holding}>
        <p className={styles.big}>
          {credits === null ? '—' : formatUnits9(credits, 2)}
          <span className={styles.bigUnit}>credits</span>
        </p>
        <p className={styles.sub}>at {service?.name ?? 'this service'}</p>
      </div>
    );
  }
  if (mode === 'tusd') {
    return (
      <div className={styles.holding}>
        <p className={styles.big}>
          {tusd === null ? '—' : formatUnits9(tusd, 2)}
          <span className={styles.bigUnit}>tUSD</span>
        </p>
        <p className={styles.sub}>on Bittensor at the account you named</p>
      </div>
    );
  }
  if (!token) return null;
  const change =
    holding?.worth != null && holding.principal != null && holding.balance > ZERO
      ? percentChange(holding.principal, holding.worth)
      : null;
  return (
    <div className={styles.holding}>
      <p className={styles.big}>
        {holding ? formatUnits9(holding.balance) : '—'}
        <span className={styles.bigUnit}>{token.symbol}</span>
      </p>
      <p className={styles.sub}>
        {holding?.worth != null
          ? `worth ${formatUnits9(holding.worth)} ${token.kind === 'alpha' ? 'alpha' : 'TAO'}`
          : holding
            ? 'in your wallet'
            : 'in your wallet when connected'}
        {change && (
          <span className={clsx(styles.change, change.startsWith('−') && styles.changeDown)}>
            {change} since bought
          </span>
        )}
      </p>
    </div>
  );
}

function Minimum({
  text,
  onChange,
  unit,
  usual,
  digits,
  tooMuch,
  bad,
}: {
  text: string;
  onChange: (text: string) => void;
  unit: string;
  usual: bigint;
  digits: number;
  tooMuch: boolean;
  bad: boolean;
}) {
  return (
    <>
      <label className={styles.field}>
        <span className={styles.label}>Least you accept · optional</span>
        <span className={styles.amount}>
          <input
            className={styles.input}
            inputMode='decimal'
            placeholder={formatUnits9(usual, digits).replace(/,/g, '')}
            value={text}
            onChange={(event) => onChange(event.target.value)}
            aria-invalid={bad}
          />
          <span className={styles.unit}>{unit}</span>
        </span>
      </label>
      {bad && <p className={styles.problem}>Not an amount.</p>}
      {tooMuch && (
        <p className={styles.note}>
          That is more than Bittensor would deliver now. The hub would undo the trade and return
          what you paid — once signers process it and Base delivers the credit. Any stablecoin the
          vault cannot release yet stays claimable.
        </p>
      )}
    </>
  );
}

function QuoteBox({
  trade,
  quote,
  exceeds,
  amountText,
  least,
  quoteAge,
}: {
  trade: Trade | null;
  quote: QuoteState;
  exceeds: boolean;
  amountText: string;
  least: bigint | null;
  quoteAge: number;
}) {
  if (!trade) {
    return (
      <p className={styles.quoteIdle}>
        {amountText.trim() === '' ? 'Enter an amount to see what you receive.' : 'Not an amount.'}
      </p>
    );
  }
  if (exceeds) return <p className={styles.problem}>That is more than you hold.</p>;
  switch (quote.state) {
    case 'idle':
    case 'loading':
      return <p className={styles.quoteIdle}>Asking Bittensor for a price…</p>;
    case 'refused':
      return <p className={styles.problem}>{explainRefusal(quote.reason)}</p>;
    case 'error':
      return <p className={styles.problem}>No price: {quote.message}</p>;
    case 'ready': {
      const receive = formatUnits9(quote.amountOut, trade.receiveDigits);
      const minimum = formatUnits9(
        least ?? lessBps(quote.amountOut, DEFAULT_SLIPPAGE_BPS),
        trade.receiveDigits,
      );
      return (
        <div className={styles.quote}>
          <p className={styles.row}>
            <span className={styles.label}>You receive</span>
            <span className={styles.value}>
              about {receive} {trade.receiveUnit}
            </span>
          </p>
          <p className={styles.row}>
            <span className={styles.label}>At least</span>
            <span className={styles.value}>
              {minimum} {trade.receiveUnit}
            </span>
          </p>
          <p className={styles.row}>
            <span className={styles.label}>Route</span>
            <span className={styles.value}>{trade.route}</span>
          </p>
          <p className={styles.row}>
            <span className={styles.label}>Bridge fee</span>
            <span className={styles.value}>
              {bridgeFee(trade.source, trade.target, trade.amountHub, quote.amountOut)}
            </span>
          </p>
          <p className={styles.row}>
            <span className={styles.label}>Quote</span>
            <span className={styles.value}>updated {quoteAge}s ago</span>
          </p>
          <p className={styles.note}>
            The protocol pays to carry the order. If the hub settles past your minimum, it undoes
            the trade and returns what you paid — after signer quorum and delivery to Base. A
            stablecoin payment the vault cannot release yet stays claimable.
          </p>
        </div>
      );
    }
    default: {
      const unknown: never = quote;
      return unknown;
    }
  }
}