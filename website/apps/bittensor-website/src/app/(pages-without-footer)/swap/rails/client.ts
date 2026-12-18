/**
 * Everything the page reads from, and writes to, the two chains. Reads go through public
 * RPC endpoints; writes go through the wallet.
 */

import {Contract, Interface, JsonRpcProvider, type Signer} from 'ethers';
import type {RailsConfig} from '../config';
import {
  ERC20_ABI,
  FAUCET_ABI,
  INDEX_TOKEN_ABI,
  PORTAL_ABI,
  TOKEN_ABI,
  VAULT_ABI,
} from './abi';
import {littleEndian, tusdBalanceKey} from './accounts';
import {openHub, type Hub} from './hub';
import {alphaRate, quoteOrder, receipt} from './hubApi';
import {destinationOf, type Source, type Target} from './orders';
import {RATE_SCALE, STABLE_SCALE, ZERO} from './units';

/** A canonical token on the spoke. */
export type Token = {
  kind: 'tao' | 'alpha' | 'basket';
  /** The subnet of an alpha token, the id of a basket's token, 0 for TAO. */
  netuid: number;
  address: string;
  symbol: string;
  name: string;
};

/** What an account holds of a token. */
export type Holding = {
  balance: bigint;
  /**
   * For an alpha token: the alpha the tokens are worth now. For a basket's token: the
   * TAO they are worth.
   */
  worth: bigint | null;
  /** What they were worth, in the same unit, when the account got them. */
  principal: bigint | null;
};

export type Quote = {ok: true; amountOut: bigint} | {ok: false; reason: string};

/** What the hub did with an order. */
export type OrderStatus = 'pending' | 'settled' | 'refunded' | 'rejected' | 'skipped';

/** Spoke asset kinds from `Wire.sol` — stable is the only credit that can leave USDC owed. */
export const ASSET_STABLE = 0;

/** The portal carried out the hub's answer to an order. */
export type Answer = {
  amount: bigint;
  refund: boolean;
  hash: string;
  /** Recipient named in the Credited event. */
  to: string;
  /** Wire asset kind (0 = USDC, others mint tokens directly). */
  asset: number;
};

export type Rails = {
  config: RailsConfig;
  spoke: JsonRpcProvider;
  hub: Hub;
  portal: Contract;
  stable: Contract;
};

const PORTAL = new Interface(PORTAL_ABI);

const STATUSES: OrderStatus[] = ['pending', 'settled', 'refunded', 'rejected', 'skipped'];

export function openRails(config: RailsConfig): Rails | null {
  if (!config.contracts) return null;
  const spoke = new JsonRpcProvider(config.spoke.rpcUrl, config.spoke.chainId, {
    staticNetwork: true,
  });
  const hub = openHub(config.hub.rpcUrl);
  return {
    config,
    spoke,
    hub,
    portal: new Contract(config.contracts.portal, PORTAL_ABI, spoke),
    stable: new Contract(config.contracts.stable, ERC20_ABI, spoke),
  };
}

/**
 * Canonical TAO, the alpha token of every configured market and the token of every
 * configured basket that exist on the spoke.
 */
export async function loadTokens(rails: Rails): Promise<Token[]> {
  const describe = async (kind: Token['kind'], netuid: number, address: string) => {
    const token = new Contract(address, ERC20_ABI, rails.spoke);
    const [symbol, name] = await Promise.all([token.symbol(), token.name()]);
    return {kind, netuid, address, symbol, name} satisfies Token;
  };
  const existing = (kind: Token['kind'], id: number, address: string) =>
    /^0x0+$/.test(address) ? null : describe(kind, id, address);
  const tao = describe('tao', 0, await rails.portal.tao());
  const alphas = rails.config.markets.map(async (netuid) =>
    existing('alpha', netuid, await rails.portal.alphaTokens(netuid)),
  );
  const baskets = rails.config.baskets.map(async (basket) =>
    existing('basket', basket, await rails.portal.basketTokens(basket)),
  );
  const tokens = await Promise.all([tao, ...alphas, ...baskets]);
  return tokens.filter((token): token is Token => token !== null);
}

export async function stableBalance(rails: Rails, account: string): Promise<bigint> {
  return rails.stable.balanceOf(account);
}

export async function loadHolding(rails: Rails, token: Token, account: string): Promise<Holding> {
  if (token.kind === 'tao') {
    const balance: bigint = await new Contract(token.address, ERC20_ABI, rails.spoke).balanceOf(
      account,
    );
    return {balance, worth: null, principal: null};
  }
  const contract = new Contract(token.address, INDEX_TOKEN_ABI, rails.spoke);
  const [balance, principal, reported, live] = await Promise.all([
    contract.balanceOf(account) as Promise<bigint>,
    contract.principalOf(account) as Promise<bigint>,
    contract.rate() as Promise<bigint>,
    // The live rate of an alpha token is on Bittensor. The token's own is what the hub
    // last reported, and a basket's token has that one only.
    token.kind === 'alpha'
      ? alphaRate(rails.hub, token.netuid).catch(() => ZERO)
      : ZERO,
  ]);
  const rate = live > ZERO ? live : reported;
  return {balance, worth: (balance * rate) / RATE_SCALE, principal};
}

/** The tUSD that an account on Bittensor holds, in the hub's 9 decimals. */
export async function tusdBalance(rails: Rails, account: string): Promise<bigint> {
  const value = await rails.hub.send('state_getStorage', [tusdBalanceKey(account)]);
  return littleEndian(typeof value === 'string' ? value : null);
}

/**
 * The credits that the rails have spent at a service for an address on the spoke's
 * chain, in total. The payer is the chain and the address together: the same address on
 * another chain has a total of its own.
 */
export async function creditsOf(
  rails: Rails,
  netuid: number,
  service: string,
  account: string,
): Promise<bigint> {
  // The hub keeps no runtime API for this yet: the page shows none.
  void rails;
  void netuid;
  void service;
  void account;
  return ZERO;
}

/** The least and the most of the stablecoin, in its own units, that one deposit can lock. */
export type DepositBounds = {least: bigint; most: bigint};

/**
 * What a deposit for `target` can be now. The portal keeps a copy of the limits of its
 * chain, in dollars, and refuses a deposit that does not fit them before the vault takes
 * the stablecoin.
 */
export async function depositBounds(rails: Rails, target: Target): Promise<DepositBounds> {
  // The portal counts in dollars with 9 decimals; the page in the stablecoin's units.
  const [least, most]: [bigint, bigint] = await rails.portal.depositBounds(destinationOf(target));
  return {least: (least + STABLE_SCALE - BigInt(1)) / STABLE_SCALE, most: most / STABLE_SCALE};
}

/**
 * What the hub would deliver for an order of `amount` (9 decimals) now.
 *
 * The portal takes an order only while it holds an order slot: the hub's promise to answer
 * one order. Without a slot the portal would refuse the order, so the quote says that. It
 * also says when the portal would refuse a deposit for the limits of its chain.
 */
export async function quote(
  rails: Rails,
  source: Source,
  amount: bigint,
  target: Target,
): Promise<Quote> {
  const [slots, bounds, hubQuote] = await Promise.all([
    rails.portal.orderSlots() as Promise<bigint>,
    source.kind === 'stable' ? depositBounds(rails, target) : null,
    quoteOrder(rails.hub, rails.config.hub.bridge, source, amount, target, rails.config.errors),
  ]);
  if (slots === ZERO) return {ok: false, reason: 'NoOrderSlot'};
  if (bounds) {
    // The quote counts in the hub's 9 decimals, the portal in the stablecoin's units.
    if (amount < bounds.least * STABLE_SCALE) return {ok: false, reason: 'BelowMinimumDeposit'};
    if (amount > bounds.most * STABLE_SCALE) return {ok: false, reason: 'DepositLimit'};
  }
  return hubQuote;
}

/** The order that a transaction sent, from its receipt. */
function orderOf(logs: readonly {topics: readonly string[]; data: string}[]): bigint {
  for (const log of logs) {
    const parsed = PORTAL.parseLog({topics: [...log.topics], data: log.data});
    if (parsed?.name === 'OrderSent') return parsed.args.nonce as bigint;
  }
  throw new Error('The transaction sent no order.');
}

export type Sent = {nonce: bigint; hash: string; block: number};

/** Lets the vault take `amount` of the signer's stablecoin, if it may not already. */
export async function approve(rails: Rails, signer: Signer, amount: bigint): Promise<boolean> {
  const vault = rails.config.contracts!.vault;
  const stable = rails.stable.connect(signer) as Contract;
  const allowance: bigint = await stable.allowance(await signer.getAddress(), vault);
  if (allowance >= amount) return false;
  await (await stable.approve(vault, amount)).wait();
  return true;
}

function deadline(ttlSeconds: number): number {
  return Math.floor(Date.now() / 1000) + ttlSeconds;
}

/** Locks `amount` of the stablecoin (its own decimals) in the vault and orders `target`. */
export async function deposit(
  rails: Rails,
  signer: Signer,
  amount: bigint,
  target: Target,
  minOut: bigint,
  ttlSeconds: number,
): Promise<Sent> {
  const vault = new Contract(rails.config.contracts!.vault, VAULT_ABI, signer);
  // The deposit takes none of the chain's coin: the protocol pays the transport.
  const sent = await vault.deposit(
    rails.config.contracts!.stable,
    amount,
    destinationOf(target),
    minOut,
    deadline(ttlSeconds),
  );
  const receipt = await sent.wait();
  return {nonce: orderOf(receipt.logs), hash: receipt.hash, block: receipt.blockNumber};
}

/** Burns `amount` of a canonical token and orders `target`. */
export async function sell(
  rails: Rails,
  signer: Signer,
  token: Token,
  amount: bigint,
  target: Target,
  minOut: bigint,
  ttlSeconds: number,
): Promise<Sent> {
  const contract = new Contract(token.address, TOKEN_ABI, signer);
  const sent = await contract.sell(amount, destinationOf(target), minOut, deadline(ttlSeconds));
  const receipt = await sent.wait();
  return {nonce: orderOf(receipt.logs), hash: receipt.hash, block: receipt.blockNumber};
}

/** What the hub did with order `nonce`, and what the order delivered if it settled. */
export async function orderStatus(
  rails: Rails,
  nonce: bigint,
): Promise<{status: OrderStatus; amountOut: bigint}> {
  const {status, amountOut} = await receipt(rails.hub, rails.config.hub.bridge, nonce);
  return {status: STATUSES[Number(status)] ?? 'pending', amountOut};
}

/** The portal's payment in answer to order `nonce`, once it has arrived. */
export async function findAnswer(
  rails: Rails,
  nonce: bigint,
  fromBlock: number,
): Promise<Answer | null> {
  // A filter names every field of the event in order. `order` is the seventh.
  const logs = await rails.portal.queryFilter(
    rails.portal.filters.Credited(null, null, null, null, null, null, nonce),
    fromBlock,
  );
  for (const log of logs) {
    const parsed = PORTAL.parseLog({topics: [...log.topics], data: log.data});
    if (parsed?.args.answersOrder) {
      return {
        amount: parsed.args.amount,
        refund: parsed.args.refund,
        hash: log.transactionHash,
        to: String(parsed.args.to),
        asset: Number(parsed.args.asset),
      };
    }
  }
  return null;
}

/**
 * The stablecoin that the hub told the portal to pay `account` and the vault has not
 * released yet. The vault releases a limited amount in a period of time, so a large
 * payment arrives in parts.
 */
export async function stableOwed(rails: Rails, account: string): Promise<bigint> {
  // The portal counts in dollars with 9 decimals.
  return ((await rails.portal.owed(account)) as bigint) / STABLE_SCALE;
}

/** Has the vault release what it can now of what it owes the signer. */
export async function claim(rails: Rails, signer: Signer): Promise<void> {
  const portal = rails.portal.connect(signer) as Contract;
  await (await portal.claim(await signer.getAddress())).wait();
}

/** Local mode: mints the test stablecoin to the signer. */
export async function faucet(rails: Rails, signer: Signer, amount: bigint): Promise<void> {
  const stable = new Contract(rails.config.contracts!.stable, FAUCET_ABI, signer);
  await (await stable.mint(await signer.getAddress(), amount)).wait();
}

/** The stablecoin's units as the hub counts them. */
export const toHubUnits = (stableAmount: bigint) => stableAmount * STABLE_SCALE;
