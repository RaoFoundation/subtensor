'use client';

import {useEffect, useState} from 'react';
import {
  useAccount,
  useConnect,
  useDisconnect,
  useSwitchChain,
  useBalance,
  type Connector,
} from 'wagmi';
import {Contract} from 'ethers';
import {isUnauthorized} from '../rails/authorize';
import {useLiveSigner} from '../rails/useLiveSigner';
import {stablesOf, type RailsConfig} from '../config';
import styles from '../page.module.css';

const DRIP = ['function drip()', 'error TooSoon(uint256 next)'];
const MINT = ['function mint(address to, uint256 amount)'];

/** Where the faucet's request is: the coin it is for and how far it got. */
type Faucet = {
  symbol: string;
  phase: 'signing' | 'sending' | 'arrived' | 'failed';
  problem?: string;
};

/** Why a faucet request failed, in words. */
function faucetProblem(symbol: string, error: unknown): string {
  const e = error as {
    code?: unknown;
    revert?: {name?: string};
    message?: string;
    shortMessage?: string;
  };
  if (e.revert?.name === 'TooSoon' || /TooSoon/.test(e.message ?? '')) {
    return `The ${symbol} faucet gives once an hour. Try again later.`;
  }
  if (e.code === 'ACTION_REJECTED' || e.code === 4001) return 'You declined in the wallet.';
  if (e.code === 'INSUFFICIENT_FUNDS' || /insufficient funds/i.test(e.message ?? '')) {
    return 'Not enough ETH for gas. Get some test ETH first.';
  }
  if (isUnauthorized(error) || isUnauthorized((error as {info?: {error?: unknown}}).info?.error)) {
    return 'Your wallet has not let this page use the account. Disconnect here and connect again.';
  }
  return `The ${symbol} faucet failed: ${(e.shortMessage ?? e.message ?? 'unknown error').split('\n')[0]}`;
}

/**
 * The connectors that can work in this browser. A wallet extension that announces itself
 * (EIP-6963) is a connector of its own; the generic one works only if the page has
 * `window.ethereum`, and is left out when a wallet announced itself.
 */
function usable(connectors: readonly Connector[]): Connector[] {
  const unique = connectors.filter(
    (connector, index, all) => all.findIndex((c) => c.id === connector.id) === index,
  );
  const announced = unique.some((c) => c.type === 'injected' && c.id !== 'injected');
  const hasEthereum =
    typeof window !== 'undefined' && Boolean((window as {ethereum?: unknown}).ethereum);
  return unique.filter((c) => c.id !== 'injected' || (hasEthereum && !announced));
}

/** What a failed connection means, in words a person can act on. */
function connectProblem(error: Error): string {
  if (/provider not found/i.test(error.message) || error.name === 'ProviderNotFoundError') {
    return 'No wallet found in this browser. Install a wallet extension such as MetaMask, or open this page in your wallet app’s browser.';
  }
  if (/rejected|denied/i.test(error.message)) return 'The wallet declined the connection.';
  return 'The wallet could not connect. Try again, or try another wallet.';
}

const short = (address: string) => `${address.slice(0, 6)}…${address.slice(-4)}`;

/** Mock-mode connect controls. */
export function MockConnectBar({
  config,
  account,
  phase,
  chainId,
  usdcLabel,
  ethLabel,
  onConnect,
  onReject,
  onWrongNetwork,
  onSwitch,
  onDisconnect,
  faucet,
  onFaucet,
}: {
  config: RailsConfig;
  account: string | null;
  phase: string;
  chainId: number;
  usdcLabel: string | null;
  ethLabel: string | null;
  onConnect: () => void;
  onReject: () => void;
  onWrongNetwork: () => void;
  onSwitch: () => void;
  onDisconnect: () => void;
  faucet: boolean;
  onFaucet: () => void;
}) {
  const wrong = phase === 'wrong-network' || (Boolean(account) && chainId !== config.spoke.chainId);
  if (!account || phase === 'disconnected' || phase === 'rejected') {
    return (
      <div className={styles.connectBar}>
        <button
          type='button'
          className={styles.primary}
          onClick={onConnect}
          disabled={phase === 'connecting'}
        >
          {phase === 'connecting' ? 'Connecting…' : 'Connect wallet'}
        </button>
        <button type='button' className={styles.ghost} onClick={onReject}>
          Simulate reject
        </button>
        <p className={styles.note}>
          Mock wallet with reconnect, reject, wrong-network and disconnect. Live mode uses wagmi +
          WalletConnect.
        </p>
      </div>
    );
  }

  return (
    <div className={styles.connectBar}>
      {wrong ? (
        <div className={styles.wrongNet} role='status'>
          <p className={styles.problem}>Wrong network. This bridge needs {config.spoke.name}.</p>
          <button type='button' className={styles.primary} onClick={onSwitch}>
            Switch to {config.spoke.name}
          </button>
        </div>
      ) : (
        <>
          <div className={styles.accountChip}>
            <span title={account}>{short(account)}</span>
            {usdcLabel && <span>{usdcLabel} USDC</span>}
            {ethLabel && <span>{ethLabel} ETH</span>}
          </div>
          <div className={styles.chipRow}>
            <button
              type='button'
              className={styles.ghost}
              onClick={() => navigator.clipboard?.writeText(account)}
            >
              Copy
            </button>
            {config.spoke.explorer && (
              <a
                className={styles.ghost}
                href={`${config.spoke.explorer}/address/${account}`}
                target='_blank'
                rel='noreferrer'
                title='Your address and its transactions on the block explorer'
              >
                My transactions ↗
              </a>
            )}
            <button type='button' className={styles.ghost} onClick={onWrongNetwork}>
              Fake wrong net
            </button>
            <button type='button' className={styles.ghost} onClick={onDisconnect}>
              Disconnect
            </button>
            {faucet && (
              <button type='button' className={styles.ghost} onClick={onFaucet}>
                Get test USDC
              </button>
            )}
          </div>
        </>
      )}
    </div>
  );
}

/** Live wagmi connect modal: installed wallets + WalletConnect when configured. */
export function LiveConnectBar({config}: {config: RailsConfig}) {
  const {address, chain, isConnected, isConnecting, isReconnecting} = useAccount();
  const {connectors, connect, isPending, error} = useConnect();
  const {disconnect} = useDisconnect();
  const {switchChain} = useSwitchChain();
  const {data: eth} = useBalance({address});
  const [open, setOpen] = useState(false);
  const wrong = isConnected && chain && chain.id !== config.spoke.chainId;
  const hasWc = Boolean(process.env.NEXT_PUBLIC_WALLETCONNECT_PROJECT_ID);
  // A test deployment's stablecoins have faucets: one mints to anyone, one drips hourly.
  // They are sent through the same signer as orders, which re-authorizes a lapsed wallet.
  const {signer} = useLiveSigner();
  const [faucet, setFaucet] = useState<Faucet | null>(null);
  const minting = faucet?.phase === 'signing' || faucet?.phase === 'sending';
  const faucets = config.contracts ? stablesOf(config).filter((coin) => coin.faucet) : [];
  const ask = async (coin: (typeof faucets)[number]) => {
    if (!signer || !address) return;
    setFaucet({symbol: coin.symbol, phase: 'signing'});
    try {
      const tx =
        coin.faucet === 'mint'
          ? await new Contract(coin.address, MINT, signer).mint(
              address,
              BigInt(1_000) * BigInt(10) ** BigInt(coin.decimals),
            )
          : await new Contract(coin.faucet as string, DRIP, signer).drip();
      setFaucet({symbol: coin.symbol, phase: 'sending'});
      await tx.wait();
      setFaucet({symbol: coin.symbol, phase: 'arrived'});
    } catch (error) {
      setFaucet({symbol: coin.symbol, phase: 'failed', problem: faucetProblem(coin.symbol, error)});
    }
  };

  useEffect(() => {
    if (isConnected) setOpen(false);
  }, [isConnected]);

  const uniqueConnectors = usable(connectors);

  if (!isConnected || !address) {
    return (
      <div className={styles.connectBar}>
        <button
          type='button'
          className={styles.primary}
          onClick={() => setOpen(true)}
          disabled={isConnecting || isReconnecting}
        >
          {isConnecting || isReconnecting ? 'Connecting…' : 'Connect wallet'}
        </button>
        {open && (
          <div className={styles.walletModal} role='dialog' aria-label='Connect a wallet'>
            <div className={styles.walletModalCard}>
              <div className={styles.bar}>
                <span>Connect</span>
                <button type='button' className={styles.close} onClick={() => setOpen(false)}>
                  Close
                </button>
              </div>
              <div className={styles.body}>
                {uniqueConnectors.map((connector: Connector) => (
                  <button
                    key={connector.uid}
                    type='button'
                    className={styles.primary}
                    disabled={isPending}
                    onClick={() => connect({connector, chainId: config.spoke.chainId})}
                  >
                    {connector.name}
                  </button>
                ))}
                {uniqueConnectors.length === 0 && (
                  <p className={styles.problem}>
                    No wallet found in this browser. Install a wallet extension such as MetaMask, or
                    open this page in your wallet app&rsquo;s browser.
                  </p>
                )}
                {!hasWc && uniqueConnectors.length > 0 && (
                  <p className={styles.note}>
                    Phone wallets by QR code are not set up for this page yet: use a browser
                    extension or your wallet app&rsquo;s browser.
                  </p>
                )}
                {error && <p className={styles.problem}>{connectProblem(error)}</p>}
              </div>
            </div>
          </div>
        )}
        <p className={styles.note}>
          You need{' '}
          {stablesOf(config)
            .map((coin) => coin.symbol)
            .join(' or ') || 'USDC'}{' '}
          on {config.spoke.name} plus a little ETH for gas. The quote shows the bridge fee,
          if the route has one.
        </p>
      </div>
    );
  }

  return (
    <div className={styles.connectBar}>
      {wrong ? (
        <div className={styles.wrongNet} role='status'>
          <p className={styles.problem}>Wrong network. Switch to {config.spoke.name}.</p>
          <button
            type='button'
            className={styles.primary}
            onClick={() => switchChain?.({chainId: config.spoke.chainId})}
          >
            Switch to {config.spoke.name}
          </button>
        </div>
      ) : (
        <>
          <div className={styles.accountChip}>
            <span title={address}>{short(address)}</span>
            {eth && (
              <span>
                {Number(eth.formatted).toFixed(4)} {eth.symbol}
              </span>
            )}
          </div>
          <div className={styles.chipRow}>
            <button
              type='button'
              className={styles.ghost}
              onClick={() => navigator.clipboard?.writeText(address)}
            >
              Copy
            </button>
            {config.spoke.explorer && (
              <a
                className={styles.ghost}
                href={`${config.spoke.explorer}/address/${address}`}
                target='_blank'
                rel='noreferrer'
                title='Your address and its transactions on the block explorer'
              >
                My transactions ↗
              </a>
            )}
            {faucets.map((coin) => (
              <button
                key={coin.address}
                type='button'
                className={styles.ghost}
                disabled={minting || !signer}
                onClick={() => void ask(coin)}
              >
                {minting && faucet?.symbol === coin.symbol
                  ? 'Sending…'
                  : `Get 1,000 test ${coin.symbol}`}
              </button>
            ))}
            <button type='button' className={styles.ghost} onClick={() => disconnect()}>
              Disconnect
            </button>
          </div>
          {eth?.value === BigInt(0) && (
            <p className={styles.problem}>
              This wallet has no ETH on {config.spoke.name}, and every transaction here, the faucets
              too, pays a little gas in ETH.
              {config.spoke.chainId === 84532 && (
                <>
                  {' '}
                  Get free test ETH from the{' '}
                  <a
                    href='https://portal.cdp.coinbase.com/products/faucet'
                    target='_blank'
                    rel='noreferrer'
                  >
                    Coinbase faucet
                  </a>{' '}
                  or the{' '}
                  <a
                    href='https://www.alchemy.com/faucets/base-sepolia'
                    target='_blank'
                    rel='noreferrer'
                  >
                    Alchemy faucet
                  </a>
                  .
                </>
              )}
            </p>
          )}
          {faucet && (
            <p className={faucet.phase === 'failed' ? styles.problem : styles.note} role='status'>
              {faucet.phase === 'failed'
                ? faucet.problem
                : faucet.phase === 'signing'
                  ? `Confirm the ${faucet.symbol} faucet in your wallet…`
                  : faucet.phase === 'sending'
                    ? `Sending 1,000 test ${faucet.symbol}…`
                    : `1,000 test ${faucet.symbol} arrived.`}
            </p>
          )}
        </>
      )}
    </div>
  );
}
