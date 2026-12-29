'use client';

import {BrowserProvider, JsonRpcProvider, Wallet, type Eip1193Provider, type Signer} from 'ethers';
import {useCallback, useEffect, useState} from 'react';
import type {RailsConfig} from '../config';

type InjectedProvider = Eip1193Provider & {
  on?: (event: string, listener: (...args: unknown[]) => void) => void;
  removeListener?: (event: string, listener: (...args: unknown[]) => void) => void;
};

declare global {
  interface Window {
    ethereum?: InjectedProvider;
  }
}

/** A browser wallet that announced itself (EIP-6963): MetaMask, Coinbase Wallet, others. */
export type BrowserWallet = {id: string; name: string; provider: InjectedProvider};

type Announcement = {info: {uuid: string; name: string}; provider: InjectedProvider};

export type WalletState = {
  account: string | null;
  signer: Signer | null;
  /**
   * The browser wallets that are installed. A browser with several has each announce
   * itself. A wallet that does not announce itself is the one entry "Browser wallet".
   */
  wallets: BrowserWallet[];
  /** Whether the wallet is the local test account, not a browser wallet. */
  local: boolean;
  connecting: boolean;
  error: string | null;
  connect: (wallet: BrowserWallet) => Promise<void>;
  /** Local mode only: an account of the rig, so the page works without a wallet. */
  connectLocal: () => Promise<void>;
  /** Adds a token to the wallet's list. */
  watchToken: (address: string, symbol: string, decimals: number) => Promise<void>;
};

const chainIdHex = (config: RailsConfig) => `0x${config.spoke.chainId.toString(16)}`;

/** Puts the wallet on the spoke's chain, adding the chain first if the wallet lacks it. */
async function switchChain(provider: InjectedProvider, config: RailsConfig) {
  try {
    await provider.request({
      method: 'wallet_switchEthereumChain',
      params: [{chainId: chainIdHex(config)}],
    });
  } catch (error) {
    // 4902: the wallet does not know the chain.
    if ((error as {code?: number}).code !== 4902) throw error;
    await provider.request({
      method: 'wallet_addEthereumChain',
      params: [
        {
          chainId: chainIdHex(config),
          chainName: config.spoke.name,
          rpcUrls: [config.spoke.rpcUrl],
          nativeCurrency: config.spoke.nativeCurrency,
          blockExplorerUrls: config.spoke.explorer ? [config.spoke.explorer] : [],
        },
      ],
    });
  }
}

/** The installed browser wallets, as each announces itself. */
function useBrowserWallets(): BrowserWallet[] {
  const [wallets, setWallets] = useState<BrowserWallet[]>([]);
  useEffect(() => {
    const announced = new Map<string, BrowserWallet>();
    const publish = () => {
      if (announced.size > 0) setWallets([...announced.values()]);
      else if (window.ethereum) {
        setWallets([{id: 'injected', name: 'Browser wallet', provider: window.ethereum}]);
      }
    };
    const onAnnounce = (event: Event) => {
      const {info, provider} = (event as CustomEvent<Announcement>).detail;
      announced.set(info.uuid, {id: info.uuid, name: info.name, provider});
      publish();
    };
    window.addEventListener('eip6963:announceProvider', onAnnounce);
    window.dispatchEvent(new Event('eip6963:requestProvider'));
    publish();
    return () => window.removeEventListener('eip6963:announceProvider', onAnnounce);
  }, []);
  return wallets;
}

export function useWallet(config: RailsConfig): WalletState {
  const wallets = useBrowserWallets();
  const [account, setAccount] = useState<string | null>(null);
  const [signer, setSigner] = useState<Signer | null>(null);
  const [injected, setInjected] = useState<InjectedProvider | null>(null);
  const [local, setLocal] = useState(false);
  const [connecting, setConnecting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const adopt = useCallback(
    async (provider: InjectedProvider) => {
      await switchChain(provider, config);
      const next = await new BrowserProvider(provider).getSigner();
      setSigner(next);
      setAccount(await next.getAddress());
      setInjected(provider);
      setLocal(false);
    },
    [config],
  );

  const connect = useCallback(
    async (wallet: BrowserWallet) => {
      setConnecting(true);
      setError(null);
      try {
        await wallet.provider.request({method: 'eth_requestAccounts'});
        await adopt(wallet.provider);
      } catch (cause) {
        setError(describe(cause));
      } finally {
        setConnecting(false);
      }
    },
    [adopt],
  );

  const connectLocal = useCallback(async () => {
    if (!config.local.testKey) return;
    setError(null);
    const wallet = new Wallet(
      config.local.testKey,
      new JsonRpcProvider(config.spoke.rpcUrl, config.spoke.chainId, {staticNetwork: true}),
    );
    setSigner(wallet);
    setAccount(wallet.address);
    setInjected(null);
    setLocal(true);
  }, [config]);

  // Follow the wallet when the person changes the account or the chain in it.
  useEffect(() => {
    if (!injected?.on || !account || local) return;
    const follow = () => {
      adopt(injected).catch((cause) => {
        setAccount(null);
        setSigner(null);
        setError(describe(cause));
      });
    };
    injected.on('accountsChanged', follow);
    injected.on('chainChanged', follow);
    return () => {
      injected.removeListener?.('accountsChanged', follow);
      injected.removeListener?.('chainChanged', follow);
    };
  }, [account, adopt, injected, local]);

  const watchToken = useCallback(
    async (address: string, symbol: string, decimals: number) => {
      await injected?.request({
        method: 'wallet_watchAsset',
        params: {type: 'ERC20', options: {address, symbol, decimals}},
      });
    },
    [injected],
  );

  return {account, signer, wallets, local, connecting, error, connect, connectLocal, watchToken};
}

/** What went wrong, in the wallet's or the chain's own words. */
export function describe(cause: unknown): string {
  const error = cause as {shortMessage?: string; reason?: string; message?: string; code?: unknown};
  if (error.code === 4001 || error.code === 'ACTION_REJECTED') return 'You declined in the wallet.';
  return error.shortMessage ?? error.reason ?? error.message ?? 'Something went wrong.';
}
