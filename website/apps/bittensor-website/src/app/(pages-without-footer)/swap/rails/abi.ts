/** The parts of the rails' contracts that the page calls, as ethers reads them. */

const DESTINATION = 'tuple(uint8 kind, uint16 netuid, bytes32 recipient, address beneficiary)';

export const ERC20_ABI = [
  'function balanceOf(address) view returns (uint256)',
  'function allowance(address owner, address spender) view returns (uint256)',
  'function approve(address spender, uint256 amount) returns (bool)',
  'function name() view returns (string)',
  'function symbol() view returns (string)',
];

/** The local test stablecoin lets anyone mint. */
export const FAUCET_ABI = ['function mint(address to, uint256 amount)'];

/** Multicall3, at the same address on every chain that has it: many reads in one call. */
export const MULTICALL_ADDRESS = '0xcA11bde05977b3631167028862bE2a173976CA11';
export const MULTICALL_ABI = [
  'function aggregate3(tuple(address target, bool allowFailure, bytes callData)[] calls) view returns (tuple(bool success, bytes returnData)[])',
];

/** A test faucet contract: sends a fixed amount to the caller, once in a while. */
export const DRIP_ABI = [
  'function drip()',
  'function amount() view returns (uint256)',
  'error TooSoon(uint256 next)',
];

export const VAULT_ABI = [
  `function deposit(address token, uint256 amount, ${DESTINATION} destination, uint64 minOut, uint64 deadline) returns (uint64)`,
  'function payoutOf(address to) view returns (address)',
  'function setPayoutToken(address token)',
];

export const TOKEN_ABI = [
  ...ERC20_ABI,
  `function sell(uint64 amount, ${DESTINATION} destination, uint64 minOut, uint64 deadline) returns (uint64)`,
];

/** An alpha token and the token of a validator basket: a share that grows in worth. */
export const INDEX_TOKEN_ABI = [
  ...TOKEN_ABI,
  'function principalOf(address) view returns (uint256)',
  'function rate() view returns (uint256)',
];

export const PORTAL_ABI = [
  'function tao() view returns (address)',
  'function label() view returns (string name, string symbol)',
  'function alphaTokens(uint16 netuid) view returns (address)',
  'function basketTokens(uint16 basket) view returns (address)',
  'function orderSlots() view returns (uint64)',
  `function depositBounds(${DESTINATION} destination) view returns (uint256 least, uint256 most)`,
  'function paused() view returns (bool)',
  'function escrowed() view returns (uint256)',
  'function mailbox() view returns (address)',
  'function limits() view returns (tuple(uint64 escrowCap, uint64 perMessage, uint64 chainHourly, uint64 netuidHourly, uint64 minDeposit, uint64 basketHourly))',
  'function ceiling() view returns (tuple(uint64 escrowCap, uint64 perMessage, uint64 chainHourly, uint64 netuidHourly, uint64 basketHourly))',
  'function owed(address) view returns (uint256)',
  'function owedIn(address to, uint16 coin) view returns (uint256)',
  'function claim(address to, uint16 coin) returns (uint256)',
  `event OrderSent(uint64 indexed nonce, address indexed payer, uint8 source, uint16 sourceNetuid, uint64 amount, ${DESTINATION} destination, uint64 minOut, uint64 deadline)`,
  'event Credited(uint64 indexed nonce, address indexed to, uint8 asset, uint16 netuid, uint64 amount, bool answersOrder, uint64 indexed order, bool refund)',
  'event Frozen(uint64 indexed nonce, address indexed to, uint8 asset, uint16 netuid, uint64 amount)',
  'event PaymentDeferred(address indexed to, uint16 coin, uint256 amount)',
  'event StablePaid(address indexed to, uint256 amount, uint256 stillOwed)',
];

/*
 * The hub is read through its node: `RailsApi` and the pallet's storage (`hubApi.ts`).
 * The portal and the vault count stablecoin in dollars with 9 decimals.
 */
