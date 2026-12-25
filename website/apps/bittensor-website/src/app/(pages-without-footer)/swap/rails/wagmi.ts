/**
 * wagmi + viem config. Injected wallets (EIP-6963) plus WalletConnect for phones.
 * Fallback transports across several Base RPCs with retry.
 */

'use client';

import {injected, walletConnect} from '@wagmi/connectors';
import {http, fallback, type Transport, createConfig} from 'wagmi';
import {base, baseSepolia, localhost} from 'wagmi/chains';
import type {RailsConfig} from '../config';

function spokeTransport(config: RailsConfig): Transport {
  const urls = [config.spoke.rpcUrl, ...(config.spoke.rpcFallbacks ?? [])].filter(Boolean);
  const unique = [...new Set(urls)];
  if (unique.length === 1) {
    return http(unique[0], {retryCount: 3, retryDelay: 400});
  }
  return fallback(
    unique.map((url) => http(url, {retryCount: 2, retryDelay: 350})),
    {rank: false},
  );
}

function spokeChain(config: RailsConfig) {
  if (config.spoke.chainId === 8453) return base;
  if (config.spoke.chainId === 84532) return baseSepolia;
  return {
    ...localhost,
    id: config.spoke.chainId,
    name: config.spoke.name,
    nativeCurrency: config.spoke.nativeCurrency,
    rpcUrls: {
      default: {http: [config.spoke.rpcUrl]},
    },
    blockExplorers: config.spoke.explorer
      ? {
          default: {
            name: 'Explorer',
            url: config.spoke.explorer,
          },
        }
      : undefined,
  } as typeof localhost;
}

export function createWagmiConfig(config: RailsConfig) {
  const projectId = process.env.NEXT_PUBLIC_WALLETCONNECT_PROJECT_ID;
  const chain = spokeChain(config);
  const appName =
    config.mode === 'test' || config.mode === 'mock' ? 'Bittensor Swap (TEST)' : 'Bittensor Swap';

  const connectors = [
    injected({shimDisconnect: true}),
    ...(projectId
      ? [
          walletConnect({
            projectId,
            metadata: {
              name: appName,
              description: 'Canonical rails bridge',
              url: 'https://www.bittensor.com',
              icons: [],
            },
            showQrModal: true,
          }),
        ]
      : []),
  ];

  return createConfig({
    connectors,
    chains: [chain],
    transports: {
      [chain.id]: spokeTransport(config),
    } as Record<number, Transport>,
    ssr: true,
  });
}
