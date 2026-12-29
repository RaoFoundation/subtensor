'use client';

import {BrowserProvider, type Eip1193Provider, type Signer} from 'ethers';
import {authorizing} from './authorize';
import {useEffect, useRef, useState} from 'react';
import {useAccount, useConnectorClient, type Config} from 'wagmi';

export type WalletSession = {
  account: `0x${string}`;
  chainId: number;
  connectorId: string | null;
};

/**
 * Adapts the connected wagmi wallet into an ethers Signer bound to that session.
 * The signer is cleared immediately on account/chain/connector change, and is only
 * exposed when it still matches the live session that produced it.
 */
export function useLiveSigner(): {
  account: string | null;
  signer: Signer | null;
  session: WalletSession | null;
  chainId: number | null;
  isConnected: boolean;
  /** True only when signer address matches the current wagmi account and chain. */
  sessionReady: boolean;
} {
  const {address, chainId, isConnected, connector} = useAccount();
  const {data: client} = useConnectorClient<Config>();
  const [signer, setSigner] = useState<Signer | null>(null);
  const [bound, setBound] = useState<WalletSession | null>(null);
  const generation = useRef(0);

  const session: WalletSession | null =
    address && chainId
      ? {
          account: address,
          chainId,
          connectorId: connector?.id ?? null,
        }
      : null;

  // Drop any stale signer as soon as the session identity changes.
  useEffect(() => {
    generation.current += 1;
    setSigner(null);
    setBound(null);
  }, [address, chainId, connector?.id]);

  useEffect(() => {
    let cancelled = false;
    const gen = generation.current;
    async function load() {
      if (!client || !address || !chainId) {
        return;
      }
      // Client must be for this account and chain.
      if (
        client.account.address.toLowerCase() !== address.toLowerCase() ||
        client.chain.id !== chainId
      ) {
        return;
      }
      try {
        // The wallet's requests, re-authorized once if the wallet says the page lost access.
        const request = authorizing(
          client.transport.request as Parameters<typeof authorizing>[0],
          client.chain.id,
        );
        const provider = new BrowserProvider({request} as Eip1193Provider, client.chain.id);
        const next = await provider.getSigner(address);
        const nextAddress = await next.getAddress();
        if (cancelled || gen !== generation.current) return;
        if (nextAddress.toLowerCase() !== address.toLowerCase()) {
          setSigner(null);
          setBound(null);
          return;
        }
        setSigner(next);
        setBound({
          account: address,
          chainId,
          connectorId: connector?.id ?? null,
        });
      } catch {
        if (!cancelled && gen === generation.current) {
          setSigner(null);
          setBound(null);
        }
      }
    }
    void load();
    return () => {
      cancelled = true;
    };
  }, [client, address, chainId, connector?.id]);

  const sessionReady = Boolean(
    signer &&
      bound &&
      session &&
      bound.account.toLowerCase() === session.account.toLowerCase() &&
      bound.chainId === session.chainId &&
      bound.connectorId === session.connectorId,
  );

  return {
    account: address ?? null,
    signer: sessionReady ? signer : null,
    session,
    chainId: chainId ?? null,
    isConnected,
    sessionReady,
  };
}

export function sessionsEqual(a: WalletSession, b: WalletSession): boolean {
  return (
    a.account.toLowerCase() === b.account.toLowerCase() &&
    a.chainId === b.chainId &&
    a.connectorId === b.connectorId
  );
}

/** Compare the live wagmi session to the one that was reviewed before signing. */
export function assertReviewedSession(
  current: WalletSession | null,
  reviewed: WalletSession | null,
  sessionReady: boolean,
): WalletSession {
  if (!sessionReady || !current || !reviewed || !sessionsEqual(current, reviewed)) {
    throw Object.assign(new Error('Wallet account changed. Review the order again.'), {
      code: 'SESSION_CHANGED',
    });
  }
  return current;
}

/** Re-check the signer still matches the reviewed session right before a write. */
export async function assertSignerSession(
  signer: Signer,
  expected: WalletSession,
): Promise<void> {
  const address = await signer.getAddress();
  if (address.toLowerCase() !== expected.account.toLowerCase()) {
    throw Object.assign(new Error('Wallet account changed. Review the order again.'), {
      code: 'SESSION_CHANGED',
    });
  }
  const network = await signer.provider?.getNetwork();
  if (network && Number(network.chainId) !== expected.chainId) {
    throw Object.assign(new Error('Wallet network changed. Review the order again.'), {
      code: 'SESSION_CHANGED',
    });
  }
}
