'use client';

import {QueryClient, QueryClientProvider} from '@tanstack/react-query';
import {useState, type ReactNode} from 'react';
import {WagmiProvider, type Config} from 'wagmi';
import {railsConfig, type RailsConfig} from './config';
import {createWagmiConfig} from './rails/wagmi';

const queryClient = new QueryClient();

/**
 * Wallet stack for the swap page. Always mounted so wagmi hooks are safe; mock mode
 * simply hides the live connect UI and uses the mock wallet instead.
 */
export function SwapProviders({
  config = railsConfig,
  children,
}: {
  config?: RailsConfig;
  children: ReactNode;
}) {
  const [wagmiConfig] = useState(() =>
    createWagmiConfig(config.mode === 'mock' ? {...config, mode: 'test'} : config),
  );

  return (
    <WagmiProvider config={wagmiConfig as Config}>
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    </WagmiProvider>
  );
}
