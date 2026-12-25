/**
 * Where the swap page finds the canonical rails: contract addresses and public RPC
 * endpoints. The page has no backend. Everything it shows, it reads from these chains.
 *
 * Modes:
 * - `mock` (default for local `yarn dev`): a fully mocked backend so the UI can be
 *   explored with no chain, no wallet and no funds. Scenarios are switched with
 *   `?scenario=` or the floating panel.
 * - `test`: the unofficial pilot on Base mainnet with real USDC and small caps.
 * - `local`: a deployment on this machine (localhost).
 * - `mainnet`: the configuration that ships when the rails are live (contracts null
 *   until then).
 */

export type Address = `0x${string}`;

/** A service that takes credits on a subnet. */
export type Service = {
  netuid: number;
  /** What the buyer knows the service as, for example "LIUM". The page adds "credits". */
  name: string;
  /** The service's account on Bittensor: 32 bytes, hex. */
  account: `0x${string}`;
};

/** A service's id on the page: one hotkey can serve several subnets, so the subnet is part
 * of it. */
export function serviceKey(service: Pick<Service, 'netuid' | 'account'>): string {
  return `${service.netuid}:${service.account}`;
}

/** Governance and transport addresses shown in the trust panel. Optional on local. */
export type TrustAddresses = {
  mailbox: Address;
  adminSafe: Address;
  timelock: Address;
  /** Hyperlane ISM, when known. */
  ism?: Address;
};

/** A stablecoin that the vault takes and pays: USDC or USDS. */
export type Stablecoin = {
  address: Address;
  symbol: string;
  decimals: number;
  /**
   * A test deployment's free supply: `mint` if the token mints to anyone, or the address
   * of a faucet contract whose `drip()` sends a fixed amount to the caller.
   */
  faucet?: 'mint' | Address;
};

export type RailsConfig = {
  mode: 'mainnet' | 'local' | 'test' | 'mock';
  /** Test / mock mode: what the page says about the deployment on every view. */
  notice: string | null;
  /** The hub: Bittensor's EVM, read-only. */
  hub: {
    name: string;
    /** An HTTP or a WebSocket endpoint of the hub's JSON-RPC. */
    rpcUrl: string;
    /** Extra hub RPCs tried after the primary fails. */
    rpcFallbacks?: string[];
    /** The id the hub knows this spoke's portal by. */
    bridge: number;
  };
  /** The spoke: the chain the wallet is on. */
  spoke: {
    name: string;
    chainId: number;
    rpcUrl: string;
    /** Extra Base RPCs for fallback transports. */
    rpcFallbacks?: string[];
    /** A block explorer's base URL, without a trailing slash. */
    explorer: string | null;
    nativeCurrency: {name: string; symbol: string; decimals: number};
  };
  /** The rails' contracts on the spoke. `null` until they are deployed. */
  contracts: {vault: Address; portal: Address; stable: Address} | null;
  /**
   * The stablecoins that the vault takes, the first the default. Without it: USDC at
   * `contracts.stable`.
   */
  stables?: Stablecoin[];
  /** Governance / transport addresses for the trust panel. */
  trust: TrustAddresses | null;
  /** Pilot / mock caps in whole dollars (display and mock pre-flight). */
  caps: {
    escrow: number;
    message: number;
    hourly: number;
    minDeposit: number;
  };
  /** Signer quorum shown in the stepper and trust panel. */
  signers: {count: number; threshold: number};
  /** The subnets whose alpha token the page offers, in the order it shows them. */
  markets: number[];
  /**
   * Live, the page reads the services that sell credits from the hub: every service of a
   * subnet where gamma can be minted. This setting, if it names any, keeps only those
   * accounts, with its own names. The mock shows exactly these.
   */
  services: Service[];
  /**
   * The names of the hub's errors that a quote can give, by pallet index, in the order of
   * the pallet's `Error` enum. Without them a refusal shows its indices.
   */
  errors?: Record<string, string[]>;
  /** Local mode only: a free mint of the test stablecoin, and an account that needs no wallet. */
  local: {faucet: boolean; testKey: `0x${string}` | null};
};

const PILOT_NOTICE =
  'TEST / unofficial. This is a trial of the Bittensor rails on a copy of Bittensor. ' +
  'Its tokens have no value outside this trial. Do not send more than you are ready to lose.';

/** Unofficial Base mainnet pilot. Real USDC, small caps. */
export const pilotConfig: RailsConfig = {
  mode: 'test',
  notice: PILOT_NOTICE,
  hub: {
    name: 'gamma-rails-clone',
    rpcUrl: 'wss://3-135-206-31.sslip.io/rpc',
    bridge: 8453,
  },
  spoke: {
    name: 'Base',
    chainId: 8453,
    rpcUrl: 'https://mainnet.base.org',
    rpcFallbacks: [
      'https://base-rpc.publicnode.com',
      'https://base.llamarpc.com',
      'https://1rpc.io/base',
    ],
    explorer: 'https://basescan.org',
    nativeCurrency: {name: 'Ether', symbol: 'ETH', decimals: 18},
  },
  contracts: {
    portal: '0x7973130e2e48aDB17113587F94BF761Cb6b90eD1',
    vault: '0x1fAc37E2bfFcE5380829EeA2B5371BC6527e2bF3',
    stable: '0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913',
  },
  trust: {
    mailbox: '0x3531AE9E3074AA933C43bAE57B42bAd00157bD42',
    adminSafe: '0x7516e6D3b93F14540321a26D13E6DbEd5458FDe1',
    timelock: '0xD158a8fE6d0ce8A82AB6960b00800B9F499b8BBf',
  },
  caps: {escrow: 100, message: 20, hourly: 50, minDeposit: 1},
  signers: {count: 4, threshold: 3},
  // Pilot markets: subnet 64 (Chutes) and 51. The baskets are the hub's. Service accounts
  // are placeholders until the page reads them; mock mode fills named ones.
  markets: [64, 51],
  services: [
    {
      netuid: 64,
      name: 'Chutes',
      account:
        '0x0000000000000000000000000000000000000000000000000000000000000064',
    },
  ],
  local: {faucet: false, testKey: null},
};

/** Fully mocked local exploration: no RPCs, no funds. */
export const mockConfig: RailsConfig = {
  ...pilotConfig,
  mode: 'mock',
  notice:
    'MOCK · TEST / unofficial. No chain. No real funds. Use the scenario panel (or ?scenario=) ' +
    'to exercise every path. Switch to live pilot with ?backend=live.',
  hub: {
    ...pilotConfig.hub,
    name: 'mock-hub',
    rpcUrl: 'mock://hub',
  },
  spoke: {
    ...pilotConfig.spoke,
    rpcUrl: 'mock://base',
    rpcFallbacks: [],
  },
  services: [
    {
      netuid: 64,
      name: 'Chutes',
      account:
        '0x1111111111111111111111111111111111111111111111111111111111111111',
    },
  ],
  local: {faucet: true, testKey: null},
};

const mainnet: RailsConfig = {
  mode: 'mainnet',
  notice: null,
  hub: {
    name: 'Bittensor',
    rpcUrl: 'https://lite.chain.opentensor.ai',
    bridge: 8453,
  },
  spoke: {
    name: 'Base',
    chainId: 8453,
    rpcUrl: 'https://mainnet.base.org',
    rpcFallbacks: [
      'https://base-rpc.publicnode.com',
      'https://base.llamarpc.com',
      'https://1rpc.io/base',
    ],
    explorer: 'https://basescan.org',
    nativeCurrency: {name: 'Ether', symbol: 'ETH', decimals: 18},
  },
  contracts: null,
  trust: null,
  caps: {escrow: 50_000, message: 2_000, hourly: 5_000, minDeposit: 1},
  signers: {count: 4, threshold: 3},
  markets: [],
  services: [],
  local: {faucet: false, testKey: null},
};

/** The configuration that the build was given for `mode`, or `null`. */
function givenConfig(mode: 'local' | 'test'): RailsConfig | null {
  const raw = process.env.NEXT_PUBLIC_RAILS_CONFIG;
  if (!raw) return null;
  try {
    const given = JSON.parse(raw) as Partial<RailsConfig>;
    const base = mode === 'test' ? pilotConfig : {...mainnet, mode: 'local' as const};
    return {
      ...base,
      ...given,
      mode,
      hub: {...base.hub, ...given.hub},
      spoke: {...base.spoke, ...given.spoke},
      contracts: given.contracts ?? base.contracts,
      trust: given.trust ?? base.trust,
      caps: {...base.caps, ...given.caps},
      signers: {...base.signers, ...given.signers},
      local: {...base.local, ...given.local},
    };
  } catch (cause) {
    // A configuration that was given but does not parse must not fall back to another
    // deployment: the page would send real funds to contracts that the operator did not
    // mean. The build fails instead.
    throw new Error(`NEXT_PUBLIC_RAILS_CONFIG is not valid JSON: ${String(cause)}`);
  }
}

const given = process.env.NEXT_PUBLIC_RAILS_ENV;

/**
 * Build-time default. The client can still switch mock ↔ live with `?backend=` for
 * local iteration. Production test deploys set NEXT_PUBLIC_RAILS_ENV=test.
 */
export const railsConfig: RailsConfig =
  given === 'mock'
    ? mockConfig
    : given === 'test'
      ? (givenConfig('test') ?? pilotConfig)
      : given === 'local'
        ? (givenConfig('local') ?? {...mainnet, mode: 'local'})
        : given === 'mainnet'
          ? mainnet
          : // No env: local yarn dev defaults to mock so the page is explorable immediately.
            mockConfig;

/** How long an order may wait on the hub before it is refunded, in seconds. */
export const ORDER_TTL_SECONDS = 30 * 60;

/** The price movement a buyer accepts by default, in basis points. */
export const DEFAULT_SLIPPAGE_BPS = 100;

/** Typical end-to-end time shown in the review screen and stepper. */
export const TYPICAL_ETA_SECONDS = {min: 90, max: 180};

/** The stablecoins of a deployment, the default first. */
export function stablesOf(config: RailsConfig): Stablecoin[] {
  if (config.stables && config.stables.length > 0) return config.stables;
  if (!config.contracts) return [];
  return [
    {
      address: config.contracts.stable,
      symbol: 'USDC',
      decimals: 6,
      faucet: config.local.faucet ? 'mint' : undefined,
    },
  ];
}

export const isMockMode = (config: RailsConfig = railsConfig) => config.mode === 'mock';
export const isTestDeployment = (config: RailsConfig = railsConfig) =>
  config.mode === 'test' || config.mode === 'mock';
