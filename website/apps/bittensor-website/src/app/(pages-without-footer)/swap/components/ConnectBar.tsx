'use client';

import {useEffect, useState} from 'react';
import {
  useAccount,
  useConnect,
  useDisconnect,
  useSwitchChain,
  useBalance,
  useWriteContract,
  type Connector,
} from 'wagmi';
import type {RailsConfig} from '../config';
import styles from '../page.module.css';

const FAUCET = [
  {
    type: 'function',
    name: 'mint',
    stateMutability: 'nonpayable',
    inputs: [
      {name: 'to', type: 'address'},
      {name: 'amount', type: 'uint256'},
    ],
    outputs: [],
  },
] as const;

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
              >
                Explorer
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
  // A test deployment's stablecoin mints to anyone: the faucet asks for 1,000 of it.
  const {writeContract, isPending: minting} = useWriteContract();
  const faucet = config.local.faucet && config.contracts ? config.contracts.stable : null;

  useEffect(() => {
    if (isConnected) setOpen(false);
  }, [isConnected]);

  const uniqueConnectors = connectors.filter(
    (connector, index, all) => all.findIndex((c) => c.id === connector.id) === index,
  );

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
                {!hasWc && (
                  <p className={styles.note}>
                    Set <code>NEXT_PUBLIC_WALLETCONNECT_PROJECT_ID</code> for phone WalletConnect QR
                    and deep links.
                  </p>
                )}
                {error && <p className={styles.problem}>{error.message}</p>}
              </div>
            </div>
          </div>
        )}
        <p className={styles.note}>
          You need USDC on {config.spoke.name} plus a little ETH for gas. The bridge fee is zero.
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
              >
                Explorer
              </a>
            )}
            {faucet && (
              <button
                type='button'
                className={styles.ghost}
                disabled={minting}
                onClick={() =>
                  writeContract({
                    address: faucet,
                    abi: FAUCET,
                    functionName: 'mint',
                    args: [address, BigInt(1_000_000_000)],
                  })
                }
              >
                {minting ? 'Minting…' : 'Get 1,000 test USDC'}
              </button>
            )}
            <button type='button' className={styles.ghost} onClick={() => disconnect()}>
              Disconnect
            </button>
          </div>
        </>
      )}
    </div>
  );
}
