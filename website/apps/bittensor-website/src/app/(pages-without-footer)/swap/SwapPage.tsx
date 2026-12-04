'use client';

import clsx from 'clsx';
import Link from 'next/link';
import {useMemo, useState} from 'react';
import {AssetPicker} from './components/AssetPicker';
import {Dialog} from './components/Dialog';
import {ArrowDown, Chevron} from './components/icons';
import {OrderTracker} from './components/OrderTracker';
import {TradeDetails} from './components/TradeDetails';
import {DEFAULT_SLIPPAGE_BPS, ORDER_TTL_SECONDS, railsConfig} from './config';
import styles from './page.module.css';
import {accountOf} from './rails/accounts';
import {
  approve,
  claim,
  deposit,
  faucet,
  openRails,
  sell,
  stableOwed,
  type Token,
} from './rails/client';
import {useOrder, usePortfolio, useQuote, useTokens, useTusdBalance} from './rails/hooks';
import {explainRefusal} from './rails/orders';
import {
  exactAmount,
  formatAmount,
  formatUnits9,
  lessBps,
  parseAmount,
  STABLE_DECIMALS,
  ZERO,
} from './rails/units';
import {describe, useWallet} from './rails/useWallet';
import {
  arrivesInWallet,
  assetKey,
  assetName,
  describeTrade,
  STABLE,
  type Asset,
  type Side,
} from './trade';

const FAUCET_AMOUNT = BigInt(1_000) * BigInt(10) ** BigInt(STABLE_DECIMALS);

/**
 * A price does not depend on who receives. Before a wallet is connected, the form asks for
 * a price with this address in the receiver's place. Nothing is ever sent for it.
 */
const NOBODY = '0x000000000000000000000000000000000000dEaD';

/** What the form says to the person: something that went wrong, or something that is done. */
type Message = {text: string; tone: 'bad' | 'good'};

/** What the one button does now. Without `run`, it only says what is missing. */
type Action = {label: string; run: (() => void) | null};

const short = (address: string) => `${address.slice(0, 6)}…${address.slice(-4)}`;

export default function SwapPage() {
  const rails = useMemo(() => openRails(railsConfig), []);
  const wallet = useWallet(railsConfig);
  const {connect: connectWallet, connectLocal} = wallet;
  const tokens = useTokens(rails);
  const portfolio = usePortfolio(rails, wallet.account, tokens);
  const order = useOrder(rails, portfolio.refresh);

  const [side, setSide] = useState<Side>('buy');
  const [chosen, setChosen] = useState<string | null>(null);
  const [tusdAddress, setTusdAddress] = useState('');
  const [amountText, setAmountText] = useState('');
  const [minimumText, setMinimumText] = useState('');
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [dialog, setDialog] = useState<'assets' | 'wallets' | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<Message | null>(null);
  // The token that the newest order buys: the wallet can be asked to show it.
  const [bought, setBought] = useState<Token | null>(null);

  const assets = useMemo<Asset[]>(() => {
    if (!rails) return [];
    return [
      ...(tokens ?? []).map((token): Asset => ({kind: 'token', token})),
      ...railsConfig.services.map((service): Asset => ({kind: 'credits', service})),
      {kind: 'tusd'},
    ];
  }, [rails, tokens]);
  // Until the person chooses, the form is on the first token: canonical TAO.
  const asset =
    assets.find((each) => assetKey(each) === chosen) ?? assets.find(arrivesInWallet) ?? null;
  const token = asset?.kind === 'token' ? asset.token : null;
  // Only a token can be sold. Credits and tUSD stay on Bittensor.
  const selling = side === 'sell' && token !== null;
  const holding = token ? (portfolio.holdings[token.address] ?? null) : null;

  // The account on Bittensor that receives tUSD: what the person pasted, if it is one.
  const tusdAccount = useMemo(() => accountOf(tusdAddress), [tusdAddress]);
  const tusdHeld = useTusdBalance(
    rails,
    asset?.kind === 'tusd' ? tusdAccount : null,
    portfolio.stable,
  );

  const trade = useMemo(
    () =>
      asset
        ? describeTrade(
            selling ? 'sell' : 'buy',
            asset,
            tusdAccount,
            wallet.account ?? NOBODY,
            amountText,
          )
        : null,
    [asset, selling, tusdAccount, wallet.account, amountText],
  );
  const quote = useQuote(
    rails,
    trade?.source ?? null,
    trade?.amountHub ?? null,
    trade?.target ?? null,
  );

  const paying = selling ? (holding?.balance ?? null) : portfolio.stable;
  const payingDecimals = selling ? 9 : STABLE_DECIMALS;
  const exceeds = trade !== null && paying !== null && trade.amountWallet > paying;
  // The least that the person accepts: what they typed, or the price less the usual allowance.
  const minimum = minimumText.trim() === '' ? null : parseAmount(minimumText, 9);
  const badMinimum = minimumText.trim() !== '' && minimum === null;
  // The hub answers in 9 decimals, whatever the asset.
  const received =
    trade && quote.state === 'ready' ? formatUnits9(quote.amountOut, trade.receiveDigits) : null;

  // What the person typed for another amount or another asset no longer holds.
  const edited = () => {
    setMessage(null);
    setMinimumText('');
  };

  const flip = () => {
    setSide(selling ? 'buy' : 'sell');
    setAmountText('');
    edited();
  };

  const pick = (next: Asset) => {
    setChosen(assetKey(next));
    setDialog(null);
    // An amount of one token means nothing for another token.
    if (selling) setAmountText('');
    edited();
  };

  const walletOptions = useMemo(
    () => [
      ...wallet.wallets.map((installed) => ({
        id: installed.id,
        name: installed.name,
        connect: () => connectWallet(installed),
      })),
      ...(railsConfig.local.testKey
        ? [{id: 'local', name: 'Local test account', connect: connectLocal}]
        : []),
    ],
    [wallet.wallets, connectWallet, connectLocal],
  );

  const connect = () => {
    setMessage(null);
    if (walletOptions.length === 0) {
      setMessage({
        text: 'No wallet found in this browser. Install one, such as MetaMask or Coinbase Wallet, and load this page again.',
        tone: 'bad',
      });
    } else if (walletOptions.length === 1) {
      void walletOptions[0].connect();
    } else {
      setDialog('wallets');
    }
  };

  const submit = async () => {
    if (!rails || !wallet.signer || !trade || quote.state !== 'ready' || badMinimum) return;
    const minOut = minimum ?? lessBps(quote.amountOut, DEFAULT_SLIPPAGE_BPS);
    setMessage(null);
    try {
      let sent;
      if (trade.source.kind === 'stable') {
        setBusy('Approve in your wallet');
        await approve(rails, wallet.signer, trade.amountWallet);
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
      order.track(sent, trade.stays);
      setBought(selling || wallet.local ? null : token);
      setAmountText('');
      setMinimumText('');
      portfolio.refresh();
    } catch (cause) {
      setMessage({text: describe(cause), tone: 'bad'});
    } finally {
      setBusy(null);
    }
  };

  const mint = async () => {
    if (!rails || !wallet.signer || !wallet.account) return;
    setBusy('Minting test USDC');
    setMessage(null);
    try {
      // The rig's chain hands out gas on request.
      await rails.spoke.send('anvil_setBalance', [wallet.account, '0x8AC7230489E80000']);
      await faucet(rails, wallet.signer, FAUCET_AMOUNT);
      setMessage({
        text: `${formatAmount(FAUCET_AMOUNT, STABLE_DECIMALS)} test ${STABLE} minted.`,
        tone: 'good',
      });
      portfolio.refresh();
    } catch (cause) {
      setMessage({text: describe(cause), tone: 'bad'});
    } finally {
      setBusy(null);
    }
  };

  const collect = async () => {
    if (!rails || !wallet.signer) return;
    setBusy(`Collecting ${STABLE}`);
    setMessage(null);
    try {
      const before = portfolio.owed;
      await claim(rails, wallet.signer);
      const left = await stableOwed(rails, await wallet.signer.getAddress());
      setMessage(
        left < before
          ? {
              text: `${formatAmount(before - left, STABLE_DECIMALS, 2)} ${STABLE} collected.`,
              tone: 'good',
            }
          : {text: `The vault can release no more ${STABLE} yet. Try again later.`, tone: 'bad'},
      );
      portfolio.refresh();
    } catch (cause) {
      setMessage({text: describe(cause), tone: 'bad'});
    } finally {
      setBusy(null);
    }
  };

  const action: Action = (() => {
    if (!rails) return {label: 'Not live yet', run: null};
    if (busy) return {label: busy, run: null};
    if (!wallet.account) {
      return wallet.connecting
        ? {label: 'Connecting…', run: null}
        : {label: 'Connect wallet', run: connect};
    }
    if (!asset) return {label: 'Loading…', run: null};
    if (asset.kind === 'tusd' && !tusdAccount) {
      return {label: 'Enter a Bittensor address', run: null};
    }
    if (!trade) return {label: 'Enter an amount', run: null};
    if (exceeds) return {label: `Not enough ${trade.payUnit}`, run: null};
    if (badMinimum) return {label: 'Check the least you accept', run: null};
    const label = asset.kind === 'credits' ? 'Buy credits' : 'Swap';
    switch (quote.state) {
      case 'idle':
      case 'loading':
        return {label: 'Getting a price…', run: null};
      case 'refused':
      case 'error':
        return {label, run: null};
      case 'ready':
        return {label, run: submit};
      default: {
        const unknown: never = quote;
        return unknown;
      }
    }
  })();

  // One line under the button: what went wrong, or why the hub would not take the order.
  const refusal = ((): string | null => {
    if (!trade) return null;
    if (quote.state === 'refused') return explainRefusal(quote.reason);
    if (quote.state === 'error') return `No price: ${quote.message}`;
    return null;
  })();
  const line: Message | null =
    message ??
    (wallet.error ? {text: wallet.error, tone: 'bad'} : null) ??
    (refusal ? {text: refusal, tone: 'bad'} : null);

  // What the account has of what it receives, under the amount.
  const receiving = ((): string | null => {
    if (selling) {
      return portfolio.stable === null
        ? null
        : `Balance ${formatAmount(portfolio.stable, STABLE_DECIMALS, 2)}`;
    }
    if (!asset) return null;
    switch (asset.kind) {
      case 'token':
        return holding ? `Balance ${formatUnits9(holding.balance)}` : null;
      case 'credits': {
        const sofar = portfolio.credits[asset.service.account];
        return sofar === undefined ? null : `Bought so far ${formatUnits9(sofar, 2)}`;
      }
      case 'tusd':
        return tusdHeld === null ? null : `Account holds ${formatUnits9(tusdHeld, 2)}`;
      default: {
        const unknown: never = asset;
        return unknown;
      }
    }
  })();

  const stablePill = <Pill name={STABLE} chain={railsConfig.spoke.name} />;
  const assetPill = asset ? (
    <Pill
      name={assetName(asset)}
      chain={arrivesInWallet(asset) ? railsConfig.spoke.name : 'Bittensor'}
      onClick={() => setDialog('assets')}
    />
  ) : rails ? (
    <span className={clsx(styles.pill, styles.pillFixed, styles.pillWaiting)}>…</span>
  ) : (
    // Before the rails are live the form is a picture of itself: it trades nothing.
    <Pill name='TAO' chain={railsConfig.spoke.name} />
  );

  return (
    <div className={styles.page}>
      {railsConfig.notice && (
        <p className={styles.notice} role='note'>
          {railsConfig.notice}
        </p>
      )}
      <h1 className={styles.title}>Bittensor, in the wallet you already have</h1>

      <section className={styles.card} aria-label='Swap'>
        <div className={styles.pair}>
          <div className={styles.box}>
            <div className={styles.boxHead}>
              <label htmlFor='swap-sell'>Sell</label>
              {wallet.account && (
                <span className={styles.account} title={wallet.account}>
                  {short(wallet.account)}
                </span>
              )}
            </div>
            <div className={styles.boxMain}>
              <input
                id='swap-sell'
                className={styles.amountIn}
                inputMode='decimal'
                autoComplete='off'
                placeholder='0'
                value={amountText}
                onChange={(event) => {
                  setAmountText(event.target.value);
                  edited();
                }}
                disabled={!rails}
                aria-invalid={exceeds}
              />
              {selling ? assetPill : stablePill}
            </div>
            <div className={styles.boxFoot}>
              {paying !== null && (
                <>
                  <span>Balance {formatAmount(paying, payingDecimals, selling ? 4 : 2)}</span>
                  <button
                    type='button'
                    className={styles.link}
                    onClick={() => {
                      setAmountText(exactAmount(paying, payingDecimals));
                      edited();
                    }}
                  >
                    Max
                  </button>
                </>
              )}
            </div>
          </div>

          <div className={styles.seam}>
            <button
              type='button'
              className={styles.flip}
              onClick={flip}
              disabled={token === null}
              aria-label='Switch what you sell and what you buy'
            >
              <ArrowDown />
            </button>
          </div>

          <div className={styles.box}>
            <div className={styles.boxHead}>
              <span>Buy</span>
            </div>
            <div className={styles.boxMain}>
              <output
                className={clsx(
                  styles.amountOut,
                  received === null && styles.amountNone,
                  quote.state === 'loading' && styles.amountWaiting,
                )}
                aria-live='polite'
                aria-label='What you receive'
              >
                {received ?? '0'}
              </output>
              {selling ? stablePill : assetPill}
            </div>
            <div className={styles.boxFoot}>{receiving && <span>{receiving}</span>}</div>
          </div>
        </div>

        {asset?.kind === 'tusd' && (
          <div className={styles.box}>
            <div className={styles.boxHead}>
              <label htmlFor='swap-receive-at'>Receive at</label>
            </div>
            <input
              id='swap-receive-at'
              className={styles.address}
              placeholder='An address on Bittensor: 5…'
              spellCheck={false}
              autoComplete='off'
              value={tusdAddress}
              onChange={(event) => {
                setTusdAddress(event.target.value);
                edited();
              }}
              aria-invalid={tusdAddress.trim() !== '' && !tusdAccount}
            />
          </div>
        )}

        <button
          type='button'
          className={styles.primary}
          onClick={action.run ?? undefined}
          disabled={!action.run}
        >
          {action.label}
        </button>

        {line && (
          <p className={clsx(styles.line, styles[line.tone])} role='status'>
            {line.text}
          </p>
        )}
        {!rails && (
          <p className={styles.line}>
            The rails are not on {railsConfig.spoke.name} yet. This page turns on when the portal is
            deployed there.
          </p>
        )}
        {asset?.kind === 'credits' && (
          <p className={styles.line}>
            Credits are spent at the service when you buy them. They cannot be sold or refunded
            afterwards.
          </p>
        )}
        {asset?.kind === 'tusd' && (
          <p className={styles.line}>
            Only the key of that account can move the tUSD.{' '}
            <Link className={styles.link} href='/docs/guides/rails#from-bittensor'>
              How to turn it back into {STABLE}
            </Link>
          </p>
        )}
        {trade && quote.state === 'ready' && (
          <TradeDetails
            trade={trade}
            amountOut={quote.amountOut}
            open={detailsOpen}
            onToggle={() => setDetailsOpen((open) => !open)}
            minimumText={minimumText}
            onMinimum={setMinimumText}
            minimum={minimum}
          />
        )}
      </section>

      {order.progress && (
        <OrderTracker
          progress={order.progress}
          onClose={order.clear}
          watch={
            bought && {
              symbol: bought.symbol,
              run: () => void wallet.watchToken(bought.address, bought.symbol, 9).catch(() => {}),
            }
          }
        />
      )}

      {portfolio.owed > ZERO && (
        <p className={styles.foot}>
          The vault still owes you {formatAmount(portfolio.owed, STABLE_DECIMALS, 2)} {STABLE}. It
          releases at a limited rate.{' '}
          <button type='button' className={styles.link} onClick={collect} disabled={busy !== null}>
            Collect what it can release now
          </button>
        </p>
      )}
      {railsConfig.local.faucet && wallet.account && (
        <p className={styles.foot}>
          <button type='button' className={styles.link} onClick={mint} disabled={busy !== null}>
            Get 1,000 test {STABLE}
          </button>
        </p>
      )}

      {dialog === 'assets' && (
        <AssetPicker
          assets={selling ? assets.filter(arrivesInWallet) : assets}
          chosen={asset ? assetKey(asset) : null}
          holdings={portfolio.holdings}
          credits={portfolio.credits}
          onPick={pick}
          onClose={() => setDialog(null)}
        />
      )}
      {dialog === 'wallets' && (
        <Dialog title='Connect a wallet' onClose={() => setDialog(null)}>
          <ul className={styles.options}>
            {walletOptions.map((option) => (
              <li key={option.id}>
                <button
                  type='button'
                  className={styles.option}
                  onClick={() => {
                    setDialog(null);
                    void option.connect();
                  }}
                >
                  <span className={styles.optionName}>{option.name}</span>
                </button>
              </li>
            ))}
          </ul>
        </Dialog>
      )}
    </div>
  );
}

/**
 * What a box trades: its name, and the chain that it is on. With `onClick` it opens the
 * list to choose another.
 */
function Pill({name, chain, onClick}: {name: string; chain: string; onClick?: () => void}) {
  const text = (
    <span className={styles.pillText}>
      <span className={styles.pillName}>{name}</span>
      <span className={styles.pillChain}>{chain}</span>
    </span>
  );
  if (!onClick) return <span className={clsx(styles.pill, styles.pillFixed)}>{text}</span>;
  return (
    <button type='button' className={styles.pill} onClick={onClick} aria-haspopup='dialog'>
      {text}
      <Chevron />
    </button>
  );
}
