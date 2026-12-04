/**
 * Where the swap page finds the canonical rails: contract addresses and public RPC
 * endpoints. The page has no backend. Everything it shows, it reads from these chains.
 *
 * `mainnet` is the configuration that ships. A build can be given another one:
 *
 * - `local`: the rig that `just rails-up` starts. The rig writes its addresses into
 *   `.rails/page.env`, and `just rails-page` gives them to the build.
 * - `test`: a test deployment on public chains that is not the canonical one, as the
 *   pilot of `scripts/rails/pilot`. The page says on every view that it is a test.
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

export type RailsConfig = {
  mode: 'mainnet' | 'local' | 'test';
  /** Test mode: what the page says about the deployment on every view. */
  notice: string | null;
  /** The hub: Bittensor's EVM, read-only. */
  hub: {
    name: string;
    /** An HTTP or a WebSocket endpoint of the hub's JSON-RPC. */
    rpcUrl: string;
    /** The id the hub knows this spoke's portal by. */
    bridge: number;
  };
  /** The spoke: the chain the wallet is on. */
  spoke: {
    name: string;
    chainId: number;
    rpcUrl: string;
    /** A block explorer's base URL, without a trailing slash. */
    explorer: string | null;
    nativeCurrency: {name: string; symbol: string; decimals: number};
  };
  /** The rails' contracts on the spoke. `null` until they are deployed. */
  contracts: {vault: Address; portal: Address; stable: Address} | null;
  /** The subnets whose alpha token the page offers, in the order it shows them. */
  markets: number[];
  /** The validator baskets whose token the page offers, by their ids. */
  baskets: number[];
  services: Service[];
  /** Local mode only: a free mint of the test stablecoin, and an account that needs no wallet. */
  local: {faucet: boolean; testKey: `0x${string}` | null};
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
    explorer: 'https://basescan.org',
    nativeCurrency: {name: 'Ether', symbol: 'ETH', decimals: 18},
  },
  // Filled in when the portal and the vault are deployed on Base.
  contracts: null,
  markets: [],
  baskets: [],
  services: [],
  local: {faucet: false, testKey: null},
};

/** The configuration that the build was given for `mode`, or `null`. */
function givenConfig(mode: 'local' | 'test'): RailsConfig | null {
  const raw = process.env.NEXT_PUBLIC_RAILS_CONFIG;
  if (!raw) return null;
  try {
    const given = JSON.parse(raw) as Partial<RailsConfig>;
    return {...mainnet, ...given, mode} as RailsConfig;
  } catch {
    return null;
  }
}

const given = process.env.NEXT_PUBLIC_RAILS_ENV;

export const railsConfig: RailsConfig =
  (given === 'local' || given === 'test' ? givenConfig(given) : null) ?? mainnet;

/** How long an order may wait on the hub before it is refunded, in seconds. */
export const ORDER_TTL_SECONDS = 30 * 60;

/** The price movement a buyer accepts by default, in basis points. */
export const DEFAULT_SLIPPAGE_BPS = 100;
