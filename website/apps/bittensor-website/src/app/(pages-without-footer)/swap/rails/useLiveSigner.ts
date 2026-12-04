'use client';

import {BrowserProvider, type Signer} from 'ethers';
import {useEffect, useState} from 'react';
import {useAccount, useConnectorClient, type Config} from 'wagmi';

/** Adapts the connected wagmi wallet into an ethers Signer for the existing client. */
export function useLiveSigner(): {
  account: string | null;
  signer: Signer | null;
  chainId: number | null;
  isConnected: boolean;
} {
  const {address, chainId, isConnected} = useAccount();
  const {data: client} = useConnectorClient<Config>();
  const [signer, setSigner] = useState<Signer | null>(null);

  useEffect(() => {
    let cancelled = false;
    async function load() {
      if (!client || !address) {
        setSigner(null);
        return;
      }
      try {
        const provider = new BrowserProvider(client.transport as never, client.chain.id);
        const next = await provider.getSigner(address);
        if (!cancelled) setSigner(next);
      } catch {
        if (!cancelled) setSigner(null);
      }
    }
    load();
    return () => {
      cancelled = true;
    };
  }, [client, address]);

  return {
    account: address ?? null,
    signer,
    chainId: chainId ?? null,
    isConnected,
  };
}
