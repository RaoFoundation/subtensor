'use client';

import clsx from 'clsx';
import {useCallback, useEffect, useMemo, useState, type ReactNode} from 'react';
import {DEFAULT_SLIPPAGE_BPS, ORDER_TTL_SECONDS, railsConfig, type Service} from './config';
import {accountOf} from './rails/accounts';
import {
  approve,
  claim,
  deposit,
  faucet,
  openRails,
  sell,
  stableOwed,
  toHubUnits,
  type Holding,
  type Token,
} from './rails/client';
import {
  useElapsed,
  useOrder,
  usePortfolio,
  useQuote,
  useTokens,
  useTusdBalance,
  type OrderProgress,
  type QuoteState,
} from './rails/hooks';
import {explainRefusal, type Source, type Target} from './rails/orders';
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
import {describe, useWallet} from './rails/useWallet';
import styles from './page.module.css';

const STABLE = 'USDC';
const FAUCET_AMOUNT = BigInt(1_000) * BigInt(10) ** BigInt(STABLE_DECIMALS);

/** What the person is here for. */
type Mode = 'token' | 'tao' | 'basket' | 'credits' | 'tusd';
type Side = 'buy' | 'sell';

type LogLine = {at: number; text: string; tone: 'plain' | 'good' | 'bad'};

/** One trade, as the form describes it: what is paid, and what the hub is asked for. */
type Trade = {
  source: Source;
  target: Target;
  /** What is paid, in the hub's 9 decimals. */
  amountHub: bigint;
  /** What is paid, in the units the wallet moves. */
  amountWallet: bigint;
  payUnit: string;
  receiveUnit: string;
  /** How to show what is received: the hub answers in 9 decimals. */
  receiveDigits: number;
  route: string;
  /**
   * What the order leaves on Bittensor and does not pay out to the wallet: "credits" or
   * "tUSD". `null` for a trade that ends with a payment to the wallet.
   */
  stays: string | null;
};

const short = (address: string) => `${address.slice(0, 6)}…${address.slice(-4)}`;

export default function SwapPage() {
  const rails = useMemo(() => openRails(railsConfig), []);
  const wallet = useWallet(railsConfig);
  const tokens = useTokens(rails);
  const portfolio = usePortfolio(rails, wallet.account, tokens);
  const order = useOrder(rails, portfolio.refresh);

  const [mode, setMode] = useState<Mode>('token');
  const [side, setSide] = useState<Side>('buy');
  const [netuid, setNetuid] = useState<number | null>(null);
  const [basketId, setBasketId] = useState<number | null>(null);
  const [serviceAccount, setServiceAccount] = useState<string | null>(null);
  const [tusdAddress, setTusdAddress] = useState('');
  const [amountText, setAmountText] = useState('');
  const [minimumText, setMinimumText] = useState('');
  const [busy, setBusy] = useState<string | null>(null);
  const [log, setLog] = useState<LogLine[]>([]);

  const say = useCallback((text: string, tone: LogLine['tone'] = 'plain') => {
    setLog((lines) => [{at: Date.now(), text, tone}, ...lines].slice(0, 40));
  }, []);

  const alphaTokens = useMemo(() => (tokens ?? []).filter((t) => t.kind === 'alpha'), [tokens]);
  const basketTokens = useMemo(() => (tokens ?? []).filter((t) => t.kind === 'basket'), [tokens]);
  const taoToken = useMemo(() => (tokens ?? []).find((t) => t.kind === 'tao') ?? null, [tokens]);
  const services = railsConfig.services;

  // Start on the first market, the first basket and the first service.
  useEffect(() => {
    if (netuid === null && alphaTokens.length > 0) setNetuid(alphaTokens[0].netuid);
  }, [alphaTokens, netuid]);
  useEffect(() => {
    if (basketId === null && basketTokens.length > 0) setBasketId(basketTokens[0].netuid);
  }, [basketTokens, basketId]);
  useEffect(() => {
    if (serviceAccount === null && services.length > 0) setServiceAccount(services[0].account);
  }, [services, serviceAccount]);

  const token = chosenToken(mode, taoToken, alphaTokens, basketTokens, netuid, basketId);
  const service: Service | null = services.find((s) => s.account === serviceAccount) ?? null;
  const holding: Holding | null = token ? (portfolio.holdings[token.address] ?? null) : null;
  // Credits and tUSD are bought here, and not sold: they stay on Bittensor.
  const effectiveSide: Side = mode === 'credits' || mode === 'tusd' ? 'buy' : side;
  // The account on Bittensor that receives tUSD: what the person pasted, if it is one.
  const tusdAccount = useMemo(() => accountOf(tusdAddress), [tusdAddress]);
  const tusdHeld = useTusdBalance(rails, mode === 'tusd' ? tusdAccount : null, portfolio.stable);

  const trade = useMemo(
    () =>
      describeTrade(mode, effectiveSide, token, service, tusdAccount, wallet.account, amountText),
    [mode, effectiveSide, token, service, tusdAccount, wallet.account, amountText],
  );
  const quote = useQuote(
    rails,
    trade?.source ?? null,
    trade?.amountHub ?? null,
    trade?.target ?? null,
  );

  const available = effectiveSide === 'buy' ? portfolio.stable : holding ? holding.balance : null;
  const exceeds = trade !== null && available !== null && trade.amountWallet > available;
  // The least that the person accepts: what they typed, or the quote less the default.
  const typedMinimum = minimumText.trim() === '' ? null : parseAmount(minimumText, 9);
  const badMinimum = minimumText.trim() !== '' && typedMinimum === null;
  const ready = Boolean(mode === 'credits' ? service : mode === 'tusd' ? tusdAccount : token);

  const submit = async () => {
    if (!rails || !wallet.signer || !trade || quote.state !== 'ready' || badMinimum) return;
    const minOut = typedMinimum ?? lessBps(quote.amountOut, DEFAULT_SLIPPAGE_BPS);
    try {
      let sent;
      if (trade.source.kind === 'stable') {
        setBusy('Approve in your wallet');
        if (await approve(rails, wallet.signer, trade.amountWallet)) {
          say(`The vault may take ${formatAmount(trade.amountWallet, STABLE_DECIMALS)} ${STABLE}.`);
        }
        setBusy('Confirm in your wallet');
        sent = await deposit(
          rails,
          wallet.signer,
          trade.amountWallet,
          trade.target,
          minOut,
          ORDER_TTL_SECONDS,
        );
      } else if (token) {
        setBusy('Confirm in your wallet');
        sent = await sell(
          rails,
          wallet.signer,
          token,
          trade.amountWallet,
          trade.target,
          minOut,
          ORDER_TTL_SECONDS,
        );
      } else {
        return;
      }
      say(`Order ${sent.nonce} is on its way to Bittensor.`, 'good');
      order.track(sent, trade.stays);
      setAmountText('');
      setMinimumText('');
      portfolio.refresh();
    } catch (cause) {
      say(describe(cause), 'bad');
    } finally {
      setBusy(null);
    }
  };

  const mint = async () => {
    if (!rails || !wallet.signer || !wallet.account) return;
    setBusy('Minting test USDC');
    try {
      // The rig's chain hands out gas on request.
      await rails.spoke.send('anvil_setBalance', [wallet.account, '0x8AC7230489E80000']);
      await faucet(rails, wallet.signer, FAUCET_AMOUNT);
      say(`${formatAmount(FAUCET_AMOUNT, STABLE_DECIMALS)} test ${STABLE} minted.`, 'good');
      portfolio.refresh();
    } catch (cause) {
      say(describe(cause), 'bad');
    } finally {
      setBusy(null);
    }
  };

  const collect = async () => {
    if (!rails || !wallet.signer) return;
    setBusy(`Collecting ${STABLE}`);
    try {
      const before = portfolio.owed;
      await claim(rails, wallet.signer);
      const left = await stableOwed(rails, await wallet.signer.getAddress());
      say(
        left < before
          ? `${formatAmount(before - left, STABLE_DECIMALS, 2)} ${STABLE} collected.`
          : `The vault can release no more ${STABLE} yet. Try again later.`,
        left < before ? 'good' : 'bad',
      );
      portfolio.refresh();
    } catch (cause) {
      say(describe(cause), 'bad');
    } finally {
      setBusy(null);
    }
  };

  const useMax = () => {
    if (available === null) return;
    setAmountText(exactAmount(available, effectiveSide === 'buy' ? STABLE_DECIMALS : 9));
  };

  const connected = Boolean(wallet.account);

  return (
    <div className={styles.page}>
      {railsConfig.notice && (
        <p className={styles.notice} role='note'>
          {railsConfig.notice}
        </p>
      )}
      <header className={styles.intro}>
        <p className={styles.eyebrow}>Canonical rails · {railsConfig.spoke.name}</p>
        <h1 className={styles.title}>Bittensor, in the wallet you already have</h1>
        <p className={styles.lede}>
          Pay with {STABLE} on {railsConfig.spoke.name}. Get TAO, a subnet&rsquo;s alpha token, a
          share of a validator basket or service credits. Every token is backed on Bittensor, and
          sells back for {STABLE}. You need {STABLE} and the gas of your own transaction: the bridge
          charges nothing.
        </p>
      </header>

      {!rails && (
        <Panel label='Not live yet'>
          <p className={styles.note}>
            The rails are not on {railsConfig.spoke.name} yet. This page turns on when the portal is
            deployed there.
          </p>
        </Panel>
      )}

      {rails && (
        <Panel label='1 · Wallet' lit={connected}>
          {connected && wallet.account ? (
            <>
              <Row label={wallet.local ? 'Local test account' : 'Account'}>
                <span title={wallet.account}>{short(wallet.account)}</span>
              </Row>
              <Row label={STABLE}>
                {portfolio.stable === null
                  ? '…'
                  : formatAmount(portfolio.stable, STABLE_DECIMALS, 2)}
              </Row>
              {portfolio.owed > ZERO && (
                <>
                  <Row label='Still to come'>
                    {formatAmount(portfolio.owed, STABLE_DECIMALS, 2)}
                  </Row>
                  <p className={styles.note}>
                    The vault releases {STABLE} at a limited rate. The rest of your payment is yours
                    and waits there.
                  </p>
                  <button className={styles.ghost} onClick={collect} disabled={busy !== null}>
                    Collect what the vault can release now
                  </button>
                </>
              )}
              {railsConfig.local.faucet && (
                <button className={styles.ghost} onClick={mint} disabled={busy !== null}>
                  Get 1,000 test {STABLE}
                </button>
              )}
            </>
          ) : (
            <>
              {wallet.wallets.map((installed) => (
                <button
                  key={installed.id}
                  className={styles.primary}
                  onClick={() => wallet.connect(installed)}
                  disabled={wallet.connecting}
                >
                  {wallet.connecting ? 'Connecting…' : `Connect ${installed.name}`}
                </button>
              ))}
              {railsConfig.local.testKey && (
                <button className={styles.ghost} onClick={wallet.connectLocal}>
                  Use the local test account
                </button>
              )}
              <p className={styles.note}>
                {wallet.wallets.length > 0
                  ? `Your wallet switches to ${railsConfig.spoke.name}.`
                  : 'You need a wallet in this browser, such as MetaMask or Coinbase Wallet.'}
              </p>
            </>
          )}
          {wallet.error && <p className={styles.problem}>{wallet.error}</p>}
        </Panel>
      )}

      {rails && connected && (
        <Panel label='2 · Choose' lit={ready}>
          <Segmented
            value={mode}
            onChange={(next) => {
              setMode(next);
              setAmountText('');
              setMinimumText('');
            }}
            options={[
              {value: 'token', label: 'Subnet token'},
              {value: 'tao', label: 'TAO'},
              {value: 'basket', label: 'Basket'},
              {value: 'credits', label: 'Credits'},
              {value: 'tusd', label: 'tUSD'},
            ]}
          />
          {mode === 'token' &&
            (tokens === null ? (
              <p className={styles.note}>Loading the tokens…</p>
            ) : alphaTokens.length === 0 ? (
              <p className={styles.note}>No subnet has a token on this chain yet.</p>
            ) : (
              <label className={styles.field}>
                <span className={styles.label}>Subnet</span>
                <select
                  className={styles.select}
                  value={netuid ?? ''}
                  onChange={(event) => {
                    setNetuid(Number(event.target.value));
                    setAmountText('');
                  }}
                >
                  {alphaTokens.map((option) => (
                    <option key={option.netuid} value={option.netuid}>
                      {option.symbol} · {option.name} · subnet {option.netuid}
                    </option>
                  ))}
                </select>
              </label>
            ))}
          {mode === 'tao' && (
            <p className={styles.note}>
              One TAO here is one TAO held in reserve on Bittensor. It is the way into every subnet.
            </p>
          )}
          {mode === 'basket' &&
            (tokens === null ? (
              <p className={styles.note}>Loading the tokens…</p>
            ) : basketTokens.length === 0 ? (
              <p className={styles.note}>No validator basket has a token on this chain yet.</p>
            ) : (
              <>
                <label className={styles.field}>
                  <span className={styles.label}>Basket</span>
                  <select
                    className={styles.select}
                    value={basketId ?? ''}
                    onChange={(event) => {
                      setBasketId(Number(event.target.value));
                      setAmountText('');
                    }}
                  >
                    {basketTokens.map((option) => (
                      <option key={option.netuid} value={option.netuid}>
                        {option.symbol} · {option.name}
                      </option>
                    ))}
                  </select>
                </label>
                <p className={styles.note}>
                  A basket is TAO staked with several validators of Bittensor&rsquo;s root network.
                  One token is one share: it grows in worth as the stake earns.
                </p>
              </>
            ))}
          {mode === 'tusd' && (
            <>
              <label className={styles.field}>
                <span className={styles.label}>Account on Bittensor that receives</span>
                <input
                  className={styles.address}
                  placeholder='5…'
                  spellCheck={false}
                  value={tusdAddress}
                  onChange={(event) => {
                    setTusdAddress(event.target.value);
                    setAmountText('');
                  }}
                  aria-invalid={tusdAddress.trim() !== '' && !tusdAccount}
                />
              </label>
              {tusdAddress.trim() !== '' && !tusdAccount && (
                <p className={styles.problem}>That is not an address of an account on Bittensor.</p>
              )}
              <p className={styles.note}>
                tUSD is the dollar of the rails on Bittensor: one tUSD for each {STABLE} that the
                vault holds. Only the key of the account that you name can move it. That account
                turns it back into {STABLE} with a call on Bittensor:{' '}
                <code>
                  btcli bridge exit --bridge {railsConfig.hub.bridge} --pay-with tusd --receive
                  stable --amount … --to-address {wallet.account ? short(wallet.account) : '0x…'}
                </code>
              </p>
            </>
          )}
          {mode === 'credits' &&
            (services.length === 0 ? (
              <p className={styles.note}>No service takes credits here yet.</p>
            ) : (
              <label className={styles.field}>
                <span className={styles.label}>Service</span>
                <select
                  className={styles.select}
                  value={serviceAccount ?? ''}
                  onChange={(event) => {
                    setServiceAccount(event.target.value);
                    setAmountText('');
                  }}
                >
                  {services.map((option) => (
                    <option key={option.account} value={option.account}>
                      {option.name} credits · subnet {option.netuid}
                    </option>
                  ))}
                </select>
              </label>
            ))}
        </Panel>
      )}

      {rails && connected && ready && (
        <Panel label={`3 · ${panelLabel(mode)}`} lit={quote.state === 'ready' && !exceeds}>
          <Holdings
            mode={mode}
            token={token}
            holding={holding}
            service={service}
            credits={service ? (portfolio.credits[service.account] ?? null) : null}
            tusd={tusdHeld}
          />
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
          <label className={styles.field}>
            <span className={styles.label}>
              You pay
              {available !== null && (
                <button type='button' className={styles.max} onClick={useMax}>
                  Max {formatAmount(available, effectiveSide === 'buy' ? STABLE_DECIMALS : 9, 4)}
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
                aria-invalid={exceeds}
              />
              <span className={styles.unit}>
                {effectiveSide === 'buy' ? STABLE : (token?.symbol ?? '')}
              </span>
            </span>
          </label>
          <QuoteBox
            trade={trade}
            quote={quote}
            exceeds={exceeds}
            amountText={amountText}
            least={typedMinimum}
          />
          {trade && quote.state === 'ready' && !exceeds && (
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
            onClick={submit}
            disabled={busy !== null || !trade || exceeds || quote.state !== 'ready' || badMinimum}
          >
            {busy ?? actionLabel(mode, effectiveSide, token)}
          </button>
          {mode === 'credits' && (
            <p className={styles.note}>
              One credit is one dollar of the subnet&rsquo;s alpha, burned at the service. Credits
              are spent when you buy them: they belong to your address on {railsConfig.spoke.name}{' '}
              at this service, and cannot be sold or refunded afterwards.
            </p>
          )}
          {token && !wallet.local && (
            <button
              className={styles.ghost}
              onClick={() => wallet.watchToken(token.address, token.symbol, 9).catch(() => {})}
            >
              Watch {token.symbol} in your wallet
            </button>
          )}
        </Panel>
      )}

      {order.progress && <Tracker progress={order.progress} onClose={order.clear} />}

      {log.length > 0 && (
        <ol className={styles.log} aria-live='polite'>
          {log.map((line) => (
            <li key={`${line.at}-${line.text}`} className={styles[line.tone]}>
              <time>{new Date(line.at).toLocaleTimeString()}</time>
              {line.text}
            </li>
          ))}
        </ol>
      )}
    </div>
  );
}

/** The token that the form is about, if its mode is about one. */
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
      return alphas.find((token) => token.netuid === netuid) ?? null;
    case 'basket':
      return baskets.find((token) => token.netuid === basket) ?? null;
    case 'credits':
    case 'tusd':
      return null;
    default: {
      const unknown: never = mode;
      return unknown;
    }
  }
}

/** How an order for `token` goes through the hub, from the stablecoin. */
function routeTo(token: Token): string {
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

function routeFrom(token: Token): string {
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

/** Reads the form into a trade, or `null` while it does not describe one. */
function describeTrade(
  mode: Mode,
  side: Side,
  token: Token | null,
  service: Service | null,
  tusdAccount: string | null,
  account: string | null,
  amountText: string,
): Trade | null {
  if (!account) return null;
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
      target: {kind: 'stable', to: account},
      payUnit: token.symbol,
      receiveUnit: STABLE,
      receiveDigits: 2,
      route: routeFrom(token),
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
    route: routeTo(token),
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
      return 'Buy credits';
    case 'tusd':
      return 'Mint tUSD';
    case 'tao':
    case 'token':
    case 'basket':
      return `${side === 'buy' ? 'Buy' : 'Sell'} ${token?.symbol ?? ''}`.trim();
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

function Row({label, children}: {label: string; children: ReactNode}) {
  return (
    <p className={styles.row}>
      <span className={styles.label}>{label}</span>
      <span className={styles.value}>{children}</span>
    </p>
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
          {credits === null ? '…' : formatUnits9(credits, 2)}
          <span className={styles.bigUnit}>credits</span>
        </p>
        <p className={styles.sub}>spent at {service?.name ?? 'this service'} for your address</p>
      </div>
    );
  }
  if (mode === 'tusd') {
    return (
      <div className={styles.holding}>
        <p className={styles.big}>
          {tusd === null ? '…' : formatUnits9(tusd, 2)}
          <span className={styles.bigUnit}>tUSD</span>
        </p>
        <p className={styles.sub}>at the account that you named, on Bittensor</p>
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
        {holding ? formatUnits9(holding.balance) : '…'}
        <span className={styles.bigUnit}>{token.symbol}</span>
      </p>
      {token.kind === 'tao' ? (
        <p className={styles.sub}>in your wallet, each backed by one TAO on Bittensor</p>
      ) : (
        <p className={styles.sub}>
          {holding?.worth != null
            ? `worth ${formatUnits9(holding.worth)} ${token.kind === 'alpha' ? 'alpha' : 'TAO'}`
            : 'in your wallet'}
          {change && (
            <span className={clsx(styles.change, change.startsWith('−') && styles.changeDown)}>
              {change} since bought
            </span>
          )}
        </p>
      )}
    </div>
  );
}

/**
 * The least that the person accepts for the order. Empty, it is the quote less the usual
 * allowance for a moving price. A minimum above the quote is how to see a refund.
 */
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
          That is more than Bittensor would deliver now. It will undo the order and return exactly
          what you paid: this is how to see a refund.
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
}: {
  trade: Trade | null;
  quote: QuoteState;
  exceeds: boolean;
  amountText: string;
  /** The least that the person typed, or `null`: the quote less the usual allowance. */
  least: bigint | null;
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
      // The hub answers in 9 decimals, whatever the asset.
      const receive = formatUnits9(quote.amountOut, trade.receiveDigits);
      const minimum = formatUnits9(
        least ?? lessBps(quote.amountOut, DEFAULT_SLIPPAGE_BPS),
        trade.receiveDigits,
      );
      return (
        <div className={styles.quote}>
          <Row label='You receive'>
            about {receive} {trade.receiveUnit}
          </Row>
          <Row label='At least'>
            {minimum} {trade.receiveUnit}
          </Row>
          <Row label='Route'>{trade.route}</Row>
          <Row label='Bridge fee'>None</Row>
          <p className={styles.note}>
            The protocol pays to carry the order. If the price moves past the minimum, the order is
            undone and you get back exactly what you paid.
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

type StepState = 'done' | 'active' | 'waiting' | 'failed';

/** The mark before a step: a tick, a cross, or a dot. Drawn, so that no font is needed. */
function StepMark({state}: {state: StepState}) {
  const stroke = {
    fill: 'none',
    stroke: 'currentColor',
    strokeWidth: 1.6,
    strokeLinecap: 'square' as const,
  };
  return (
    <svg className={styles.glyph} viewBox='0 0 12 12' aria-hidden='true'>
      {state === 'done' && <path d='M2 6.5 5 9.5 10 3' {...stroke} />}
      {state === 'failed' && <path d='M3 3 9 9M9 3 3 9' {...stroke} />}
      {(state === 'active' || state === 'waiting') && (
        <circle cx='6' cy='6' r='2.5' fill='currentColor' />
      )}
    </svg>
  );
}

function Tracker({progress, onClose}: {progress: OrderProgress; onClose: () => void}) {
  const elapsed = useElapsed(progress.startedAt, progress.finishedAt);
  const {status, answer, stays} = progress;
  const hubDone = status !== 'pending';
  const refused = status === 'refunded' || status === 'rejected' || status === 'skipped';
  const paid = answer !== null;

  const hubLabel = (() => {
    switch (status) {
      case 'pending':
        return 'Bittensor settles the order';
      case 'settled':
        return 'Settled on Bittensor';
      case 'refunded':
        return 'Bittensor could not settle it: a refund is on its way';
      case 'rejected':
      case 'skipped':
        return 'Bittensor did not take the order';
      default: {
        const unknown: never = status;
        return unknown;
      }
    }
  })();

  const steps: {label: string; state: StepState; detail?: string}[] = [
    {label: 'Sent from your wallet', state: 'done', detail: `order ${progress.sent.nonce}`},
    {
      label: hubLabel,
      state: !hubDone ? 'active' : refused ? 'failed' : 'done',
      detail:
        status === 'settled' && progress.amountOut !== null && stays
          ? `${formatUnits9(progress.amountOut, 2)} ${stays}`
          : undefined,
    },
  ];
  if (!stays || status === 'refunded') {
    steps.push({
      label: answer?.refund
        ? 'Refunded to your wallet'
        : paid
          ? 'Paid to your wallet'
          : status === 'refunded'
            ? 'The refund arrives'
            : 'The payment arrives',
      state: paid ? 'done' : hubDone ? 'active' : 'waiting',
      detail: answer && !answer.refund ? undefined : answer ? 'exactly what you paid' : undefined,
    });
  }

  return (
    <section className={styles.panel} aria-live='polite'>
      <div className={styles.bar}>
        <span>Order</span>
        <span className={styles.value}>
          {elapsed}s
          {progress.finishedAt !== null && (
            <button type='button' className={styles.close} onClick={onClose}>
              Close
            </button>
          )}
        </span>
      </div>
      <div className={styles.body}>
        <ol className={styles.steps}>
          {steps.map((step) => (
            <li key={step.label} className={clsx(styles.step, styles[step.state])}>
              <StepMark state={step.state} />
              <span className={styles.stepLabel}>{step.label}</span>
              {step.detail && <span className={styles.stepDetail}>{step.detail}</span>}
            </li>
          ))}
        </ol>
        {progress.finishedAt === null && (
          <p className={styles.note}>
            Messages between the chains take a minute or two. You can leave this page: the order
            completes on its own.
          </p>
        )}
      </div>
    </section>
  );
}
