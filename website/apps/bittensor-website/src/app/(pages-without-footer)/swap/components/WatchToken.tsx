'use client';

import {useState} from 'react';
import {useAccount, useWatchAsset} from 'wagmi';
import styles from '../page.module.css';

/**
 * Asks the connected wallet to show a canonical token of the bridge (EIP-747). The wallet
 * always asks its user to confirm; a page cannot tell which tokens a wallet already shows.
 */
export function WatchToken({
  token,
  label,
}: {
  token: {address: string; symbol: string};
  label?: string;
}) {
  const {isConnected} = useAccount();
  const {watchAssetAsync, isPending} = useWatchAsset();
  const [added, setAdded] = useState<string | null>(null);
  if (!isConnected) return null;
  const done = added === token.address;
  return (
    <button
      type='button'
      className={styles.ghost}
      disabled={isPending || done}
      onClick={() =>
        watchAssetAsync({
          type: 'ERC20',
          options: {address: token.address as `0x${string}`, symbol: token.symbol, decimals: 9},
        })
          .then((ok) => {
            if (ok) setAdded(token.address);
          })
          .catch(() => undefined)
      }
    >
      {done ? `${token.symbol} is in your wallet` : (label ?? `Add ${token.symbol} to wallet`)}
    </button>
  );
}
